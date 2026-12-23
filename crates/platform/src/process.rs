use std::collections::BTreeMap;
use std::ffi::{CString, OsStr, OsString};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use disktop_core::CancelToken;
use disktop_core::domain::models::{Capability, CapabilityStatus};
use disktop_core::domain::paths::sanitize_text;
use disktop_core::ports::providers::ToolOutput;

const TRUSTED_DIRECTORIES: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

pub const TRUSTED_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

const PASSED_THROUGH: [&str; 7] = [
    "HOME",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "DOCKER_HOST",
    "DOCKER_CONTEXT",
    "DOCKER_CONFIG",
    "CONTAINER_HOST",
];

const DRAIN: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(20);
const EXIT_TICK: Duration = Duration::from_millis(2);

pub type ToolEnvironment = BTreeMap<&'static str, OsString>;
pub type CommandOutcome = ToolOutput;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandLimits {
    pub timeout_milliseconds: u64,
    pub max_output_bytes: usize,
}

pub const DEFAULT_LIMITS: CommandLimits = CommandLimits {
    timeout_milliseconds: 10_000,
    max_output_bytes: 8 * 1024 * 1024,
};

pub fn tool_environment() -> ToolEnvironment {
    tool_environment_from(&|name| std::env::var_os(name))
}

pub fn tool_environment_from(lookup: &dyn Fn(&str) -> Option<OsString>) -> ToolEnvironment {
    let mut environment = BTreeMap::from([
        ("PATH", TRUSTED_PATH.into()),
        ("LC_ALL", OsString::from("C")),
    ]);
    for name in PASSED_THROUGH {
        if let Some(value) = lookup(name) {
            environment.insert(name, value);
        }
    }
    environment
}

pub fn resolve_trusted_executable(name: &str) -> Option<PathBuf> {
    let plain = name.starts_with(|first: char| first.is_ascii_lowercase())
        && name
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'));
    if !plain {
        return None;
    }
    #[cfg(debug_assertions)]
    if name == "sudo"
        && let Some(stub) = std::env::var_os("DISKTOP_TEST_SUDO").map(PathBuf::from)
        && stub.is_absolute()
    {
        return Some(stub);
    }
    TRUSTED_DIRECTORIES
        .iter()
        .map(|directory| Path::new(directory).join(name))
        .find(|candidate| is_executable(candidate.as_os_str()))
}

fn is_executable(path: &OsStr) -> bool {
    CString::new(path.as_encoded_bytes()).is_ok_and(|path| {
        // SAFETY: path is a live NUL-terminated string.
        unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
    })
}

pub fn run_fixed_command(
    name: &str,
    arguments: &[&str],
    limits: CommandLimits,
    cancel: &CancelToken,
) -> CommandOutcome {
    run_fixed_command_in(name, arguments, limits, &tool_environment(), cancel)
}

pub fn run_fixed_command_in(
    name: &str,
    arguments: &[&str],
    limits: CommandLimits,
    environment: &ToolEnvironment,
    cancel: &CancelToken,
) -> CommandOutcome {
    if cancel.is_cancelled() {
        return unanswered(format!(
            "{name} was cancelled before it started; nothing was run."
        ));
    }
    let Some(executable) = resolve_trusted_executable(name) else {
        return unanswered(format!(
            "{name} was not found in {}.",
            TRUSTED_DIRECTORIES.join(", ")
        ));
    };
    let program = executable.display().to_string();
    let mut command = Command::new(&executable);
    command
        .args(arguments)
        .env_clear()
        .envs(environment)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: setsid is async-signal-safe and touches no memory.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    match command.spawn() {
        Ok(child) => watch(child, &program, limits, cancel),
        Err(error) => spawn_failure(&program, &error),
    }
}

fn watch(
    mut child: Child,
    program: &str,
    limits: CommandLimits,
    cancel: &CancelToken,
) -> CommandOutcome {
    let mut pipes = Pipes::take(&mut child);
    let deadline = Instant::now() + Duration::from_millis(limits.timeout_milliseconds);
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut stopped: Option<(String, Instant)> = None;
    let mut status = None;
    loop {
        if !pipes.open() {
            status = child.try_wait().ok().flatten();
            if status.is_some() {
                break;
            }
        }
        if stopped
            .as_ref()
            .is_some_and(|(_, until)| Instant::now() >= *until)
        {
            break;
        }
        let mut overflowed = false;
        let read = pipes.pump(&mut |stream, bytes| {
            let kept = match stream {
                Stream::Stdout => &mut stdout,
                Stream::Stderr => &mut stderr,
            };
            let room = limits.max_output_bytes - kept.len();
            kept.extend_from_slice(&bytes[..bytes.len().min(room)]);
            overflowed |= stream == Stream::Stdout && bytes.len() > room;
        });
        if stopped.is_some() {
            continue;
        }
        let reason = if let Err(error) = read {
            format!(
                "Reading {program}'s output failed: {}.",
                sanitize_text(&error.to_string())
            )
        } else if overflowed {
            format!(
                "{program} wrote more than {} bytes and was stopped.",
                limits.max_output_bytes
            )
        } else if cancel.is_cancelled() {
            format!("{program} was cancelled and stopped.")
        } else if Instant::now() >= deadline {
            format!(
                "{program} did not finish within {} ms and was stopped.",
                limits.timeout_milliseconds
            )
        } else {
            continue;
        };
        kill_group(&child);
        stopped = Some((reason, Instant::now() + DRAIN));
    }
    if status.is_none() {
        thread::spawn(move || child.wait());
    }
    let stopped = stopped.map(|(reason, _)| reason);
    finish(
        program,
        status,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
        stopped,
    )
}

fn kill_group(child: &Child) {
    // SAFETY: the child is unreaped and leads its own group, so its number is still its own.
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
}

fn finish(
    program: &str,
    status: Option<ExitStatus>,
    stdout: String,
    stderr: String,
    stopped: Option<String>,
) -> CommandOutcome {
    let exit_code = status.and_then(|status| status.code());
    let signal = status.and_then(|status| status.signal());
    let denied = || {
        let text = stderr.to_ascii_lowercase();
        text.contains("permission denied") || text.contains("not permitted")
    };
    let capability = if let Some(reason) = stopped {
        missing(reason)
    } else if let Some(signal) = signal {
        missing(format!(
            "{program} was terminated by {}.",
            signal_name(signal)
        ))
    } else if exit_code == Some(0) {
        Capability {
            status: CapabilityStatus::Available,
            explanation: format!("{program} responded."),
        }
    } else if denied() {
        not_permitted(program)
    } else {
        let detail = match stderr.trim().lines().next() {
            Some(line) => sanitize_text(line),
            None => format!("exited with status {}", exit_code.unwrap_or(-1)),
        };
        missing(format!("{program} failed: {detail}"))
    };
    CommandOutcome {
        capability,
        stdout,
        stderr,
        exit_code,
    }
}

fn spawn_failure(program: &str, error: &io::Error) -> CommandOutcome {
    let capability = match error.kind() {
        io::ErrorKind::NotFound => missing(format!("{program} disappeared before it could run.")),
        io::ErrorKind::PermissionDenied => not_permitted(program),
        _ => missing(format!(
            "{program} could not be started: {}",
            sanitize_text(&error.to_string())
        )),
    };
    CommandOutcome {
        capability,
        ..unanswered(String::new())
    }
}

fn missing(explanation: String) -> Capability {
    Capability {
        status: CapabilityStatus::MissingTool,
        explanation,
    }
}

fn not_permitted(program: &str) -> Capability {
    Capability {
        status: CapabilityStatus::PermissionDenied,
        explanation: format!("{program} could not be run by this user."),
    }
}

pub(crate) fn unanswered(explanation: String) -> CommandOutcome {
    CommandOutcome {
        capability: missing(explanation),
        stdout: String::new(),
        stderr: String::new(),
        exit_code: None,
    }
}

fn signal_name(signal: i32) -> String {
    match signal {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGTERM => "SIGTERM",
        libc::SIGSYS => "SIGSYS",
        other => return format!("signal {other}"),
    }
    .into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stream {
    Stdout,
    Stderr,
}

pub(crate) struct Pipes {
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
}

impl Pipes {
    pub(crate) fn take(child: &mut Child) -> Self {
        Self {
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
        }
    }

    pub(crate) fn open(&self) -> bool {
        self.stdout.is_some() || self.stderr.is_some()
    }

    pub(crate) fn pump(&mut self, on_data: &mut dyn FnMut(Stream, &[u8])) -> io::Result<()> {
        if !self.open() {
            thread::sleep(EXIT_TICK);
            return Ok(());
        }
        let mut ready = [
            interest(self.stdout.as_ref().map(AsRawFd::as_raw_fd)),
            interest(self.stderr.as_ref().map(AsRawFd::as_raw_fd)),
        ];
        // SAFETY: ready is a live array of the length given.
        let count = unsafe {
            libc::poll(
                ready.as_mut_ptr(),
                ready.len() as libc::nfds_t,
                TICK.as_millis() as libc::c_int,
            )
        };
        if count <= 0 {
            return Ok(());
        }
        let first = drain(&mut self.stdout, ready[0], Stream::Stdout, on_data);
        first.and(drain(&mut self.stderr, ready[1], Stream::Stderr, on_data))
    }
}

fn interest(descriptor: Option<RawFd>) -> libc::pollfd {
    libc::pollfd {
        fd: descriptor.unwrap_or(-1),
        events: libc::POLLIN,
        revents: 0,
    }
}

fn drain(
    pipe: &mut Option<impl Read>,
    ready: libc::pollfd,
    stream: Stream,
    on_data: &mut dyn FnMut(Stream, &[u8]),
) -> io::Result<()> {
    let Some(reader) = pipe.as_mut().filter(|_| ready.revents != 0) else {
        return Ok(());
    };
    let mut buffer = [0; 64 * 1024];
    match reader.read(&mut buffer) {
        Ok(0) => *pipe = None,
        Ok(count) => on_data(stream, &buffer[..count]),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
        Err(error) => {
            *pipe = None;
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str, timeout_milliseconds: u64, max_output_bytes: usize) -> CommandOutcome {
        let limits = CommandLimits {
            timeout_milliseconds,
            max_output_bytes,
        };
        run_fixed_command("sh", &["-c", script], limits, &CancelToken::new())
    }

    #[test]
    fn only_plain_names_in_trusted_directories_resolve() {
        assert_eq!(resolve_trusted_executable("sh"), Some("/usr/bin/sh".into()));
        for name in [
            "",
            "../bin/sh",
            "/bin/sh",
            "Sh",
            "-sh",
            "disktop-no-such-tool",
        ] {
            assert_eq!(resolve_trusted_executable(name), None, "{name}");
        }
        assert_eq!(TRUSTED_PATH, TRUSTED_DIRECTORIES.join(":"));
    }

    #[test]
    fn each_way_of_ending_has_its_own_explanation() {
        for (script, status, explanation, code) in [
            (
                "printf ok",
                CapabilityStatus::Available,
                " responded.",
                Some(0),
            ),
            (
                "exit 3",
                CapabilityStatus::MissingTool,
                "exited with status 3",
                Some(3),
            ),
            (
                "printf '\\033[2Jgone\\n' >&2; exit 3",
                CapabilityStatus::MissingTool,
                "gone",
                Some(3),
            ),
            (
                "echo 'x: Permission denied' >&2; exit 1",
                CapabilityStatus::PermissionDenied,
                "by this user",
                Some(1),
            ),
            (
                "kill -TERM $$",
                CapabilityStatus::MissingTool,
                "terminated by SIGTERM.",
                None,
            ),
        ] {
            let outcome = shell(script, 5_000, 1024);
            assert_eq!(outcome.capability.status, status, "{script}");
            assert!(
                outcome.capability.explanation.contains(explanation),
                "{script}"
            );
            assert!(!outcome.capability.explanation.contains('\u{1b}'));
            assert_eq!(outcome.exit_code, code, "{script}");
        }
        let absent = run_fixed_command(
            "disktop-no-such-tool",
            &[],
            DEFAULT_LIMITS,
            &CancelToken::new(),
        );
        assert_eq!(
            absent.capability.explanation,
            "disktop-no-such-tool was not found in /usr/bin, /bin, /usr/sbin, /sbin."
        );
    }

    #[test]
    fn a_query_past_its_time_limit_is_killed_with_its_descendants() {
        let begun = Instant::now();
        let outcome = shell("trap '' TERM; sleep 20 & echo $!; wait", 200, 1024);
        assert!(begun.elapsed() < Duration::from_secs(5));
        assert!(
            outcome
                .capability
                .explanation
                .contains("did not finish within 200 ms")
        );
        let descendant = outcome.stdout.trim().to_owned();
        assert!(!descendant.is_empty());
        let alive = || {
            std::fs::read_to_string(format!("/proc/{descendant}/stat"))
                .is_ok_and(|stat| !stat.contains(") Z") && !stat.contains(") X"))
        };
        while alive() && begun.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!alive());
    }

    #[test]
    fn output_past_the_bound_is_a_failure_rather_than_a_short_answer() {
        let outcome = shell(
            "while :; do printf xxxxxxxxxxxxxxxx; done",
            5_000,
            64 * 1024,
        );
        assert_eq!(outcome.capability.status, CapabilityStatus::MissingTool);
        assert!(
            outcome
                .capability
                .explanation
                .contains("more than 65536 bytes")
        );
        assert_eq!(outcome.stdout.len(), 64 * 1024);
    }

    #[test]
    fn a_query_reads_nothing_and_has_no_terminal() {
        let outcome = shell("cat; (: < /dev/tty) 2>/dev/null || echo none", 3_000, 1024);
        assert_eq!(outcome.stdout, "none\n");
    }

    #[test]
    fn a_query_sees_only_the_chosen_variables() {
        let given = BTreeMap::from([
            ("HOME", "/home/example"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("DOCKER_HOST", "unix:///run/user/1000/docker.sock"),
            ("DOCKER_CONTEXT", "rootless"),
            ("CONTAINER_HOST", "unix:///run/user/1000/podman/podman.sock"),
            ("AWS_SECRET_ACCESS_KEY", "do-not-pass"),
            ("LD_PRELOAD", "/tmp/evil.so"),
            ("PATH", "/home/example/bin:/usr/bin"),
        ]);
        let environment = tool_environment_from(&|name| given.get(name).map(OsString::from));
        let outcome = run_fixed_command_in(
            "env",
            &[],
            DEFAULT_LIMITS,
            &environment,
            &CancelToken::new(),
        );
        let mut seen: Vec<_> = outcome.stdout.lines().collect();
        seen.sort_unstable();
        assert_eq!(
            seen,
            [
                "CONTAINER_HOST=unix:///run/user/1000/podman/podman.sock",
                "DOCKER_CONTEXT=rootless",
                "DOCKER_HOST=unix:///run/user/1000/docker.sock",
                "HOME=/home/example",
                "LC_ALL=C",
                "PATH=/usr/bin:/bin:/usr/sbin:/sbin",
                "XDG_RUNTIME_DIR=/run/user/1000",
            ]
        );
    }

    #[test]
    fn cancelling_stops_a_running_query_and_prevents_a_new_one() {
        let cancel = CancelToken::new();
        let canceller = cancel.clone();
        let thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            canceller.cancel();
        });
        let begun = Instant::now();
        let stopped = run_fixed_command("sh", &["-c", "sleep 20 & wait"], DEFAULT_LIMITS, &cancel);
        thread.join().unwrap();
        assert!(
            stopped
                .capability
                .explanation
                .contains("was cancelled and stopped")
        );
        assert!(begun.elapsed() < Duration::from_secs(2));
        let never = run_fixed_command("sh", &["-c", "printf no"], DEFAULT_LIMITS, &cancel);
        assert_eq!(never.stdout, "");
        assert!(never.capability.explanation.contains("before it started"));
    }
}
