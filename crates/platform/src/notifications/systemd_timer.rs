use std::fs::DirBuilder;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::Arc;

use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::models::{Capability, CapabilityStatus};
use disktop_core::domain::paths::{RawPath, sanitize_text};
use disktop_core::domain::timer::{SERVICE_UNIT, TIMER_MARKER, TIMER_UNIT, TimerUnits};
use disktop_core::ports::timer::{TimerOutcome, TimerUnit, UnitState, UserTimerPort};
use disktop_core::{CancelToken, Error, Result};
use disktop_storage::files::{read_own_file, write_file_atomically};

use crate::notifications::first_line;
use crate::process::{
    CommandLimits, CommandOutcome, DEFAULT_LIMITS, resolve_trusted_executable, run_fixed_command,
};

const MAX_UNIT_BYTES: u64 = 64 * 1024;
const UNIT_MODE: u32 = 0o644;
const NAMES: [&str; 2] = [SERVICE_UNIT, TIMER_UNIT];
const LIMITS: CommandLimits = CommandLimits {
    timeout_milliseconds: 30_000,
    ..DEFAULT_LIMITS
};

pub type Systemctl = Arc<dyn Fn(&[&str]) -> CommandOutcome + Send + Sync>;

pub struct SystemdUserTimer {
    unit_directory: PathBuf,
    systemctl: Systemctl,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Absent,
    Ours,
    Foreign,
}

impl Owner {
    fn state(self) -> UnitState {
        match self {
            Self::Absent => UnitState::Absent,
            Self::Ours => UnitState::Written,
            Self::Foreign => UnitState::KeptForeign,
        }
    }
}

impl SystemdUserTimer {
    pub fn new(unit_directory: impl Into<PathBuf>) -> Self {
        Self::with_systemctl(unit_directory, Arc::new(run_systemctl))
    }

    pub fn with_systemctl(unit_directory: impl Into<PathBuf>, systemctl: Systemctl) -> Self {
        Self {
            unit_directory: unit_directory.into(),
            systemctl,
        }
    }

    fn probe(&self) -> Capability {
        let answer = (self.systemctl)(&["--user", "show-environment"]);
        if answer.exit_code == Some(0) {
            return Capability {
                status: CapabilityStatus::Available,
                explanation: "A systemd user instance answered.".into(),
            };
        }
        Capability {
            status: CapabilityStatus::MissingTool,
            explanation: format!(
                "No systemd user instance is reachable: {}",
                sanitize_text(first_line(&answer.stderr))
            ),
        }
    }

    fn owners(&self) -> [Owner; 2] {
        NAMES.map(|name| {
            match read_own_file(&self.unit_directory.join(name), MAX_UNIT_BYTES, true) {
                Ok(text) if text.starts_with(TIMER_MARKER) => Owner::Ours,
                Err(error) if error.kind() == io::ErrorKind::NotFound => Owner::Absent,
                _ => Owner::Foreign,
            }
        })
    }

    fn outcome(
        &self,
        capability: Capability,
        states: [UnitState; 2],
        enabled: bool,
    ) -> TimerOutcome {
        TimerOutcome {
            capability,
            units: NAMES
                .into_iter()
                .zip(states)
                .map(|(name, state)| TimerUnit {
                    name: name.into(),
                    path: RawPath::from_bytes(
                        self.unit_directory.join(name).as_os_str().as_bytes(),
                    ),
                    state,
                })
                .collect(),
            enabled,
            refused: false,
            failure: None,
        }
    }

    fn change(&self, arguments: &[&str], recovery: &str) -> Option<OperationFailure> {
        let answer = (self.systemctl)(&[&["--user"], arguments].concat());
        if answer.exit_code == Some(0) {
            return None;
        }
        let lower = answer.stderr.to_lowercase();
        let denied = ["permission", "access denied", "authentication"]
            .iter()
            .any(|word| lower.contains(word));
        let diagnostic: String = answer.stderr.trim().chars().take(2048).collect();
        let diagnostic = if diagnostic.is_empty() {
            "no diagnostic was returned".into()
        } else {
            sanitize_text(&diagnostic)
        };
        Some(OperationFailure::new(
            if denied {
                OperationFailureCode::PermissionDenied
            } else {
                OperationFailureCode::InternalError
            },
            format!(
                "systemctl --user {} failed: {diagnostic}. {recovery}",
                arguments.join(" ")
            ),
        ))
    }
}

impl UserTimerPort for SystemdUserTimer {
    fn install(&self, units: &TimerUnits) -> Result<TimerOutcome> {
        let capability = self.probe();
        if capability.status != CapabilityStatus::Available {
            return Ok(self.outcome(capability, [UnitState::Absent; 2], false));
        }
        let owners = self.owners();
        if owners.contains(&Owner::Foreign) {
            return Ok(TimerOutcome {
                refused: true,
                ..self.outcome(capability, owners.map(Owner::state), false)
            });
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(&self.unit_directory)
            .map_err(internal)?;
        for (name, contents) in NAMES.into_iter().zip([&units.service, &units.timer]) {
            write_file_atomically(&self.unit_directory.join(name), contents, UNIT_MODE, true)
                .map_err(internal)?;
        }
        let failure = self
            .change(&["daemon-reload"], "The units were written but were not enabled. Retry 'disktop timer install' when the user instance is reachable.")
            .or_else(|| self.change(&["enable", "--now", TIMER_UNIT], "The units remain installed; retry 'disktop timer install' after resolving the systemd error."));
        Ok(TimerOutcome {
            enabled: failure.is_none(),
            failure,
            ..self.outcome(capability, [UnitState::Written; 2], false)
        })
    }

    fn uninstall(&self) -> Result<TimerOutcome> {
        let capability = self.probe();
        let reachable = capability.status == CapabilityStatus::Available;
        let owners = self.owners();
        if owners.contains(&Owner::Foreign) {
            return Ok(TimerOutcome {
                refused: true,
                ..self.outcome(capability, owners.map(Owner::state), false)
            });
        }
        if reachable
            && owners[1] == Owner::Ours
            && let Some(failure) = self.change(&["disable", "--now", TIMER_UNIT], "The units were kept because the timer could still be running. Retry 'disktop timer uninstall' after resolving the systemd error.")
        {
            return Ok(TimerOutcome {
                failure: Some(failure),
                ..self.outcome(capability, owners.map(Owner::state), true)
            });
        }
        let mut states = [UnitState::Absent; 2];
        for (index, name) in NAMES.into_iter().enumerate() {
            if owners[index] == Owner::Ours {
                std::fs::remove_file(self.unit_directory.join(name)).map_err(internal)?;
                states[index] = UnitState::Removed;
            }
        }
        let failure = reachable
            .then(|| self.change(&["daemon-reload"], "The timer was stopped and the units removed. Run 'systemctl --user daemon-reload' to refresh the user instance."))
            .flatten();
        Ok(TimerOutcome {
            failure,
            ..self.outcome(capability, states, false)
        })
    }
}

fn internal(error: io::Error) -> Error {
    Error::Internal(error.to_string())
}

fn run_systemctl(arguments: &[&str]) -> CommandOutcome {
    let mut outcome = run_fixed_command("systemctl", arguments, LIMITS, &CancelToken::new());
    if resolve_trusted_executable("systemctl").is_none() {
        outcome.stderr = "systemctl is not installed in a trusted system directory.".into();
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::testing::answer;
    use disktop_core::domain::timer::render_units;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::Mutex;
    use tempfile::TempDir;

    const PROBE: &str = "--user show-environment";
    const RELOAD: &str = "--user daemon-reload";
    const ENABLE: &str = "--user enable --now disktop-alerts.timer";
    const DISABLE: &str = "--user disable --now disktop-alerts.timer";

    struct Fixture {
        _root: TempDir,
        directory: PathBuf,
        calls: Arc<Mutex<Vec<String>>>,
        timer: SystemdUserTimer,
    }

    fn fixture(failing: &'static [(&'static str, &'static str)]) -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("systemd/user");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let timer = SystemdUserTimer::with_systemctl(
            &directory,
            Arc::new(move |arguments: &[&str]| {
                let call = arguments.join(" ");
                let failure = failing.iter().find(|(command, _)| *command == call);
                seen.lock().unwrap().push(call);
                answer(
                    Some(i32::from(failure.is_some())),
                    failure.map_or("", |(_, why)| why),
                )
            }),
        );
        Fixture {
            _root: root,
            directory,
            calls,
            timer,
        }
    }

    impl Fixture {
        fn install(&self) -> TimerOutcome {
            self.timer
                .install(&render_units("/usr/bin/disktop").unwrap())
                .unwrap()
        }

        fn calls(&self) -> Vec<String> {
            std::mem::take(&mut self.calls.lock().unwrap())
        }

        fn at(&self, name: &str) -> PathBuf {
            self.directory.join(name)
        }
    }

    fn states(outcome: &TimerOutcome) -> Vec<UnitState> {
        outcome.units.iter().map(|unit| unit.state).collect()
    }

    fn is_ours(path: &Path) -> bool {
        fs::read_to_string(path).unwrap().starts_with(TIMER_MARKER)
    }

    #[test]
    fn install_writes_marked_units_reloads_and_enables() {
        let fixture = fixture(&[]);
        let outcome = fixture.install();
        assert_eq!(outcome.capability.status, CapabilityStatus::Available);
        assert!(outcome.enabled && outcome.failure.is_none());
        assert_eq!(states(&outcome), [UnitState::Written; 2]);
        assert!(is_ours(&fixture.at(SERVICE_UNIT)));
        let mode = fs::metadata(fixture.at(TIMER_UNIT))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644);
        assert_eq!(fixture.calls(), [PROBE, RELOAD, ENABLE]);
    }

    #[test]
    fn a_foreign_unit_is_never_overwritten_stopped_or_removed() {
        let foreign = "[Service]\nExecStart=/somebody/else\n";
        let fixture = fixture(&[]);
        fs::create_dir_all(&fixture.directory).unwrap();
        fs::write(fixture.at(SERVICE_UNIT), foreign).unwrap();
        let outcome = fixture.install();
        assert!(outcome.refused);
        assert_eq!(
            states(&outcome),
            [UnitState::KeptForeign, UnitState::Absent]
        );
        assert_eq!(
            fs::read_to_string(fixture.at(SERVICE_UNIT)).unwrap(),
            foreign
        );
        assert_eq!(fixture.calls(), [PROBE]);

        fs::remove_file(fixture.at(SERVICE_UNIT)).unwrap();
        fixture.install();
        fs::write(fixture.at(TIMER_UNIT), foreign).unwrap();
        fixture.calls();
        assert!(fixture.timer.uninstall().unwrap().refused);
        assert_eq!(fixture.calls(), [PROBE]);
        assert_eq!(fs::read_to_string(fixture.at(TIMER_UNIT)).unwrap(), foreign);
        assert!(is_ours(&fixture.at(SERVICE_UNIT)));
    }

    #[test]
    fn a_directory_in_a_units_place_is_foreign_not_absent() {
        let fixture = fixture(&[]);
        fs::create_dir_all(fixture.at(SERVICE_UNIT)).unwrap();
        assert!(fixture.install().refused);
        assert!(fixture.at(SERVICE_UNIT).is_dir());
    }

    #[test]
    fn uninstall_removes_the_units_and_can_run_twice() {
        let fixture = fixture(&[]);
        fixture.install();
        let first = fixture.timer.uninstall().unwrap();
        assert_eq!(states(&first), [UnitState::Removed; 2]);
        let second = fixture.timer.uninstall().unwrap();
        assert_eq!(states(&second), [UnitState::Absent; 2]);
    }

    #[test]
    fn a_failed_reload_never_enables_the_timer() {
        let fixture = fixture(&[(RELOAD, "Failed to connect to bus")]);
        let outcome = fixture.install();
        assert!(!outcome.enabled);
        let failure = outcome.failure.unwrap();
        assert_eq!(failure.code, OperationFailureCode::InternalError);
        assert!(
            failure
                .message
                .starts_with("systemctl --user daemon-reload failed: Failed to connect to bus. ")
        );
        assert_eq!(fixture.calls(), [PROBE, RELOAD]);
        assert!(is_ours(&fixture.at(TIMER_UNIT)));
    }

    #[test]
    fn a_failed_disable_keeps_both_units() {
        let fixture = fixture(&[(DISABLE, "Access denied")]);
        fixture.install();
        fixture.calls();
        let outcome = fixture.timer.uninstall().unwrap();
        let failure = outcome.failure.as_ref().unwrap();
        assert_eq!(failure.code, OperationFailureCode::PermissionDenied);
        assert!(failure.message.contains("units were kept"));
        assert!(outcome.enabled);
        assert_eq!(states(&outcome), [UnitState::Written; 2]);
        assert!(NAMES.iter().all(|name| is_ours(&fixture.at(name))));
        assert_eq!(fixture.calls(), [PROBE, DISABLE]);
    }

    #[test]
    fn nothing_is_written_without_a_user_instance() {
        let fixture = fixture(&[(PROBE, "Failed to connect to bus: No medium found\nmore")]);
        let outcome = fixture.install();
        assert_eq!(outcome.capability.status, CapabilityStatus::MissingTool);
        assert_eq!(
            outcome.capability.explanation,
            "No systemd user instance is reachable: Failed to connect to bus: No medium found"
        );
        assert!(!fixture.directory.exists());
    }
}
