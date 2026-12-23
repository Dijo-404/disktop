use std::sync::Arc;

use disktop_core::Result;
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::models::{CapabilityStatus, RawPath, Warning};
use disktop_core::domain::timer::render_units;
use disktop_core::ports::timer::{TimerOutcome, UnitState, UserTimerPort};

#[derive(Clone, Debug, PartialEq)]
pub enum TimerResult {
    Done {
        outcome: TimerOutcome,
        warnings: Vec<Warning>,
    },
    Refused(OperationFailure),
}

pub struct TimerService {
    port: Arc<dyn UserTimerPort>,
    executable: RawPath,
}

impl TimerService {
    pub fn new(port: Arc<dyn UserTimerPort>, executable: RawPath) -> Self {
        Self { port, executable }
    }

    pub fn install(&self) -> Result<TimerResult> {
        let Some(executable) = self.executable.utf8() else {
            return Ok(refused(
                OperationFailureCode::InvalidInput,
                "Disktop's own path is not valid UTF-8, so it cannot be written into a unit file",
            ));
        };
        let units = match render_units(executable) {
            Ok(units) => units,
            Err(error) => {
                return Ok(refused(
                    OperationFailureCode::InvalidInput,
                    error.to_string(),
                ));
            }
        };
        let warnings = if executable.contains("/_npx/") {
            vec![Warning::new(
                "ephemeral-install",
                "Disktop is running from npx's cache, which can be cleared at any time. Install it globally so the timer keeps working.",
            )]
        } else {
            vec![]
        };
        Ok(settle(self.port.install(&units)?, warnings))
    }

    pub fn uninstall(&self) -> Result<TimerResult> {
        let outcome = self.port.uninstall()?;
        let removed = outcome
            .units
            .iter()
            .any(|unit| unit.state == UnitState::Removed);
        if removed && !outcome.refused && outcome.failure.is_none() {
            return Ok(TimerResult::Done {
                outcome,
                warnings: vec![],
            });
        }
        Ok(settle(outcome, vec![]))
    }
}

fn settle(outcome: TimerOutcome, warnings: Vec<Warning>) -> TimerResult {
    if let Some(failure) = outcome.failure {
        return TimerResult::Refused(failure);
    }
    if outcome.capability.status != CapabilityStatus::Available {
        return refused(
            OperationFailureCode::Unsupported,
            outcome.capability.explanation,
        );
    }
    if outcome.refused {
        let foreign: Vec<_> = outcome
            .units
            .iter()
            .filter(|unit| unit.state == UnitState::KeptForeign)
            .map(|unit| unit.path.display())
            .collect();
        return refused(
            OperationFailureCode::InvalidInput,
            format!(
                "{} exists and Disktop did not write it, so nothing was changed.",
                foreign.join(" and ")
            ),
        );
    }
    TimerResult::Done { outcome, warnings }
}

fn refused(code: OperationFailureCode, message: impl Into<String>) -> TimerResult {
    TimerResult::Refused(OperationFailure::new(code, message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::models::Capability;
    use disktop_core::domain::timer::{SERVICE_UNIT, TIMER_UNIT, TimerUnits};
    use disktop_core::ports::timer::TimerUnit;
    use std::sync::Mutex;

    struct Port {
        outcome: TimerOutcome,
        installed: Mutex<Vec<TimerUnits>>,
    }

    impl UserTimerPort for Port {
        fn install(&self, units: &TimerUnits) -> Result<TimerOutcome> {
            self.installed.lock().unwrap().push(units.clone());
            Ok(self.outcome.clone())
        }

        fn uninstall(&self) -> Result<TimerOutcome> {
            Ok(self.outcome.clone())
        }
    }

    fn outcome(status: CapabilityStatus, states: [UnitState; 2]) -> TimerOutcome {
        let unit = |name: &str, state| TimerUnit {
            name: name.into(),
            path: RawPath::from_utf8(&format!("/h/{name}")),
            state,
        };
        TimerOutcome {
            capability: Capability {
                status,
                explanation: "systemd answered.".into(),
            },
            units: vec![unit(SERVICE_UNIT, states[0]), unit(TIMER_UNIT, states[1])],
            enabled: true,
            refused: false,
            failure: None,
        }
    }

    fn service(executable: &[u8], outcome: TimerOutcome) -> (Arc<Port>, TimerService) {
        let port = Arc::new(Port {
            outcome,
            installed: Mutex::default(),
        });
        let service = TimerService::new(port.clone(), RawPath::from_bytes(executable));
        (port, service)
    }

    fn failure(result: Result<TimerResult>) -> OperationFailure {
        match result.unwrap() {
            TimerResult::Refused(failure) => failure,
            done => panic!("{done:?}"),
        }
    }

    const WRITTEN: [UnitState; 2] = [UnitState::Written; 2];
    const BINARY: &[u8] = b"/usr/bin/disktop";

    #[test]
    fn install_hands_the_port_units_that_run_this_executable() {
        let written = outcome(CapabilityStatus::Available, WRITTEN);
        for (executable, codes) in [
            (BINARY, &[][..]),
            (
                b"/home/a/.npm/_npx/1/node_modules/disktop/vendor/bin/disktop",
                &["ephemeral-install"],
            ),
        ] {
            let (port, timer) = service(executable, written.clone());
            let TimerResult::Done { outcome, warnings } = timer.install().unwrap() else {
                panic!("the install was refused");
            };
            assert_eq!(outcome, written);
            let found: Vec<_> = warnings.iter().map(|w| w.code.as_str()).collect();
            assert_eq!(found, codes);
            let text = std::str::from_utf8(executable).unwrap();
            assert_eq!(
                *port.installed.lock().unwrap(),
                [render_units(text).unwrap()]
            );
        }
    }

    #[test]
    fn an_executable_a_unit_cannot_name_is_refused_before_the_port_is_asked() {
        for executable in [&b"/a\nExecStart=/bin/sh"[..], b"/a\xff"] {
            let (port, timer) = service(executable, outcome(CapabilityStatus::Available, WRITTEN));
            let failure = failure(timer.install());
            assert_eq!(failure.code, OperationFailureCode::InvalidInput);
            assert!(port.installed.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn failures_foreign_units_and_a_missing_systemd_are_refusals() {
        let failed = TimerOutcome {
            failure: Some(OperationFailure::new(
                OperationFailureCode::PermissionDenied,
                "the units were kept",
            )),
            ..outcome(
                CapabilityStatus::Available,
                [UnitState::Removed, UnitState::Written],
            )
        };
        let foreign = TimerOutcome {
            refused: true,
            ..outcome(CapabilityStatus::Available, [UnitState::KeptForeign; 2])
        };
        let absent = outcome(CapabilityStatus::MissingTool, [UnitState::Absent; 2]);
        for (given, code, message) in [
            (
                failed,
                OperationFailureCode::PermissionDenied,
                "the units were kept",
            ),
            (
                foreign,
                OperationFailureCode::InvalidInput,
                "/h/disktop-alerts.service and /h/disktop-alerts.timer exists and Disktop did not write it, so nothing was changed.",
            ),
            (
                absent,
                OperationFailureCode::Unsupported,
                "systemd answered.",
            ),
        ] {
            let (_, timer) = service(BINARY, given);
            for result in [timer.install(), timer.uninstall()] {
                assert_eq!(failure(result), OperationFailure::new(code, message));
            }
        }
    }

    #[test]
    fn units_removed_without_a_systemd_instance_are_a_finished_uninstall() {
        let removed = outcome(CapabilityStatus::MissingTool, [UnitState::Removed; 2]);
        let nothing = outcome(CapabilityStatus::Available, [UnitState::Absent; 2]);
        for given in [removed, nothing] {
            let (_, timer) = service(BINARY, given.clone());
            assert_eq!(
                timer.uninstall().unwrap(),
                TimerResult::Done {
                    outcome: given,
                    warnings: vec![]
                }
            );
        }
    }
}
