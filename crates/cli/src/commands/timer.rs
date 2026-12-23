use disktop_app::timer::TimerResult;
use disktop_core::Result;
use disktop_core::domain::models::Warning;
use serde_json::json;

use super::{
    emit, exit_for, print_lines, print_warnings, refuse, refuse_input, refuse_unsupported,
};
use crate::context::CliContext;
use crate::output::{EXIT, encode_capability, encode_raw_path};

pub struct TimerOptions {
    pub as_json: bool,
    pub action: String,
}

pub fn run_timer(context: &CliContext, options: &TimerOptions) -> Result<i32> {
    let as_json = options.as_json;
    let install = match options.action.as_str() {
        "install" => true,
        "uninstall" => false,
        _ => {
            let message = "'timer' takes 'install' or 'uninstall'.";
            return Ok(refuse_input(context, "timer", as_json, message));
        }
    };
    let Some(timer) = &context.timer else {
        let message = "This build has no timer support.";
        return Ok(refuse_unsupported(context, "timer", as_json, message));
    };
    let result = if install {
        timer.install()?
    } else {
        timer.uninstall()?
    };
    let (outcome, mut warnings) = match result {
        TimerResult::Done { outcome, warnings } => (outcome, warnings),
        TimerResult::Refused(failure) => {
            return Ok(refuse(
                context,
                "timer",
                as_json,
                failure,
                EXIT.operational_error,
            ));
        }
    };
    let complete = !install || outcome.enabled;
    let exit_code = exit_for(complete);
    if !complete {
        warnings.push(Warning::new(
            "timer-not-enabled",
            "The units were written but systemd did not enable the timer.",
        ));
    }

    if as_json {
        let units: Vec<_> = outcome
            .units
            .iter()
            .map(|unit| {
                json!({
                    "name": unit.name,
                    "path": encode_raw_path(&unit.path),
                    "state": unit.state.as_str(),
                })
            })
            .collect();
        let data = json!({
            "action": options.action,
            "capability": encode_capability(&outcome.capability),
            "units": units,
            "enabled": outcome.enabled,
        });
        emit(context, "timer", complete, exit_code, &warnings, data);
        return Ok(exit_code);
    }

    if install {
        context.output.stdout(if outcome.enabled {
            "Installed disktop-alerts.timer: it runs 'disktop alerts check --notify' hourly and never cleans anything.\nRemove it with 'disktop timer uninstall'.\n"
        } else {
            "Wrote the timer units, but systemd did not enable them.\n"
        });
    } else {
        let lines = outcome.units.iter();
        print_lines(
            context,
            lines.map(|unit| format!("{}: {}", unit.name, unit.state.as_str())),
        );
    }
    print_warnings(context, &warnings);
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use disktop_app::timer::TimerService;
    use disktop_core::Result;
    use disktop_core::domain::errors::OperationFailureCode;
    use disktop_core::domain::models::CapabilityStatus;
    use disktop_core::domain::timer::TimerUnits;
    use disktop_core::ports::timer::{TimerOutcome, TimerUnit, UnitState, UserTimerPort};
    use serde_json::json;

    use crate::commands::testing::{Fake, capability, failure, path};

    struct Port(TimerOutcome);

    impl UserTimerPort for Port {
        fn install(&self, _: &TimerUnits) -> Result<TimerOutcome> {
            Ok(self.0.clone())
        }

        fn uninstall(&self) -> Result<TimerOutcome> {
            Ok(self.0.clone())
        }
    }

    fn answering(outcome: TimerOutcome, executable: &str) -> Fake {
        let mut fake = Fake::new();
        let timer = TimerService::new(Arc::new(Port(outcome)), path(executable));
        fake.context.timer = Some(Arc::new(timer));
        fake
    }

    fn written(enabled: bool) -> TimerOutcome {
        TimerOutcome {
            capability: capability(CapabilityStatus::Available, "systemd answered."),
            units: vec![TimerUnit {
                name: "disktop-alerts.timer".into(),
                path: path("/h/disktop-alerts.timer"),
                state: UnitState::Written,
            }],
            enabled,
            refused: false,
            failure: None,
        }
    }

    #[test]
    fn an_install_is_complete_only_once_the_timer_is_on() {
        let installed = "/usr/bin/disktop";
        let cached = "/home/a/.npm/_npx/1/node_modules/disktop/bin/disktop";
        for (enabled, executable, status, codes) in [
            (true, installed, 0, &[][..]),
            (true, cached, 0, &["ephemeral-install"]),
            (false, installed, 3, &["timer-not-enabled"]),
        ] {
            let fake = answering(written(enabled), executable);
            let ran = fake.run(&["timer", "install", "--json"]);
            assert_eq!(
                (ran.status, ran.warning_codes()),
                (status, codes.iter().map(|code| (*code).into()).collect())
            );
            let data = &ran.envelope()["data"];
            assert_eq!(
                (&data["action"], &data["enabled"]),
                (&json!("install"), &json!(enabled))
            );
            assert_eq!(data["units"][0]["state"], "written");
        }
        let ran = answering(written(false), installed).run(&["timer", "uninstall", "--json"]);
        assert_eq!(ran.status, 0);
    }

    #[test]
    fn a_failed_command_is_an_error_envelope_that_says_what_was_kept() {
        let kept = "systemctl disable failed; the units were kept";
        for action in ["install", "uninstall"] {
            let outcome = TimerOutcome {
                failure: Some(failure(OperationFailureCode::PermissionDenied, kept)),
                ..written(true)
            };
            let ran = answering(outcome, "/usr/bin/disktop").run(&["timer", action, "--json"]);
            assert_eq!(ran.status, 2);
            assert_eq!(ran.error(), ("permission-denied".into(), kept.into()));
        }
    }

    #[test]
    fn an_unknown_action_and_a_build_without_a_timer_are_refused() {
        let fake = Fake::new();
        let ran = fake.run(&["timer", "x\u{1b}[2J", "--json"]);
        assert_eq!((ran.status, ran.error().0.as_str()), (2, "invalid-input"));
        let ran = fake.run(&["timer", "install", "--json"]);
        assert_eq!((ran.status, ran.error().0.as_str()), (2, "unsupported"));
    }
}
