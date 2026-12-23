use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use disktop_core::CancelToken;
use disktop_core::domain::paths::sanitize_text;
use disktop_core::ports::admin::{AdminAccess, AdminPort, AdminVerdict, Secret};

use crate::privilege::{
    PASSWORD_PROMPT, SpawnOptions, SpawnResult, asked_again, effective_user, is_policy_denial,
    spawn_command, sudo_refusal,
};
use crate::process::{ToolEnvironment, resolve_trusted_executable, tool_environment};

pub(crate) const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const PASSWORD_TIMEOUT: Duration = Duration::from_secs(120);
const KILL_GRACE: Duration = Duration::from_secs(1);

const REJECTED: &str = "Wrong password. Try again.";
const CANCELLED: &str = "The check for administrator access was cancelled.";
const NO_SUDO: &str = "sudo is not installed in a trusted system directory.";
const NO_TICKET: &str = "sudo accepted the password but keeps no login that Disktop can reuse (timestamp_timeout=0 or timestamp_type=ppid).";

struct SudoAdmin {
    euid: u32,
    sudo: Option<PathBuf>,
    environment: ToolEnvironment,
    ticket: AtomicBool,
}

pub fn create_admin() -> Arc<dyn AdminPort> {
    Arc::new(SudoAdmin {
        euid: effective_user(),
        sudo: resolve_trusted_executable("sudo"),
        environment: tool_environment(),
        ticket: AtomicBool::new(false),
    })
}

impl SudoAdmin {
    fn sudo(
        &self,
        arguments: &[&str],
        secret: Option<&Secret>,
        cancel: &CancelToken,
    ) -> Option<SpawnResult> {
        let argv: Vec<_> = arguments.iter().map(OsString::from).collect();
        let options = SpawnOptions {
            interactive: false,
            timeout: if secret.is_some() {
                PASSWORD_TIMEOUT
            } else {
                CHECK_TIMEOUT
            },
            environment: &self.environment,
            escalated: false,
            kill_grace: KILL_GRACE,
            input: secret,
        };
        Some(spawn_command(self.sudo.as_ref()?, &argv, &options, cancel))
    }

    fn check(&self, arguments: &[&str], cancel: &CancelToken) -> AdminAccess {
        if self.euid == 0 {
            return AdminAccess::Ready;
        }
        let Some(result) = self.sudo(arguments, None, cancel) else {
            return AdminAccess::Unavailable(NO_SUDO.into());
        };
        let stderr = String::from_utf8_lossy(&result.stderr);
        if cancel.is_cancelled() {
            AdminAccess::Unavailable(CANCELLED.into())
        } else if result.exit_code == Some(0) {
            AdminAccess::Ready
        } else if asks_for_password(&stderr) {
            AdminAccess::NeedsPassword
        } else {
            AdminAccess::Unavailable(explain(&result, &stderr))
        }
    }

    fn try_password(
        &self,
        arguments: &[&str],
        secret: &Secret,
        cancel: &CancelToken,
    ) -> AdminVerdict {
        if secret.is_empty() {
            return AdminVerdict::Rejected("No password was typed.".into());
        }
        let Some(result) = self.sudo(arguments, Some(secret), cancel) else {
            return AdminVerdict::Unavailable(NO_SUDO.into());
        };
        let stderr = String::from_utf8_lossy(&result.stderr);
        if cancel.is_cancelled() {
            AdminVerdict::Cancelled
        } else if result.exit_code == Some(0) {
            AdminVerdict::Granted
        } else if stderr.lines().any(is_policy_denial)
            || !(asked_again(&result.stderr) || rejects_password(&stderr))
        {
            AdminVerdict::Unavailable(explain(&result, &stderr))
        } else {
            let locked = stderr
                .lines()
                .find(|line| line.contains("account is locked"));
            AdminVerdict::Rejected(locked.map_or_else(|| REJECTED.into(), sanitize_text))
        }
    }
}

impl AdminPort for SudoAdmin {
    fn access(&self, cancel: &CancelToken) -> AdminAccess {
        self.check(&["-n", "-v"], cancel)
    }

    fn unlock(&self, secret: &Secret, cancel: &CancelToken) -> AdminVerdict {
        if self.access(cancel) == AdminAccess::Ready {
            return AdminVerdict::Granted;
        }
        self.ticket.store(true, Ordering::SeqCst);
        let verdict = self.try_password(&["-S", "-p", PASSWORD_PROMPT, "-v"], secret, cancel);
        if verdict != AdminVerdict::Granted {
            return verdict;
        }
        match self.access(cancel) {
            _ if cancel.is_cancelled() => AdminVerdict::Cancelled,
            AdminAccess::Ready => AdminVerdict::Granted,
            _ => AdminVerdict::Unavailable(NO_TICKET.into()),
        }
    }

    fn confirm_access(&self, cancel: &CancelToken) -> AdminAccess {
        self.check(&["-k", "-n", "-v"], cancel)
    }

    fn confirm(&self, secret: &Secret, cancel: &CancelToken) -> AdminVerdict {
        self.try_password(&["-k", "-S", "-p", PASSWORD_PROMPT, "-v"], secret, cancel)
    }

    fn release(&self) {
        if self.ticket.swap(false, Ordering::SeqCst) {
            self.sudo(&["-k"], None, &CancelToken::new());
        }
    }
}

fn asks_for_password(stderr: &str) -> bool {
    mentions(
        stderr,
        &[
            "a password is required",
            "authentication is required",
            "a terminal is required",
        ],
    )
}

fn rejects_password(stderr: &str) -> bool {
    mentions(
        stderr,
        &[
            "incorrect password attempt",
            "incorrect authentication attempt",
            "authentication failed",
            "sorry, try again",
            "account is locked",
            "no password was provided",
            "a password is required",
        ],
    )
}

fn mentions(stderr: &str, messages: &[&str]) -> bool {
    let stderr = stderr.to_ascii_lowercase();
    messages.iter().any(|message| stderr.contains(message))
}

fn explain(result: &SpawnResult, stderr: &str) -> String {
    let said = sudo_refusal(stderr)
        .or_else(|| stderr.lines().rev().find(|line| line.starts_with("sudo: ")));
    match (&result.error, said, result.exit_code) {
        (Some(error), ..) => format!("sudo could not be started: {}", sanitize_text(error)),
        (None, Some(line), _) => sanitize_text(line),
        (None, None, Some(code)) => format!("sudo exited with status {code}."),
        (None, None, None) => "sudo did not answer in time.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::thread;
    use std::time::Instant;
    use tempfile::{TempDir, tempdir};

    const PASSWORD: &str = "hunter2 ä";

    const STUB: &str = r#"#!/bin/sh
d=${0%/*}
printf '%s\n' "$*" >> "$d/calls"
tr '\0' ' ' < /proc/$$/cmdline >> "$d/seen"
env >> "$d/seen"
mode=$(cat "$d/mode")
[ "$mode" = hang ] && [ "$1" != -k ] && [ "$1" != -n ] && { trap '' TERM; exec sleep 20; }
fresh=; ask=; validate=; prompt=
while [ $# -gt 0 ]; do
  case $1 in
    -k) fresh=1 ;; -S) ask=1 ;; -v) validate=1 ;; -n) ;; -p) prompt=$2; shift ;;
  esac
  shift
done
echo 'sudo: unable to resolve host box: Name or service not known' >&2
[ -z "$validate" ] && { rm -f "$d/ticket"; exit 0; }
[ "$mode" = nopasswd ] && exit 0
[ "$mode" = broken ] && { echo 'sudo: effective uid is not 0, is sudo installed setuid root?' >&2; exit 1; }
[ -z "$fresh" ] && [ -e "$d/ticket" ] && exit 0
[ -z "$ask" ] && { echo 'sudo: a password is required' >&2; exit 1; }
printf %s "$prompt" >&2
IFS= read -r typed || { echo 'sudo: no password was provided' >&2; exit 1; }
if [ "$typed" != 'hunter2 ä' ]; then
  if [ "$mode" = insults ]; then echo 'Wrong!  You cheating scum!' >&2; else echo 'Sorry, try again.' >&2; fi
  [ "$mode" = locked ] && echo 'The account is locked due to 3 failed logins.' >&2
  [ "$mode" = once ] || {
    printf %s "$prompt" >&2
    trap 'echo SIGTERM >> "$d/second"' TERM
    read -r typed || echo 'end of input' >> "$d/second"
  }
  echo 'sudo: 1 incorrect password attempt' >&2
  exit 1
fi
[ "$mode" = outsider ] && { echo 'Sorry, user bob may not run sudo on box.' >&2; exit 1; }
[ -z "$fresh" ] && [ "$mode" != forgetful ] && : > "$d/ticket"
exit 0
"#;

    struct Stub {
        root: TempDir,
        admin: SudoAdmin,
    }

    impl Stub {
        fn new(mode: &str) -> Self {
            let root = tempdir().unwrap();
            let sudo = root.path().join("sudo");
            let written = root.path().join("written");
            fs::write(&written, STUB).unwrap();
            fs::set_permissions(&written, fs::Permissions::from_mode(0o755)).unwrap();
            let copied = std::process::Command::new("cp")
                .args(["-p".as_ref(), written.as_path(), sudo.as_path()])
                .status();
            assert!(copied.unwrap().success());
            fs::write(root.path().join("mode"), mode).unwrap();
            let admin = SudoAdmin {
                euid: 1000,
                sudo: Some(sudo),
                environment: tool_environment(),
                ticket: AtomicBool::new(false),
            };
            Self { root, admin }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.root.path().join(name)
        }

        fn calls(&self) -> Vec<String> {
            let calls = fs::read_to_string(self.path("calls")).unwrap_or_default();
            let calls = calls.replace(PASSWORD_PROMPT, "?");
            calls.lines().map(str::to_owned).collect()
        }

        fn has_ticket(&self) -> bool {
            self.path("ticket").exists()
        }
    }

    fn typed(text: &str) -> Secret {
        let mut secret = Secret::new();
        assert!(text.chars().all(|character| secret.push(character)));
        secret
    }

    fn live() -> CancelToken {
        CancelToken::new()
    }

    #[test]
    fn the_right_password_unlocks_and_release_takes_back_only_that_ticket() {
        let stub = Stub::new("");
        assert_eq!(stub.admin.access(&live()), AdminAccess::NeedsPassword);
        assert_eq!(
            stub.admin.unlock(&typed(PASSWORD), &live()),
            AdminVerdict::Granted
        );
        assert_eq!(stub.admin.access(&live()), AdminAccess::Ready);
        stub.admin.release();
        assert!(!stub.has_ticket());
        stub.admin.release();
        assert_eq!(
            stub.calls(),
            ["-n -v", "-n -v", "-S -p ? -v", "-n -v", "-n -v", "-k"]
        );

        let borrowed = Stub::new("");
        fs::write(borrowed.path("ticket"), "").unwrap();
        assert_eq!(
            borrowed.admin.unlock(&typed("wrong"), &live()),
            AdminVerdict::Granted
        );
        borrowed.admin.release();
        assert!(borrowed.has_ticket());
        assert_eq!(borrowed.calls(), ["-n -v"]);
    }

    #[test]
    fn a_wrong_password_is_rejected_and_nothing_is_unlocked() {
        for (mode, message) in [
            ("", REJECTED),
            ("once", REJECTED),
            ("insults", REJECTED),
            ("locked", "The account is locked due to 3 failed logins."),
        ] {
            let stub = Stub::new(mode);
            let rejected = AdminVerdict::Rejected(message.into());
            assert_eq!(stub.admin.unlock(&typed("wrong"), &live()), rejected);
            assert_eq!(stub.admin.confirm(&typed("wrong"), &live()), rejected);
            assert!(
                !stub.path("second").exists(),
                "a second answer counts as a second failed login"
            );
            assert!(!stub.has_ticket());
        }
        let stub = Stub::new("");
        assert!(matches!(
            stub.admin.confirm(&Secret::new(), &live()),
            AdminVerdict::Rejected(_)
        ));
        assert!(stub.calls().is_empty());
    }

    #[test]
    fn a_confirmation_ignores_a_ticket_and_leaves_it_as_it_was() {
        let stub = Stub::new("");
        assert_eq!(
            stub.admin.confirm(&typed(PASSWORD), &live()),
            AdminVerdict::Granted
        );
        assert!(!stub.has_ticket());
        stub.admin.unlock(&typed(PASSWORD), &live());
        assert_eq!(
            stub.admin.confirm_access(&live()),
            AdminAccess::NeedsPassword
        );
        assert!(matches!(
            stub.admin.confirm(&typed("wrong"), &live()),
            AdminVerdict::Rejected(_)
        ));
        assert_eq!(
            stub.admin.confirm(&typed(PASSWORD), &live()),
            AdminVerdict::Granted
        );
        assert!(stub.has_ticket());
        assert!(stub.calls().contains(&"-k -S -p ? -v".to_owned()));
    }

    #[test]
    fn an_account_without_a_password_is_ready_both_ways() {
        let stub = Stub::new("nopasswd");
        assert_eq!(stub.admin.access(&live()), AdminAccess::Ready);
        assert_eq!(stub.admin.confirm_access(&live()), AdminAccess::Ready);
        stub.admin.release();
        assert_eq!(stub.calls(), ["-n -v", "-k -n -v"]);
    }

    #[test]
    fn a_right_password_without_the_right_is_unavailable() {
        for (mode, reason) in [
            ("outsider", "Sorry, user bob may not run sudo on box."),
            ("forgetful", NO_TICKET),
        ] {
            let stub = Stub::new(mode);
            assert_eq!(stub.admin.access(&live()), AdminAccess::NeedsPassword);
            assert_eq!(
                stub.admin.unlock(&typed(PASSWORD), &live()),
                AdminVerdict::Unavailable(reason.into())
            );
        }
        let stub = Stub::new("broken");
        let AdminAccess::Unavailable(reason) = stub.admin.access(&live()) else {
            panic!("a sudo without its setuid bit cannot ask for a password");
        };
        assert!(reason.starts_with("sudo: effective uid is not 0"));
    }

    #[test]
    fn without_sudo_nothing_is_offered_and_root_needs_nothing() {
        let mut stub = Stub::new("");
        stub.admin.sudo = None;
        let missing = AdminAccess::Unavailable(NO_SUDO.into());
        assert_eq!(stub.admin.access(&live()), missing);
        assert_eq!(stub.admin.confirm_access(&live()), missing);
        for verdict in [
            stub.admin.unlock(&typed(PASSWORD), &live()),
            stub.admin.confirm(&typed(PASSWORD), &live()),
        ] {
            assert_eq!(verdict, AdminVerdict::Unavailable(NO_SUDO.into()));
        }
        stub.admin.release();
        stub.admin.euid = 0;
        assert_eq!(stub.admin.access(&live()), AdminAccess::Ready);
        assert_eq!(
            stub.admin.unlock(&typed(PASSWORD), &live()),
            AdminVerdict::Granted
        );
        assert!(stub.calls().is_empty());
    }

    #[test]
    fn cancelling_while_sudo_waits_returns_at_once() {
        let stub = Stub::new("hang");
        let cancel = live();
        let canceller = cancel.clone();
        let calls = stub.path("calls");
        thread::spawn(move || {
            let asked =
                |path: &Path| fs::read_to_string(path).is_ok_and(|calls| calls.contains("-S"));
            while !asked(&calls) {
                thread::sleep(Duration::from_millis(10));
            }
            canceller.cancel();
        });
        let begun = Instant::now();
        assert_eq!(
            stub.admin.unlock(&typed(PASSWORD), &cancel),
            AdminVerdict::Cancelled
        );
        assert!(begun.elapsed() < Duration::from_secs(5));
        assert!(!stub.has_ticket());
        assert_eq!(
            stub.admin.access(&cancel),
            AdminAccess::Unavailable(CANCELLED.into())
        );
        stub.admin.release();
        assert_eq!(stub.calls().last().unwrap(), "-k");
    }

    #[test]
    fn the_password_is_in_no_argument_or_environment() {
        let stub = Stub::new("");
        stub.admin.unlock(&typed(PASSWORD), &live());
        stub.admin.confirm(&typed(PASSWORD), &live());
        stub.admin.confirm_access(&live());
        stub.admin.release();
        let seen = fs::read_to_string(stub.path("seen")).unwrap();
        assert!(seen.contains("-S -p") && seen.contains("LC_ALL=C"));
        assert!(!seen.contains("hunter2"));
    }
}
