use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;

use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::paths::sanitize_text;
use disktop_core::domain::sizes::Units;
use disktop_core::domain::time::Timestamp;
use disktop_core::{Error, Result};

use crate::commands::actions::{
    ApplyOptions, FindOptions, HistoryOptions, PlanOptions, UndoOptions, run_apply, run_find,
    run_history, run_plan, run_undo,
};
use crate::commands::alerts::{AlertsOptions, run_alerts_check};
use crate::commands::clean::{CleanOptions, run_clean};
use crate::commands::completion::run_completion;
use crate::commands::dashboard::run_dashboard;
use crate::commands::devices::run_devices;
use crate::commands::explore::{ExploreOptions, run_explore};
use crate::commands::report::{ReportOptions, run_report};
use crate::commands::scan::{ScanOptions, run_scan};
use crate::commands::snapshots::{SnapshotsOptions, run_snapshots};
use crate::commands::timer::{TimerOptions, run_timer};
use crate::composition::build_context;
use crate::context::CliContext;
use crate::output::{EXIT, EnvelopeInput, EnvelopeStatus, build_envelope, write_envelope};
use crate::parser::{CliOutput, ParseResult, ParsedCommand, parse_arguments, render_help};
use crate::process_io::guard_streams;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn main() -> i32 {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let output = Arc::new(guard_streams(io::stdout(), io::stderr()));
    panic::set_hook(Box::new(|_| {}));
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        bootstrap(&args, &*output, || build_context(output.clone()))
    }))
    .unwrap_or_else(|panic| Err(Error::Internal(panic_message(&*panic))));
    let status = outcome.unwrap_or_else(|error| {
        let as_json = !output.wrote_stdout() && wants_json(&args);
        report_unexpected(as_json, &*output, &error)
    });
    match output.failure() {
        None => status,
        Some(lost) => {
            output.stderr(&format!("Disktop could not write its output: {lost}\n"));
            EXIT.operational_error
        }
    }
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .unwrap_or_else(|| "The command failed for an unknown reason.".into())
}

fn wants_json(args: &[String]) -> bool {
    args.iter().any(|argument| argument == "--json")
}

fn bootstrap(
    args: &[String],
    output: &dyn CliOutput,
    build: impl FnOnce() -> Result<CliContext>,
) -> Result<i32> {
    match answer_from_command_table(args, output, VERSION, Timestamp::now()) {
        Answer::Exit(status) => Ok(status),
        Answer::Run(parsed) => run_command(&parsed, &build()?),
    }
}

#[cfg(test)]
pub fn run_cli(args: &[String], context: &CliContext) -> Result<i32> {
    match answer_from_command_table(args, &*context.output, &context.version, context.now()) {
        Answer::Exit(status) => Ok(status),
        Answer::Run(parsed) => run_command(&parsed, context),
    }
}

enum Answer {
    Exit(i32),
    Run(ParsedCommand),
}

fn answer_from_command_table(
    args: &[String],
    output: &dyn CliOutput,
    version: &str,
    now: Timestamp,
) -> Answer {
    let message = match parse_arguments(args) {
        ParseResult::Command(parsed) => return Answer::Run(parsed),
        ParseResult::Version => {
            output.stdout(&format!("{version}\n"));
            return Answer::Exit(EXIT.complete);
        }
        ParseResult::Help(command) => {
            output.stdout(&render_help(command));
            return Answer::Exit(EXIT.complete);
        }
        ParseResult::Error(message) => sanitize_text(&message),
    };
    if wants_json(args) {
        let failure = OperationFailure::new(OperationFailureCode::InvalidInput, message);
        write_failure(output, now, EXIT.operational_error, failure);
    } else {
        output.stderr(&format!("{message}\n"));
    }
    Answer::Exit(EXIT.operational_error)
}

fn write_failure(
    output: &dyn CliOutput,
    now: Timestamp,
    exit_code: i32,
    failure: OperationFailure,
) {
    write_envelope(
        &mut |text| output.stdout(text),
        &build_envelope(EnvelopeInput {
            command: "disktop".into(),
            generated_at: now,
            status: EnvelopeStatus::Error,
            exit_code,
            warnings: Vec::new(),
            data: None,
            failure: Some(failure),
        }),
    );
}

pub fn report_unexpected(as_json: bool, output: &dyn CliOutput, error: &Error) -> i32 {
    let message = sanitize_text(&error.to_string());
    let code = match error {
        Error::Cancelled => OperationFailureCode::Cancelled,
        Error::StartupRefused(OperationFailure {
            code: code @ (OperationFailureCode::Cancelled | OperationFailureCode::PermissionDenied),
            ..
        }) => *code,
        _ => OperationFailureCode::InternalError,
    };
    let exit_code = if code == OperationFailureCode::Cancelled {
        EXIT.interrupted
    } else {
        EXIT.operational_error
    };
    if as_json {
        let failure = OperationFailure::new(code, message);
        write_failure(output, Timestamp::now(), exit_code, failure);
    } else if code == OperationFailureCode::InternalError {
        output.stderr(&format!(
            "Disktop could not complete that command: {message}\n"
        ));
    } else {
        output.stderr(&format!("{message}\n"));
    }
    exit_code
}

fn run_command(parsed: &ParsedCommand, context: &CliContext) -> Result<i32> {
    let mut context = context.clone();
    let value = |name: &str| parsed.values.get(name).cloned();
    let flag = |name: &str| parsed.flags.contains(name);
    let operand = || parsed.operand.clone().unwrap_or_default();
    let as_json = flag("json");
    if let Some(units) = value("units").as_deref().and_then(Units::parse) {
        context.settings.units = units;
    }
    let context = &context;

    match parsed.command.path {
        ["devices"] => run_devices(context, as_json),
        ["scan"] => run_scan(
            context,
            &ScanOptions {
                as_json,
                path: parsed.operand.clone(),
                accounting: value("accounting"),
                cross_filesystems: flag("cross-filesystems"),
                sudo: flag("sudo"),
                no_sudo: flag("no-sudo"),
                throttle: value("throttle"),
                max_depth: value("max-depth"),
            },
        ),
        ["explore"] => run_explore(
            context,
            &ExploreOptions {
                as_json,
                path: parsed.operand.clone(),
                sort: value("sort"),
                order: value("order"),
                kind: value("kind"),
                min_size: value("min-size"),
                max_size: value("max-size"),
                extension: value("ext"),
                name: value("name"),
                older_than_days: value("older-than"),
                limit: value("limit"),
                cursor: value("cursor"),
                type_totals: flag("type-totals"),
                owners: flag("owners"),
            },
        ),
        ["clean"] => run_clean(
            context,
            &CleanOptions {
                as_json,
                category: value("category"),
                limit: value("limit"),
                measure_sizes: !flag("no-sizes"),
            },
        ),
        ["clean", "plan"] => run_plan(
            context,
            &PlanOptions {
                as_json,
                finding_id: parsed.operand.clone(),
                path: value("path"),
                operation: value("operation"),
                destination: value("destination"),
                source: value("source"),
                keep_path: value("keep-path"),
                replace_path: value("replace"),
            },
        ),
        ["clean", "apply"] => run_apply(
            context,
            &ApplyOptions {
                as_json,
                plan_id: operand(),
                confirmed: flag("yes"),
                acknowledge_permanent: flag("permanent"),
            },
        ),
        ["history"] => run_history(
            context,
            &HistoryOptions {
                as_json,
                cursor: value("cursor"),
                limit: value("limit"),
            },
        ),
        ["undo"] => run_undo(
            context,
            &UndoOptions {
                as_json,
                action_id: operand(),
                confirmed: flag("yes"),
            },
        ),
        ["find"] => run_find(
            context,
            &FindOptions {
                as_json,
                kind: operand(),
                path: value("path"),
                limit: value("limit"),
                cursor: value("cursor"),
                keep: value("keep"),
                keep_under: value("keep-under"),
                min_size: value("min-size"),
                older_than: value("older-than"),
            },
        ),
        ["snapshots"] => run_snapshots(
            context,
            &SnapshotsOptions {
                as_json,
                action: parsed.operand.clone().unwrap_or_else(|| "list".into()),
                from: value("from"),
                to: value("to"),
            },
        ),
        ["timer"] => run_timer(
            context,
            &TimerOptions {
                as_json,
                action: operand(),
            },
        ),
        ["report"] => run_report(
            context,
            &ReportOptions {
                as_json,
                format: value("format"),
                output: value("output"),
                path: value("path"),
                limit: value("limit"),
                findings: flag("findings"),
            },
        ),
        ["completion"] => Ok(run_completion(context, &operand())),
        ["alerts", "check"] => run_alerts_check(
            context,
            &AlertsOptions {
                as_json,
                threshold: value("threshold"),
                notify: flag("notify"),
            },
        ),
        _ if as_json || !context.interactive => run_dashboard(context, as_json),
        _ => (context.launch_tui)(&context.settings),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::testing::Fake;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Capture {
        out: Mutex<String>,
        err: Mutex<String>,
    }

    impl Capture {
        fn take(&self) -> (String, String) {
            (
                std::mem::take(&mut *self.out.lock().unwrap()),
                std::mem::take(&mut *self.err.lock().unwrap()),
            )
        }
    }

    impl CliOutput for Capture {
        fn stdout(&self, message: &str) {
            self.out.lock().unwrap().push_str(message);
        }

        fn stderr(&self, message: &str) {
            self.err.lock().unwrap().push_str(message);
        }
    }

    fn run(args: &[&str]) -> (i32, String, String) {
        let output = Capture::default();
        let args: Vec<String> = args.iter().map(|argument| (*argument).into()).collect();
        let status = bootstrap(&args, &output, || {
            panic!("no service is needed to answer from the command table")
        })
        .unwrap();
        let (out, err) = output.take();
        (status, out, err)
    }

    #[test]
    fn help_version_and_a_bad_command_line_build_nothing() {
        assert_eq!(
            run(&["--version"]),
            (0, format!("{VERSION}\n"), String::new())
        );
        let (status, out, _) = run(&["scan", "--help"]);
        assert_eq!(status, 0);
        assert!(out.contains("disktop scan"));
        let (status, out, err) = run(&["devices", "--bogus"]);
        assert_eq!((status, out.as_str()), (2, ""));
        assert!(err.contains("does not accept the option '--bogus'"));
    }

    #[test]
    fn a_bad_command_line_with_json_is_one_error_envelope() {
        let (status, out, err) = run(&["history", "--limit", "--json"]);
        assert_eq!((status, err.as_str()), (2, ""));
        let envelope: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(envelope["command"], "disktop");
        assert_eq!(envelope["error"]["code"], "invalid-input");
    }

    #[test]
    fn an_argument_that_commands_a_terminal_is_not_echoed_back() {
        let (status, _, err) = run(&["\u{1b}[2Jwipe\u{9b}2K"]);
        assert_eq!(status, 2);
        assert!(err.contains("Unknown Disktop command"));
        assert!(!err.contains(['\u{1b}', '\u{9b}']));
    }

    #[test]
    fn an_unexpected_failure_is_one_sanitized_line() {
        let output = Capture::default();
        let refused = |code| Error::StartupRefused(OperationFailure::new(code, "Not here."));
        for (error, status, code, text) in [
            (
                Error::Internal("lsblk said \u{1b}]0;owned\u{7}".into()),
                2,
                "internal-error",
                "Disktop could not complete that command: lsblk said ",
            ),
            (
                refused(OperationFailureCode::ChangedTarget),
                2,
                "internal-error",
                "Disktop could not complete that command: Not here.\n",
            ),
            (
                refused(OperationFailureCode::PermissionDenied),
                2,
                "permission-denied",
                "Not here.\n",
            ),
            (
                refused(OperationFailureCode::Cancelled),
                130,
                "cancelled",
                "Not here.\n",
            ),
        ] {
            assert_eq!(report_unexpected(false, &output, &error), status);
            let (out, err) = output.take();
            assert_eq!(out, "");
            assert!(err.starts_with(text), "{err}");
            assert_eq!(err.matches('\n').count(), 1);
            assert!(!err.contains(['\u{1b}', '\u{7}']));

            assert_eq!(report_unexpected(true, &output, &error), status);
            let (out, err) = output.take();
            assert_eq!(err, "");
            let envelope: serde_json::Value = serde_json::from_str(&out).unwrap();
            assert_eq!(envelope["error"]["code"], code);
            assert_eq!(envelope["exitCode"], status);
        }
    }

    #[test]
    fn every_refusal_prints_what_was_typed_without_its_escape_sequences() {
        let hostile = "x\u{1b}]0;owned\u{7}\u{9b}2J";
        for args in [
            &["snapshots", hostile][..],
            &["snapshots", "diff", "--from", hostile],
            &["find", hostile],
            &["find", "duplicates", "--keep", hostile],
            &["timer", hostile],
            &["undo", hostile],
            &["clean", "--category", hostile],
            &["clean", "plan", "--operation", hostile],
            &["explore", hostile],
            &["explore", "--cursor", hostile],
            &["devices", "--units", hostile],
        ] {
            let ran = Fake::new().run(args);
            assert_eq!(ran.status, 2, "{args:?}");
            assert!(!ran.err.is_empty());
            assert!(!ran.err.contains(['\u{1b}', '\u{7}', '\u{9b}']), "{args:?}");
        }
    }
}
