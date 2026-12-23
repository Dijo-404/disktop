use std::ffi::OsString;
use std::io::{self, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use disktop_core::CancelToken;
use disktop_core::domain::managers::{MANAGER_TOOLS, ManagerCommand, ManagerPrivilege};
use disktop_core::domain::paths::sanitize_text;
use disktop_core::ports::admin::Secret;
use disktop_core::ports::managers::{CommandRun, CommandRunner, CommandStatus, RunOptions};

use crate::process::{
    Pipes, Stream, ToolEnvironment, resolve_trusted_executable, tool_environment,
};

const OUTPUT_BYTES: usize = 4096;
const CAPTURE_BYTES: usize = 64 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const KILL_GRACE: Duration = Duration::from_secs(10);
const DRAIN: Duration = Duration::from_secs(1);
pub(crate) const PASSWORD_PROMPT: &str = "disktop-password\n";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Escalation {
    None,
    Sudo(Vec<OsString>),
    Pkexec(Vec<OsString>),
}

#[derive(Clone, Debug, Default)]
pub struct EscalationFacts {
    pub euid: u32,
    pub interactive: bool,
    pub sudo: Option<PathBuf>,
    pub pkexec: Option<PathBuf>,
}

pub fn escalation_for(
    privilege: ManagerPrivilege,
    facts: EscalationFacts,
) -> Result<Escalation, String> {
    if privilege == ManagerPrivilege::User || facts.euid == 0 {
        return Ok(Escalation::None);
    }
    match (facts.sudo, facts.pkexec) {
        (Some(sudo), _) => {
            let mut argv = vec![sudo.into()];
            if !facts.interactive {
                argv.push("-n".into());
            }
            argv.push("--".into());
            Ok(Escalation::Sudo(argv))
        }
        (None, Some(pkexec)) if facts.interactive => Ok(Escalation::Pkexec(vec![pkexec.into()])),
        _ => Err(
            "This needs administrator rights and neither sudo nor pkexec can ask for them here. Nothing was run."
                .into(),
        ),
    }
}

pub fn denied_by_escalation(
    escalation: &Escalation,
    exit_code: Option<i32>,
    stderr: &str,
) -> Option<String> {
    match (escalation, exit_code) {
        (Escalation::Sudo(_), Some(1)) => sudo_refusal(stderr).map(sanitize_text),
        (Escalation::Pkexec(_), Some(126 | 127)) => {
            Some("The request for administrator rights was refused.".into())
        }
        _ => None,
    }
}

pub(crate) fn sudo_refusal(stderr: &str) -> Option<&str> {
    stderr
        .lines()
        .find(|line| is_policy_denial(line) || is_sudo_failure(line))
}

pub(crate) fn is_policy_denial(line: &str) -> bool {
    if let Some(sorry) = line.strip_prefix("Sorry, user ") {
        return sorry.contains(" is not allowed to execute") || sorry.contains(" may not run sudo");
    }
    if line.starts_with("sudo: I'm sorry ") {
        return true;
    }
    line.split_once(' ').is_some_and(|(user, rest)| {
        !user.is_empty()
            && (rest.starts_with("is not in the sudoers file")
                || rest.starts_with("is not allowed to run sudo on "))
    })
}

fn is_sudo_failure(line: &str) -> bool {
    const REFUSALS: [&str; 18] = [
        "a password is required",
        "authentication is required",
        "authentication failed",
        "incorrect password attempt",
        "incorrect authentication attempt",
        "a terminal is required",
        "no password was provided",
        "you must have a tty",
        "account validation failure",
        "account or password is expired",
        "account expired",
        "password expired",
        "pam account management error",
        "pam authentication error",
        "unable to execute",
        "must be owned by uid",
        "effective uid is not",
        "no new privileges",
    ];
    line.strip_prefix("sudo: ").is_some_and(|message| {
        let message = message.to_ascii_lowercase();
        REFUSALS.iter().any(|refusal| message.contains(refusal))
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SpawnResult {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub error: Option<String>,
}

pub(crate) struct SpawnOptions<'a> {
    pub interactive: bool,
    pub timeout: Duration,
    pub environment: &'a ToolEnvironment,
    pub escalated: bool,
    pub kill_grace: Duration,
    pub input: Option<&'a Secret>,
}

type Spawn = dyn Fn(&Path, &[OsString], &SpawnOptions, &CancelToken) -> SpawnResult + Send + Sync;
type Resolve = dyn Fn(&str) -> Option<PathBuf> + Send + Sync;

struct LinuxCommandRunner {
    euid: u32,
    environment: ToolEnvironment,
    resolve: Box<Resolve>,
    spawn: Box<Spawn>,
}

pub fn create_command_runner() -> Arc<dyn CommandRunner> {
    Arc::new(LinuxCommandRunner {
        euid: effective_user(),
        environment: tool_environment(),
        resolve: Box::new(resolve_trusted_executable),
        spawn: Box::new(spawn_command),
    })
}

pub(crate) fn effective_user() -> u32 {
    // SAFETY: geteuid takes nothing and cannot fail.
    unsafe { libc::geteuid() }
}

impl CommandRunner for LinuxCommandRunner {
    fn run(
        &self,
        command: &ManagerCommand,
        privilege: ManagerPrivilege,
        options: RunOptions,
        cancel: &CancelToken,
    ) -> CommandRun {
        let tool = command.tool.as_str();
        if !MANAGER_TOOLS.contains(&tool) {
            return not_run(
                CommandStatus::MissingTool,
                format!("'{tool}' is not a manager tool Disktop runs."),
            );
        }
        let Some(executable) = (self.resolve)(tool) else {
            return not_run(
                CommandStatus::MissingTool,
                format!("{tool} is not installed in a trusted system directory."),
            );
        };
        let facts = EscalationFacts {
            euid: self.euid,
            interactive: options.interactive,
            sudo: (self.resolve)("sudo"),
            pkexec: (self.resolve)("pkexec"),
        };
        let escalation = match escalation_for(privilege, facts) {
            Ok(escalation) => escalation,
            Err(refusal) => return not_run(CommandStatus::Denied, refusal),
        };
        if cancel.is_cancelled() {
            return not_run(
                CommandStatus::NotStarted,
                "Stopped before this command started; it was never run.".into(),
            );
        }

        let mut argv = match &escalation {
            Escalation::None => Vec::new(),
            Escalation::Sudo(prefix) | Escalation::Pkexec(prefix) => prefix.clone(),
        };
        argv.push(executable.into());
        argv.extend(command.arguments.iter().map(OsString::from));
        let program = PathBuf::from(argv.remove(0));
        let result = (self.spawn)(
            &program,
            &argv,
            &SpawnOptions {
                interactive: options.interactive,
                timeout: COMMAND_TIMEOUT,
                environment: &self.environment,
                escalated: escalation != Escalation::None,
                kill_grace: KILL_GRACE,
                input: None,
            },
            cancel,
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        let (status, explanation) = if cancel.is_cancelled() {
            (
                CommandStatus::Cancelled,
                "Stopped while the command was running.".into(),
            )
        } else if let Some(reason) = denied_by_escalation(&escalation, result.exit_code, &stderr) {
            (CommandStatus::Denied, reason)
        } else if let Some(error) = &result.error {
            (CommandStatus::MissingTool, sanitize_text(error))
        } else {
            let explanation = match result.exit_code {
                Some(0) => format!("{tool} finished."),
                Some(code) => format!("{tool} exited with status {code}."),
                None => format!("{tool} exited with status null."),
            };
            (CommandStatus::Ran, explanation)
        };
        CommandRun {
            status,
            exit_code: result.exit_code,
            output: tail(&[result.stdout.as_slice(), &result.stderr].concat()),
            explanation,
        }
    }
}

fn not_run(status: CommandStatus, explanation: String) -> CommandRun {
    CommandRun {
        status,
        exit_code: None,
        output: String::new(),
        explanation,
    }
}

fn tail(bytes: &[u8]) -> String {
    let kept = &bytes[bytes.len().saturating_sub(OUTPUT_BYTES)..];
    sanitize_text(&String::from_utf8_lossy(kept))
}

pub(crate) fn spawn_command(
    program: &Path,
    argv: &[OsString],
    options: &SpawnOptions,
    cancel: &CancelToken,
) -> SpawnResult {
    spawn_signalled(program, argv, options, cancel, &signal_child)
}

pub(crate) fn asked_again(stderr: &[u8]) -> bool {
    let prompt = PASSWORD_PROMPT.as_bytes();
    let asked = stderr.windows(prompt.len()).filter(|text| *text == prompt);
    asked.count() > 1
}

fn signal_child(child: &Child, signal: i32) -> io::Result<()> {
    // SAFETY: the child has not been reaped, so its number is still its own.
    match unsafe { libc::kill(child.id() as libc::pid_t, signal) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn spawn_signalled(
    program: &Path,
    argv: &[OsString],
    options: &SpawnOptions,
    cancel: &CancelToken,
    signal: &dyn Fn(&Child, i32) -> io::Result<()>,
) -> SpawnResult {
    let mut command = Command::new(program);
    command
        .args(argv)
        .env_clear()
        .envs(options.environment)
        .stdin(match options.input {
            Some(_) => Stdio::piped(),
            None if options.interactive => Stdio::inherit(),
            None => Stdio::null(),
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if options.escalated && !options.interactive {
        // sudo does not relay a signal that comes from its own process group.
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return SpawnResult {
                error: Some(error.to_string()),
                ..SpawnResult::default()
            };
        }
    };
    let mut password = child.stdin.take();
    if let (Some(pipe), Some(secret)) = (&mut password, options.input) {
        let _ = pipe
            .write_all(secret.as_bytes())
            .and_then(|()| pipe.write_all(b"\n"));
    }

    let mut result = SpawnResult::default();
    let mut pipes = Pipes::take(&mut child);
    let deadline = Instant::now() + options.timeout;
    let mut kill_at = None;
    let mut asked = false;
    let mut ended = None;
    loop {
        if ended.is_none()
            && let Ok(Some(status)) = child.try_wait()
        {
            result.exit_code = status.code();
            result.signal = status.signal();
            ended = Some(Instant::now());
        }
        match ended {
            Some(at) if !pipes.open() || at.elapsed() >= DRAIN => return result,
            Some(_) => {}
            None if password.is_some() && asked_again(&result.stderr) => {
                // The end of its input or SIGTERM would have PAM count a second failed login.
                let _ = signal(&child, libc::SIGKILL);
                password = None;
            }
            None if !asked && (cancel.is_cancelled() || Instant::now() >= deadline) => {
                asked = true;
                let _ = signal(&child, libc::SIGTERM);
                kill_at = (!options.escalated).then(|| Instant::now() + options.kill_grace);
            }
            None if kill_at.is_some_and(|at| Instant::now() >= at) => {
                kill_at = None;
                let _ = signal(&child, libc::SIGKILL);
            }
            None => {}
        }
        let _ = pipes.pump(&mut |stream, bytes| {
            let kept = match stream {
                Stream::Stdout => &mut result.stdout,
                Stream::Stderr => &mut result.stderr,
            };
            kept.extend_from_slice(bytes);
            kept.drain(..kept.len().saturating_sub(CAPTURE_BYTES));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::thread;

    const SUDO: &str = "/usr/bin/sudo";
    const PKEXEC: &str = "/usr/bin/pkexec";

    fn words(argv: &[&str]) -> Vec<OsString> {
        argv.iter().map(OsString::from).collect()
    }

    #[test]
    fn escalation_follows_who_is_there_to_answer() {
        use ManagerPrivilege::{Root, User};
        let facts = |euid, interactive, sudo: bool, pkexec: bool| EscalationFacts {
            euid,
            interactive,
            sudo: sudo.then(|| SUDO.into()),
            pkexec: pkexec.then(|| PKEXEC.into()),
        };
        for (privilege, facts, expected) in [
            (
                Root,
                facts(1000, false, true, true),
                Some(Escalation::Sudo(words(&[SUDO, "-n", "--"]))),
            ),
            (
                Root,
                facts(1000, true, true, false),
                Some(Escalation::Sudo(words(&[SUDO, "--"]))),
            ),
            (
                Root,
                facts(1000, true, false, true),
                Some(Escalation::Pkexec(words(&[PKEXEC]))),
            ),
            (Root, facts(1000, false, false, true), None),
            (Root, facts(1000, true, false, false), None),
            (
                User,
                facts(1000, false, true, false),
                Some(Escalation::None),
            ),
            (Root, facts(0, false, false, false), Some(Escalation::None)),
        ] {
            let escalation = escalation_for(privilege, facts);
            assert_eq!(escalation.clone().ok(), expected);
            if let Err(refusal) = escalation {
                assert!(refusal.contains("administrator rights"));
            }
        }
    }

    #[test]
    fn a_refusal_by_sudo_is_told_apart_from_a_failed_command() {
        let sudo = Escalation::Sudo(Vec::new());
        let pkexec = Escalation::Pkexec(Vec::new());
        for (stderr, line) in [
            ("sudo: a password is required\n", 0),
            (
                "Sorry, try again.\nsudo: 3 incorrect password attempts\n",
                1,
            ),
            (
                "sudo: unable to resolve host box: x\nsudo: a password is required\n",
                1,
            ),
            (
                "bob is not in the sudoers file.\nThis incident has been reported.\n",
                0,
            ),
            ("bob is not allowed to run sudo on box.\n", 0),
            (
                "Sorry, user bob is not allowed to execute '/usr/bin/apt-get clean' as root on box.\n",
                0,
            ),
            ("Sorry, user bob may not run sudo on box.\n", 0),
            ("sudo: sorry, you must have a tty to run sudo\n", 0),
            (
                "sudo: Account expired or PAM config lacks an \"account\" section\n",
                0,
            ),
            (
                "sudo: The \"no new privileges\" flag is set, which prevents sudo\n",
                0,
            ),
            ("sudo: interactive authentication is required\n", 0),
            ("sudo: I'm sorry bob. I'm afraid I can't do that\n", 0),
        ] {
            let expected = stderr.lines().nth(line).map(str::to_owned);
            assert_eq!(denied_by_escalation(&sudo, Some(1), stderr), expected);
            assert_eq!(denied_by_escalation(&sudo, Some(0), stderr), None);
            assert_eq!(
                denied_by_escalation(&Escalation::None, Some(1), stderr),
                None
            );
        }
        for (escalation, code, stderr, denied) in [
            (
                &sudo,
                1,
                "E: Could not open lock file /var/lib/apt/lists/lock\n",
                false,
            ),
            (
                &sudo,
                1,
                "sudo: unable to resolve host box: Name or service not known\n",
                false,
            ),
            (&sudo, 1, "", false),
            (&pkexec, 126, "", true),
            (&pkexec, 127, "", true),
            (&pkexec, 1, "", false),
        ] {
            let denial = denied_by_escalation(escalation, Some(code), stderr);
            assert_eq!(denial.is_some(), denied, "{stderr}");
        }
    }

    struct Fake {
        euid: u32,
        tools: &'static [&'static str],
        result: SpawnResult,
        cancel_while_running: bool,
    }

    impl Default for Fake {
        fn default() -> Self {
            Self {
                euid: 1000,
                tools: &["apt-get", "sudo", "docker"],
                result: SpawnResult {
                    exit_code: Some(0),
                    ..SpawnResult::default()
                },
                cancel_while_running: false,
            }
        }
    }

    fn run(
        fake: Fake,
        command: (&str, &[&str]),
        privilege: ManagerPrivilege,
        cancel: &CancelToken,
    ) -> (CommandRun, Vec<Vec<OsString>>) {
        let spawned = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&spawned);
        let tools = fake.tools;
        let runner = LinuxCommandRunner {
            euid: fake.euid,
            environment: BTreeMap::from([("LC_ALL", "C".into())]),
            resolve: Box::new(move |name| {
                tools
                    .contains(&name)
                    .then(|| Path::new("/usr/bin").join(name))
            }),
            spawn: Box::new(move |program, argv, options, cancel| {
                assert_eq!(options.environment.len(), 1);
                assert!(options.input.is_none() && !options.interactive);
                assert_eq!(options.escalated, program == Path::new(SUDO));
                let mut call = vec![program.into()];
                call.extend_from_slice(argv);
                seen.lock().unwrap().push(call);
                if fake.cancel_while_running {
                    cancel.cancel();
                }
                fake.result.clone()
            }),
        };
        let command = ManagerCommand {
            tool: command.0.into(),
            arguments: command.1.iter().map(|word| (*word).into()).collect(),
        };
        let outcome = runner.run(&command, privilege, RunOptions::default(), cancel);
        let calls = spawned.lock().unwrap().clone();
        (outcome, calls)
    }

    const CLEAN: (&str, &[&str]) = ("apt-get", &["clean"]);

    #[test]
    fn a_root_command_runs_through_sudo_unless_already_root() {
        let cancel = CancelToken::new();
        let (outcome, calls) = run(Fake::default(), CLEAN, ManagerPrivilege::Root, &cancel);
        assert_eq!(
            (outcome.status, outcome.exit_code),
            (CommandStatus::Ran, Some(0))
        );
        assert_eq!(outcome.explanation, "apt-get finished.");
        assert_eq!(
            calls,
            [words(&[SUDO, "-n", "--", "/usr/bin/apt-get", "clean"])]
        );
        let root = Fake {
            euid: 0,
            ..Fake::default()
        };
        let (_, calls) = run(root, CLEAN, ManagerPrivilege::Root, &cancel);
        assert_eq!(calls, [words(&["/usr/bin/apt-get", "clean"])]);
    }

    #[test]
    fn what_cannot_run_is_never_spawned() {
        let stopped = CancelToken::new();
        stopped.cancel();
        for (tools, command, cancel, status) in [
            (
                &["sh", "sudo"] as &[&str],
                ("sh", &["-c", "true"] as &[&str]),
                CancelToken::new(),
                CommandStatus::MissingTool,
            ),
            (
                &["sudo"],
                CLEAN,
                CancelToken::new(),
                CommandStatus::MissingTool,
            ),
            (
                &["apt-get"],
                CLEAN,
                CancelToken::new(),
                CommandStatus::Denied,
            ),
            (
                &["apt-get", "sudo"],
                CLEAN,
                stopped,
                CommandStatus::NotStarted,
            ),
        ] {
            let fake = Fake {
                tools,
                ..Fake::default()
            };
            let (outcome, calls) = run(fake, command, ManagerPrivilege::Root, &cancel);
            assert_eq!((outcome.status, outcome.exit_code), (status, None));
            assert!(calls.is_empty());
        }
    }

    #[test]
    fn how_a_command_ended_decides_its_status() {
        let ended = |exit_code, stderr: &str| SpawnResult {
            exit_code,
            stderr: stderr.into(),
            ..SpawnResult::default()
        };
        for (result, cancelled, status, explanation) in [
            (
                ended(Some(1), "sudo: a password is required\n"),
                false,
                CommandStatus::Denied,
                "sudo: a password is required",
            ),
            (
                ended(Some(1), "sudo: unable to resolve host box: x\n"),
                false,
                CommandStatus::Ran,
                "apt-get exited with status 1.",
            ),
            (
                ended(Some(1), "bob is not in the sudoers file.\n"),
                false,
                CommandStatus::Denied,
                "bob is not in the sudoers file.",
            ),
            (
                ended(None, ""),
                true,
                CommandStatus::Cancelled,
                "Stopped while the command was running.",
            ),
            (
                SpawnResult {
                    error: Some("gone".into()),
                    ..ended(None, "")
                },
                false,
                CommandStatus::MissingTool,
                "gone",
            ),
        ] {
            let fake = Fake {
                result,
                cancel_while_running: cancelled,
                ..Fake::default()
            };
            let (outcome, _) = run(fake, CLEAN, ManagerPrivilege::Root, &CancelToken::new());
            assert_eq!(
                (outcome.status, outcome.explanation.as_str()),
                (status, explanation)
            );
        }
    }

    #[test]
    fn output_comes_back_sanitized_and_bounded() {
        let fake = Fake {
            result: SpawnResult {
                exit_code: Some(0),
                stdout: format!("{}\u{1b}[2Jend", "x".repeat(10_000)).into(),
                ..SpawnResult::default()
            },
            ..Fake::default()
        };
        let command = ("docker", &["image", "rm", "--", "x"] as &[&str]);
        let (outcome, _) = run(fake, command, ManagerPrivilege::User, &CancelToken::new());
        assert!(!outcome.output.contains('\u{1b}'));
        assert!(outcome.output.len() <= OUTPUT_BYTES + 64);
        assert!(outcome.output.ends_with("end"));
    }

    fn cancelled_after(delay: u64) -> CancelToken {
        let cancel = CancelToken::new();
        let canceller = cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(delay));
            canceller.cancel();
        });
        cancel
    }

    fn shell(
        script: &str,
        escalated: bool,
        cancel: &CancelToken,
        signal: &dyn Fn(&Child, i32) -> io::Result<()>,
    ) -> (SpawnResult, Duration) {
        let environment = BTreeMap::from([("PATH", "/usr/bin:/bin".into())]);
        let options = SpawnOptions {
            interactive: false,
            timeout: Duration::from_secs(60),
            environment: &environment,
            escalated,
            kill_grace: Duration::from_millis(200),
            input: None,
        };
        let begun = Instant::now();
        let argv = words(&["-c", script]);
        let result = spawn_signalled(Path::new("/bin/sh"), &argv, &options, cancel, signal);
        (result, begun.elapsed())
    }

    #[test]
    fn a_stopped_command_is_terminated_then_killed() {
        let (result, took) = shell(
            "trap '' TERM; exec sleep 20",
            false,
            &cancelled_after(100),
            &signal_child,
        );
        assert_eq!(result.signal, Some(libc::SIGKILL));
        assert!(took < Duration::from_secs(5));
        let before = CancelToken::new();
        before.cancel();
        let (result, took) = shell("exec sleep 20", false, &before, &signal_child);
        assert_eq!(result.signal, Some(libc::SIGTERM));
        assert!(took < Duration::from_secs(5));
    }

    #[test]
    fn an_escalated_command_gets_its_own_group_and_only_ever_sigterm() {
        let script = "trap 'sleep 0.5; exit 7' TERM; ps -o pgid= -p $$; echo $$; sleep 20 & wait";
        let (result, took) = shell(script, true, &cancelled_after(300), &signal_child);
        assert_eq!(result.exit_code, Some(7));
        assert!(took < Duration::from_secs(5));
        let text = String::from_utf8(result.stdout).unwrap();
        let mut numbers = text.split_whitespace();
        assert_eq!(numbers.next(), numbers.next());
    }

    #[test]
    fn a_command_that_cannot_be_signalled_is_waited_for() {
        let refuse = |_: &Child, _: i32| Err(io::Error::from_raw_os_error(libc::EPERM));
        let (result, took) = shell(
            "sleep 1; echo finished",
            true,
            &cancelled_after(50),
            &refuse,
        );
        assert_eq!((result.exit_code, result.error), (Some(0), None));
        assert_eq!(result.stdout, b"finished\n");
        assert!(took >= Duration::from_secs(1));
    }

    #[test]
    fn a_program_that_is_not_there_is_an_error() {
        let environment = BTreeMap::new();
        let options = SpawnOptions {
            interactive: false,
            timeout: Duration::from_secs(1),
            environment: &environment,
            escalated: false,
            kill_grace: Duration::from_secs(1),
            input: None,
        };
        let absent = Path::new("/disktop-no-such-tool");
        let result = spawn_command(absent, &[], &options, &CancelToken::new());
        assert!(result.error.is_some());
        assert_eq!(result.exit_code, None);
    }
}
