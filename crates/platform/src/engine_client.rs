use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use disktop_core::domain::models::{Capability, CapabilityStatus};
use disktop_core::{CancelToken, Error, Result};
use serde_json::{Map, Value, json};

use crate::admin::CHECK_TIMEOUT;
use crate::engine_protocol::PROTOCOL_VERSION;
use crate::process::resolve_trusted_executable;

const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;
const DIAGNOSTICS_KEEP_BYTES: usize = 8 * 1024;
const BUFFERED_EVENTS: usize = 64;
const CANCEL_POLL: Duration = Duration::from_millis(20);
const EXIT_POLL: Duration = Duration::from_millis(2);
const EVENTS: [&str; 5] = ["accepted", "progress", "item-result", "complete", "error"];

pub type StartEngine = Arc<dyn Fn() -> Result<NativeHelperClient> + Send + Sync>;
pub type StartAdministrator = Arc<dyn Fn(&CancelToken) -> Result<NativeHelperClient> + Send + Sync>;

#[derive(Clone, Copy, Debug)]
pub struct ClientLimits {
    pub max_line_bytes: usize,
    pub handshake: Duration,
    pub shutdown_grace: Duration,
}

impl Default for ClientLimits {
    fn default() -> Self {
        Self {
            max_line_bytes: 256 * 1024 * 1024,
            handshake: Duration::from_secs(10),
            shutdown_grace: Duration::from_secs(2),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HelperEvent(Map<String, Value>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperFailure {
    pub code: String,
    pub message: String,
}

impl HelperEvent {
    pub fn kind(&self) -> &str {
        self.field("event").as_str().unwrap_or_default()
    }

    pub fn field(&self, name: &str) -> &Value {
        self.0.get(name).unwrap_or(&Value::Null)
    }

    pub fn failure(&self) -> Option<HelperFailure> {
        let error = self.field("error");
        let word = |name: &str, fallback: &str| error[name].as_str().unwrap_or(fallback).to_owned();
        (self.kind() == "error").then(|| HelperFailure {
            code: word("code", "internal-error"),
            message: word("message", "The helper refused the request."),
        })
    }
}

enum Incoming {
    Event(HelperEvent),
    Broken(String),
    Ended,
}

type Diagnostics = Arc<Mutex<Vec<u8>>>;

pub struct NativeHelperClient {
    process: Option<Child>,
    requests: Option<Sender<Vec<u8>>>,
    incoming: Option<Receiver<Incoming>>,
    diagnostics: Diagnostics,
    diagnostics_reader: JoinHandle<()>,
    limits: ClientLimits,
    next_request: u64,
    ended: Option<String>,
}

impl NativeHelperClient {
    pub fn start() -> Result<Self> {
        // Not current_exe(): this still names the running version after an upgrade replaced the file.
        Self::launch(
            Path::new("/proc/self/exe"),
            &["__engine"],
            ClientLimits::default(),
        )
    }

    pub fn start_administrator(cancel: &CancelToken) -> Result<Self> {
        // SAFETY: these calls take no pointers and cannot fail.
        let (effective, user, group) = unsafe { (libc::geteuid(), libc::getuid(), libc::getgid()) };
        if effective == 0 {
            return Self::start();
        }
        let sudo = resolve_trusted_executable("sudo").ok_or_else(|| {
            unavailable(
                CapabilityStatus::MissingTool,
                "sudo is not installed, so an administrator scan cannot start.".into(),
            )
        })?;
        let executable = std::env::current_exe().map_err(|error| {
            Error::Internal(format!("Disktop could not find its own program: {error}"))
        })?;
        let identity = reader_identity(user, group, &supplementary_groups()?);
        let limits = ClientLimits {
            handshake: CHECK_TIMEOUT,
            ..ClientLimits::default()
        };
        Self::launch_administrator(&sudo, &executable, &identity, limits, cancel)
    }

    fn launch_administrator(
        sudo: &Path,
        executable: &Path,
        identity: &str,
        limits: ClientLimits,
        cancel: &CancelToken,
    ) -> Result<Self> {
        let mut command = Command::new(sudo);
        command
            .args(["-n", "--"])
            .arg(executable)
            .args(["__engine", "--reader", identity])
            .env("LC_ALL", "C");
        let mut client = Self::spawn(command, limits)?;
        match client.handshake(cancel) {
            Ok(()) => Ok(client),
            Err(Error::Cancelled) => {
                thread::spawn(move || drop(client));
                Err(Error::Cancelled)
            }
            Err(error) => {
                client.shut_down();
                let diagnostics = client.diagnostics();
                let reason = match diagnostics.lines().last() {
                    Some(line) => line.to_owned(),
                    None => error.to_string(),
                };
                Err(unavailable(
                    CapabilityStatus::PermissionDenied,
                    format!("The administrator scan could not start: {reason}"),
                ))
            }
        }
    }

    pub fn launch(program: &Path, arguments: &[&str], limits: ClientLimits) -> Result<Self> {
        let mut command = Command::new(program);
        command.args(arguments);
        let mut client = Self::spawn(command, limits)?;
        client.handshake(&CancelToken::new()).map_err(|error| {
            unavailable(
                CapabilityStatus::UnsupportedKernel,
                format!("The helper did not complete the protocol handshake: {error}"),
            )
        })?;
        Ok(client)
    }

    fn spawn(mut command: Command, limits: ClientLimits) -> Result<Self> {
        // Its own process group: Ctrl+C at the terminal must reach Disktop alone.
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|error| {
                unavailable(
                    CapabilityStatus::PermissionDenied,
                    format!("The helper could not be started: {error}"),
                )
            })?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            unreachable!("every stream was piped");
        };
        Ok(Self::attach(Some(child), stdin, stdout, stderr, limits))
    }

    fn attach(
        process: Option<Child>,
        stdin: impl Write + Send + 'static,
        stdout: impl Read + Send + 'static,
        stderr: impl Read + Send + 'static,
        limits: ClientLimits,
    ) -> Self {
        let diagnostics = Diagnostics::default();
        let (requests, outgoing) = mpsc::channel();
        let (events, incoming) = mpsc::sync_channel(BUFFERED_EVENTS);
        let write_failures = events.clone();
        thread::spawn(move || write_requests(stdin, &outgoing, &write_failures));
        let noted = Arc::clone(&diagnostics);
        thread::spawn(move || read_events(stdout, limits.max_line_bytes, &events, &noted));
        let noted = Arc::clone(&diagnostics);
        Self {
            process,
            requests: Some(requests),
            incoming: Some(incoming),
            diagnostics,
            diagnostics_reader: thread::spawn(move || read_diagnostics(stderr, &noted)),
            limits,
            next_request: 0,
            ended: None,
        }
    }

    fn handshake(&mut self, cancel: &CancelToken) -> Result<()> {
        let hello = self.exchange(
            "hello",
            json!({}),
            Patience::Within(self.limits.handshake),
            &mut |_| Ok(()),
            cancel,
        )?;
        if let Some(failure) = hello.failure() {
            return Err(Error::Internal(failure.message));
        }
        let result = hello.field("result");
        if !result["helperVersion"].is_string() || !result["supportedOperations"].is_array() {
            return Err(Error::Internal("Invalid native handshake response".into()));
        }
        Ok(())
    }

    pub fn request(
        &mut self,
        operation: &str,
        arguments: Value,
        cancel: &CancelToken,
    ) -> Result<HelperEvent> {
        self.stream(operation, arguments, &mut |_| Ok(()), cancel)
    }

    pub fn stream(
        &mut self,
        operation: &str,
        arguments: Value,
        on_event: &mut dyn FnMut(HelperEvent) -> Result<()>,
        cancel: &CancelToken,
    ) -> Result<HelperEvent> {
        self.exchange(operation, arguments, Patience::Unlimited, on_event, cancel)
    }

    pub fn read_only(
        &mut self,
        operation: &str,
        arguments: Value,
        patience: Duration,
        on_event: &mut dyn FnMut(HelperEvent) -> Result<()>,
        cancel: &CancelToken,
    ) -> Result<HelperEvent> {
        self.exchange(
            operation,
            arguments,
            Patience::AfterCancel(patience),
            on_event,
            cancel,
        )
    }

    fn exchange(
        &mut self,
        operation: &str,
        arguments: Value,
        patience: Patience,
        on_event: &mut dyn FnMut(HelperEvent) -> Result<()>,
        cancel: &CancelToken,
    ) -> Result<HelperEvent> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(reason) = &self.ended {
            return Err(Error::Internal(reason.clone()));
        }
        let request_id = format!("{operation}-{}", self.next_request + 1);
        self.send(&request_id, operation, arguments)?;
        self.next_request += 1;

        let mut deadline = match patience {
            Patience::Within(limit) => Some(Instant::now() + limit),
            _ => None,
        };
        let mut stopping = false;
        let mut accepted = false;
        let mut failure = None;
        loop {
            if !stopping && (failure.is_some() || cancel.is_cancelled()) {
                stopping = true;
                match patience {
                    Patience::Unlimited => {}
                    Patience::Within(_) => deadline = Some(Instant::now()),
                    Patience::AfterCancel(patience) => deadline = Some(Instant::now() + patience),
                }
                self.send(
                    &format!("cancel-{request_id}"),
                    "cancel",
                    json!({ "cancelRequestId": request_id }),
                )?;
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                let error = self.abandon(match patience {
                    Patience::Within(limit) => {
                        format!("The helper did not answer within {} ms.", limit.as_millis())
                    }
                    _ => "The helper did not stop when it was asked to.".into(),
                });
                return Err(match failure {
                    Some(failure) => failure,
                    None if stopping => Error::Cancelled,
                    None => error,
                });
            }
            let event = match self.receive() {
                Ok(Incoming::Event(event)) => event,
                Ok(Incoming::Broken(reason)) => return Err(self.abandon(reason)),
                Ok(Incoming::Ended) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.exited());
                }
                Err(RecvTimeoutError::Timeout) => continue,
            };
            match event.field("requestId").as_str() {
                Some(id) if id == request_id => {}
                None if event.kind() == "error" => return Ok(event),
                _ => continue,
            }
            if event.field("protocolVersion") != PROTOCOL_VERSION
                || !event.field("eventId").is_string()
                || !EVENTS.contains(&event.kind())
            {
                return Err(self.abandon(
                    "The helper sent an invalid protocol event for a pending request.".into(),
                ));
            }
            match event.kind() {
                "complete" | "error" => return failure.map_or(Ok(event), Err),
                "accepted" if accepted => {
                    return Err(
                        self.abandon("The helper accepted one request more than once.".into())
                    );
                }
                "accepted" => accepted = true,
                _ => {}
            }
            if failure.is_none() {
                failure = on_event(event).err();
            }
        }
    }

    pub fn diagnostics(&self) -> String {
        let kept = self
            .diagnostics
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&kept).trim().to_owned()
    }

    pub fn explain(&self, message: &str) -> String {
        match self.diagnostics().as_str() {
            "" => message.to_owned(),
            diagnostics => format!("{message} ({diagnostics})"),
        }
    }

    pub fn missing_capability(&self, failure: &HelperFailure) -> Option<Error> {
        let status = match failure.code.as_str() {
            "unsupported-kernel" => CapabilityStatus::UnsupportedKernel,
            "permission-denied" => CapabilityStatus::PermissionDenied,
            "unsupported-filesystem" => CapabilityStatus::UnsupportedFilesystem,
            _ => return None,
        };
        Some(unavailable(status, self.explain(&failure.message)))
    }

    fn receive(&self) -> std::result::Result<Incoming, RecvTimeoutError> {
        self.incoming
            .as_ref()
            .ok_or(RecvTimeoutError::Disconnected)?
            .recv_timeout(CANCEL_POLL)
    }

    fn send(&self, request_id: &str, operation: &str, arguments: Value) -> Result<()> {
        let mut line = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "requestId": request_id,
            "operation": operation,
            "arguments": arguments,
        })
        .to_string()
        .into_bytes();
        line.push(b'\n');
        if line.len() > MAX_REQUEST_BYTES {
            return Err(Error::Invalid(
                "This request is larger than the 64 MiB the helper accepts at once, so nothing was sent and nothing was changed. Choose fewer items.".into(),
            ));
        }
        if let Some(requests) = &self.requests {
            // A writer that is gone has already reported why through `incoming`.
            let _ = requests.send(line);
        }
        Ok(())
    }

    fn abandon(&mut self, reason: String) -> Error {
        self.requests = None;
        if let Some(process) = &mut self.process {
            let _ = process.kill();
        }
        self.end(reason)
    }

    fn exited(&mut self) -> Error {
        self.requests = None;
        let grace = self.limits.shutdown_grace;
        let status = self.process.as_mut().and_then(|child| wait(child, grace));
        self.end(match status {
            None => "The helper closed without answering.".into(),
            Some(status) => describe(status),
        })
    }

    fn end(&mut self, reason: String) -> Error {
        self.ended = Some(reason.clone());
        Error::Internal(reason)
    }

    fn shut_down(&mut self) {
        self.requests = None;
        self.incoming = None;
        let grace = self.limits.shutdown_grace;
        let Some(mut child) = self.process.take() else {
            return;
        };
        if wait(&mut child, grace).is_none() {
            let _ = child.kill();
            if wait(&mut child, grace).is_none() {
                thread::spawn(move || child.wait());
                return;
            }
        }
        let deadline = Instant::now() + grace;
        while !self.diagnostics_reader.is_finished() && Instant::now() < deadline {
            thread::sleep(EXIT_POLL);
        }
    }
}

impl Drop for NativeHelperClient {
    fn drop(&mut self) {
        self.shut_down();
    }
}

#[derive(Clone, Copy)]
enum Patience {
    Unlimited,
    Within(Duration),
    AfterCancel(Duration),
}

fn write_requests(
    mut stdin: impl Write,
    outgoing: &Receiver<Vec<u8>>,
    failures: &SyncSender<Incoming>,
) {
    for line in outgoing {
        if let Err(error) = stdin.write_all(&line).and_then(|()| stdin.flush()) {
            let _ = failures.send(Incoming::Broken(format!(
                "The helper stopped reading requests: {error}"
            )));
            return;
        }
    }
}

fn read_events(
    stdout: impl Read,
    limit: usize,
    events: &SyncSender<Incoming>,
    diagnostics: &Diagnostics,
) {
    let mut input = BufReader::with_capacity(64 * 1024, stdout);
    loop {
        let mut line = Vec::new();
        let incoming = match input
            .by_ref()
            .take(limit as u64 + 1)
            .read_until(b'\n', &mut line)
        {
            Err(error) => {
                Incoming::Broken(format!("The helper's output could not be read: {error}"))
            }
            Ok(_) if line.last() == Some(&b'\n') => match serde_json::from_slice(&line) {
                Ok(fields) => Incoming::Event(HelperEvent(fields)),
                Err(_) => {
                    if !line.trim_ascii().is_empty() {
                        line.truncate(256);
                        note(diagnostics, b"\nunparsable helper output: ");
                        note(diagnostics, &line);
                    }
                    continue;
                }
            },
            Ok(_) if line.len() > limit => Incoming::Broken(format!(
                "The helper wrote a line longer than {limit} characters, so its output can no longer be trusted."
            )),
            Ok(_) => Incoming::Ended,
        };
        let last = !matches!(incoming, Incoming::Event(_));
        if events.send(incoming).is_err() || last {
            return;
        }
    }
}

fn read_diagnostics(mut stderr: impl Read, diagnostics: &Diagnostics) {
    let mut chunk = [0; 4096];
    while let Ok(count @ 1..) = stderr.read(&mut chunk) {
        note(diagnostics, &chunk[..count]);
    }
}

fn note(diagnostics: &Diagnostics, bytes: &[u8]) {
    let mut kept = diagnostics.lock().unwrap_or_else(PoisonError::into_inner);
    kept.extend_from_slice(bytes);
    let excess = kept.len().saturating_sub(DIAGNOSTICS_KEEP_BYTES);
    kept.drain(..excess);
}

fn wait(child: &mut Child, grace: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(EXIT_POLL),
            _ => return None,
        }
    }
}

fn describe(status: ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("The helper exited with status {code}."),
        (None, Some(signal)) => format!("The helper was terminated by signal {signal}."),
        (None, None) => "The helper exited with status unknown.".into(),
    }
}

fn unavailable(status: CapabilityStatus, explanation: String) -> Error {
    Error::CapabilityUnavailable(Capability {
        status,
        explanation,
    })
}

fn reader_identity(user: u32, group: u32, groups: &[u32]) -> String {
    let groups: Vec<String> = groups.iter().map(u32::to_string).collect();
    format!("{user}:{group}:{}", groups.join(","))
}

fn supplementary_groups() -> Result<Vec<u32>> {
    let failed = || {
        Error::Internal(format!(
            "The groups of this account could not be read: {}",
            std::io::Error::last_os_error()
        ))
    };
    // SAFETY: a zero count asks only for the number of groups.
    let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    let mut groups = vec![0; usize::try_from(count).map_err(|_| failed())?];
    // SAFETY: the buffer holds exactly the count passed with it.
    let count = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
    groups.truncate(usize::try_from(count).map_err(|_| failed())?);
    Ok(groups)
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;

    pub fn complete(result: Value) -> Vec<Value> {
        vec![json!({ "event": "complete", "result": result })]
    }

    pub fn error(code: &str, message: &str) -> Vec<Value> {
        vec![json!({ "event": "error", "error": { "code": code, "message": message } })]
    }

    pub fn scripted(
        answer: impl Fn(&str, &Value) -> Vec<Value> + Send + Sync + 'static,
    ) -> StartEngine {
        let answer = Arc::new(answer);
        Arc::new(move || {
            let (ours, theirs) = UnixStream::pair().unwrap();
            let answer = Arc::clone(&answer);
            thread::spawn(move || {
                let mut output = theirs.try_clone().unwrap();
                for line in BufReader::new(theirs).lines() {
                    let Ok(line) = line else { return };
                    let request: Value = serde_json::from_str(&line).unwrap();
                    let operation = request["operation"].as_str().unwrap();
                    let events = match operation {
                        "hello" => {
                            complete(json!({ "helperVersion": "0", "supportedOperations": [] }))
                        }
                        _ => answer(operation, &request["arguments"]),
                    };
                    for (index, mut event) in events.into_iter().enumerate() {
                        event["protocolVersion"] = 1.into();
                        event["requestId"] = request["requestId"].clone();
                        event["eventId"] = (index + 1).to_string().into();
                        if writeln!(output, "{event}").is_err() {
                            return;
                        }
                    }
                }
            });
            let mut client = NativeHelperClient::attach(
                None,
                ClosingWriter(ours.try_clone().unwrap()),
                ours,
                std::io::empty(),
                ClientLimits::default(),
            );
            client.handshake(&CancelToken::new())?;
            Ok(client)
        })
    }

    struct ClosingWriter(UnixStream);

    impl Write for ClosingWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.write(bytes)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Drop for ClosingWriter {
        fn drop(&mut self) {
            let _ = self.0.shutdown(std::net::Shutdown::Write);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use tempfile::TempDir;

    const QUICK: ClientLimits = ClientLimits {
        max_line_bytes: 64 * 1024,
        handshake: Duration::from_secs(5),
        shutdown_grace: Duration::from_millis(200),
    };
    const HELLO: &str = r#"read -r hello; echo '{"protocolVersion":1,"requestId":"hello-1","eventId":"1","event":"complete","result":{"helperVersion":"0","supportedOperations":[]}}'
"#;

    struct Fake {
        directory: TempDir,
        program: PathBuf,
    }

    impl Fake {
        fn new(script: &str) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let program = directory.path().join("engine");
            let here = directory.path().display();
            let script = format!("#!/bin/sh\ncd '{here}'\necho $$ > pid\n{script}");
            std::fs::write(&program, script).unwrap();
            std::fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).unwrap();
            Self { directory, program }
        }

        fn after_hello(script: &str) -> Self {
            Self::new(&format!("{HELLO}{script}"))
        }

        fn launch(&self) -> NativeHelperClient {
            NativeHelperClient::launch(&self.program, &[], QUICK).unwrap()
        }

        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.directory.path().join(name)).unwrap_or_default()
        }

        fn is_running(&self) -> bool {
            Path::new("/proc").join(self.read("pid").trim()).exists()
        }

        fn wait_for(&self, name: &str) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !self.directory.path().join(name).exists() {
                assert!(Instant::now() < deadline, "{name} never appeared");
                thread::sleep(EXIT_POLL);
            }
        }
    }

    fn answer(id: &str, event: &str, rest: &str) -> String {
        format!(
            "echo '{{\"protocolVersion\":1,\"requestId\":{id},\"eventId\":\"1\",\"event\":\"{event}\"{rest}}}'\n"
        )
    }

    fn probe(client: &mut NativeHelperClient) -> Result<HelperEvent> {
        client.request("probe", json!({}), &CancelToken::new())
    }

    fn message(result: Result<HelperEvent>) -> String {
        result.unwrap_err().to_string()
    }

    #[test]
    fn noise_is_skipped_and_the_request_is_answered() {
        let complete = answer("\"probe-2\"", "complete", ",\"result\":{\"a\":1}");
        let other = answer("\"probe-9\"", "complete", "");
        let fake = Fake::after_hello(&format!(
            "read -r line; echo null; echo 42; echo '[]'; echo oops; echo\n{other}{complete}cat >/dev/null"
        ));
        let mut client = fake.launch();
        assert_eq!(probe(&mut client).unwrap().field("result")["a"], 1);
        assert!(
            client
                .diagnostics()
                .contains("unparsable helper output: oops")
        );
        drop(client);
        assert!(!fake.is_running());
    }

    #[test]
    fn an_error_without_an_id_answers_the_waiting_request() {
        let error = answer(
            "null",
            "error",
            ",\"error\":{\"code\":\"request-too-large\",\"message\":\"Request exceeds 64 MiB\"}",
        );
        let fake = Fake::after_hello(&format!("read -r line\n{error}cat >/dev/null"));
        let failure = probe(&mut fake.launch()).unwrap().failure().unwrap();
        assert_eq!(failure.code, "request-too-large");
        assert_eq!(failure.message, "Request exceeds 64 MiB");
    }

    #[test]
    fn a_request_too_large_to_send_fails_alone() {
        let start = testing::scripted(|_, _| testing::complete(json!({})));
        let mut client = start().unwrap();
        let huge = json!({ "targets": "x".repeat(MAX_REQUEST_BYTES) });
        let error = client
            .request("trash", huge, &CancelToken::new())
            .unwrap_err();
        assert!(
            matches!(&error, Error::Invalid(text) if text.contains("64 MiB")),
            "{error}"
        );
        assert_eq!(probe(&mut client).unwrap().field("requestId"), "probe-2");
    }

    #[test]
    fn an_engine_that_dies_fails_its_request_and_every_later_one() {
        let accepted = answer("\"probe-2\"", "accepted", "");
        let fake = Fake::after_hello(&format!("read -r line\n{accepted}exit 3"));
        let mut client = fake.launch();
        assert_eq!(
            message(probe(&mut client)),
            "The helper exited with status 3."
        );
        assert_eq!(
            message(probe(&mut client)),
            "The helper exited with status 3."
        );
        let fake = Fake::after_hello("read -r line; kill -9 $$");
        assert_eq!(
            message(probe(&mut fake.launch())),
            "The helper was terminated by signal 9."
        );
    }

    #[test]
    fn an_engine_that_breaks_the_protocol_is_stopped() {
        let accepted = answer("\"probe-2\"", "accepted", "");
        for (script, reason) in [
            ("exec <&-; sleep 60".to_owned(), "stopped reading"),
            (
                "read -r line; head -c 200000 /dev/zero; sleep 60".into(),
                "longer than 65536",
            ),
            (
                format!("read -r line\n{accepted}{accepted}sleep 60"),
                "more than once",
            ),
            (
                format!(
                    "read -r line\n{}sleep 60",
                    answer("\"probe-2\"", "surprise", "")
                ),
                "invalid protocol event",
            ),
        ] {
            let fake = Fake::after_hello(&script);
            let mut client = fake.launch();
            if reason == "stopped reading" {
                thread::sleep(Duration::from_millis(200));
            }
            let message = message(probe(&mut client));
            assert!(message.contains(reason), "{message}");
            drop(client);
            assert!(!fake.is_running(), "{reason}");
        }
    }

    #[test]
    fn an_engine_that_never_says_hello_is_given_up_on() {
        let fake = Fake::new("sleep 60");
        let limits = ClientLimits {
            handshake: Duration::from_millis(100),
            ..QUICK
        };
        let Err(Error::CapabilityUnavailable(capability)) =
            NativeHelperClient::launch(&fake.program, &[], limits)
        else {
            panic!("a silent engine started");
        };
        assert_eq!(capability.status, CapabilityStatus::UnsupportedKernel);
        assert!(
            capability
                .explanation
                .contains("handshake: The helper did not answer within 100 ms.")
        );
        assert!(!fake.is_running());
        let missing = NativeHelperClient::launch(Path::new("/nonexistent"), &[], QUICK);
        assert!(matches!(missing, Err(Error::CapabilityUnavailable(_))));
    }

    #[test]
    fn closing_reaps_an_engine_that_ignores_the_end_of_its_input() {
        let fake = Fake::after_hello("trap '' TERM HUP; while :; do sleep 1; done");
        drop(fake.launch());
        assert!(!fake.is_running());
    }

    #[test]
    fn closing_twice_is_harmless_and_a_later_request_fails() {
        let fake = Fake::after_hello("cat >/dev/null");
        let mut client = fake.launch();
        client.shut_down();
        client.shut_down();
        assert!(!fake.is_running());
        assert_eq!(
            message(probe(&mut client)),
            "The helper closed without answering."
        );
    }

    #[test]
    fn cancelling_asks_by_message_and_waits_for_the_outcome() {
        let progress = answer("\"trash-2\"", "progress", "");
        let complete = answer("\"trash-2\"", "complete", "");
        let fake = Fake::after_hello(&format!(
            "read -r line\n{progress}read -r cancel; echo \"$cancel\" > cancel; sleep 0.3\n{complete}cat >/dev/null"
        ));
        let mut client = fake.launch();
        let cancel = CancelToken::new();
        let outcome = client.stream(
            "trash",
            json!({}),
            &mut |event| {
                assert_eq!(event.kind(), "progress");
                cancel.cancel();
                Ok(())
            },
            &cancel,
        );
        assert_eq!(outcome.unwrap().kind(), "complete");
        assert!(
            fake.read("cancel")
                .contains(r#""cancelRequestId":"trash-2""#)
        );
        let refused = client.request("trash", json!({}), &cancel);
        assert_eq!(refused, Err(Error::Cancelled));
        assert_eq!(
            client.next_request, 2,
            "a cancelled request is never numbered or sent"
        );
    }

    #[test]
    fn a_consumer_that_fails_still_waits_for_the_outcome() {
        let progress = answer("\"trash-2\"", "progress", "");
        let complete = answer("\"trash-2\"", "complete", "");
        let fake = Fake::after_hello(&format!(
            "read -r line\n{progress}read -r cancel\n{complete}echo done > settled; cat >/dev/null"
        ));
        let failed = fake.launch().stream(
            "trash",
            json!({}),
            &mut |_| Err(Error::Internal("cannot show this".into())),
            &CancelToken::new(),
        );
        assert_eq!(message(failed), "cannot show this");
        fake.wait_for("settled");
    }

    #[test]
    fn a_read_that_ignores_its_cancel_is_abandoned() {
        let fake = Fake::after_hello("read -r line; echo > started; sleep 60");
        let mut client = fake.launch();
        let cancel = CancelToken::new();
        let begun = Instant::now();
        let outcome = thread::scope(|scope| {
            scope.spawn(|| {
                fake.wait_for("started");
                cancel.cancel();
            });
            client.read_only(
                "scan",
                json!({}),
                Duration::from_millis(50),
                &mut |_| Ok(()),
                &cancel,
            )
        });
        assert_eq!(outcome, Err(Error::Cancelled));
        drop(client);
        assert!(begun.elapsed() < Duration::from_secs(10));
        assert!(!fake.is_running());
    }

    #[test]
    fn an_administrator_engine_is_started_through_sudo_and_stopped_without_signals() {
        let complete = answer("\"scan-2\"", "complete", "");
        let fake = Fake::after_hello(&format!(
            "printf '%s\\n' \"$*\" > arguments; echo $LC_ALL > locale; read -r scan; echo > started; read -r cancel; echo \"$cancel\" > cancel\n{complete}cat >/dev/null; echo closed > closed"
        ));
        let mut client = NativeHelperClient::launch_administrator(
            &fake.program,
            Path::new("/opt/disktop"),
            "1000:1000:10,998",
            QUICK,
            &CancelToken::new(),
        )
        .unwrap();
        let cancel = CancelToken::new();
        let outcome = thread::scope(|scope| {
            scope.spawn(|| {
                fake.wait_for("started");
                cancel.cancel();
            });
            client.read_only(
                "scan",
                json!({}),
                Duration::from_secs(10),
                &mut |_| Ok(()),
                &cancel,
            )
        });
        assert_eq!(outcome.unwrap().kind(), "complete");
        drop(client);
        assert_eq!(
            fake.read("arguments").trim(),
            "-n -- /opt/disktop __engine --reader 1000:1000:10,998"
        );
        assert_eq!(fake.read("locale").trim(), "C");
        assert!(fake.read("cancel").contains("scan-2"));
        assert_eq!(
            fake.read("closed").trim(),
            "closed",
            "closing its input is what ended it"
        );
    }

    #[test]
    fn an_unusable_sudo_is_a_denied_permission_that_says_why() {
        let fake = Fake::new("echo 'sudo: a password is required' >&2; exit 1");
        let Err(Error::CapabilityUnavailable(capability)) =
            NativeHelperClient::launch_administrator(
                &fake.program,
                Path::new("/opt/disktop"),
                "1000:1000:",
                QUICK,
                &CancelToken::new(),
            )
        else {
            panic!("a refused sudo started");
        };
        assert_eq!(capability.status, CapabilityStatus::PermissionDenied);
        assert_eq!(
            capability.explanation,
            "The administrator scan could not start: sudo: a password is required"
        );
    }

    #[test]
    fn cancelling_while_sudo_starts_the_engine_returns_at_once() {
        let fake = Fake::new("trap '' TERM; echo > started; sleep 60");
        let cancel = CancelToken::new();
        let patient = ClientLimits {
            shutdown_grace: Duration::from_secs(30),
            handshake: Duration::from_secs(30),
            ..QUICK
        };
        let begun = Instant::now();
        let started = thread::scope(|scope| {
            scope.spawn(|| {
                fake.wait_for("started");
                cancel.cancel();
            });
            NativeHelperClient::launch_administrator(
                &fake.program,
                Path::new("/opt/disktop"),
                "1000:1000:",
                patient,
                &cancel,
            )
        });
        assert!(matches!(started, Err(Error::Cancelled)));
        assert!(begun.elapsed() < Duration::from_secs(15));
        let deadline = Instant::now() + Duration::from_secs(10);
        while fake.is_running() {
            assert!(Instant::now() < deadline, "sudo was left running");
            thread::sleep(EXIT_POLL);
        }
    }

    #[test]
    fn the_reader_identity_names_every_group() {
        assert_eq!(reader_identity(1000, 100, &[]), "1000:100:");
        assert_eq!(reader_identity(1000, 100, &[10, 998]), "1000:100:10,998");
        assert!(supplementary_groups().is_ok());
    }
}
