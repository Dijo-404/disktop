use disktop_app::encode::without_nulls;
use disktop_app::explore::parse_size;
use disktop_app::scan::{ScanOutcome, ScanOverrides, ordered_warnings};
use disktop_app::snapshots::RecordedScope;
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::models::{Capability, CapabilityStatus, Warning};
use disktop_core::ports::admin::AdminAccess;
use disktop_core::ports::scan::Accounting;
use disktop_core::{CancelToken, Error, Result};
use serde_json::json;

use super::{
    emit, exit_for, print_lines, print_warnings, refuse, refuse_after, refuse_input, whole_number,
};
use crate::context::CliContext;
use crate::interrupt::{Interruptible, exit_after, interruptible};
use crate::output::{
    EXIT, encode_capability, encode_completeness, encode_raw_paths, encode_scan_totals,
};
use crate::text::scan_lines;

#[derive(Clone, Debug, Default)]
pub struct ScanOptions {
    pub as_json: bool,
    pub path: Option<String>,
    pub accounting: Option<String>,
    pub cross_filesystems: bool,
    pub sudo: bool,
    pub no_sudo: bool,
    pub throttle: Option<String>,
    pub max_depth: Option<String>,
}

enum Access {
    Ordinary,
    Administrator,
    Declined(String),
}

enum Attempt {
    Ran {
        outcome: ScanOutcome,
        declined: Option<String>,
    },
    Refused(String),
}

pub fn run_scan(context: &CliContext, options: &ScanOptions) -> Result<i32> {
    let as_json = options.as_json;
    let input = |message: &str| Ok(refuse_input(context, "scan", as_json, message));
    let throttle = options.throttle.as_deref().map(parse_size);
    if throttle == Some(None) {
        return input("'--throttle' accepts a byte rate such as 50MiB or 52428800.");
    }
    let max_depth = options
        .max_depth
        .as_deref()
        .map(|depth| whole_number(depth).filter(|depth| *depth > 0));
    if max_depth == Some(None) {
        return input("'--max-depth' accepts a whole number of levels.");
    }

    let overrides = ScanOverrides {
        accounting: options.accounting.as_deref().and_then(Accounting::parse),
        cross_filesystems: options.cross_filesystems.then_some(true),
        throttle_bytes_per_second: throttle.flatten(),
        max_depth: max_depth.flatten(),
        admin: false,
    };
    let draw_progress = !as_json && context.progress;
    let attempted = interruptible(context, |cancel| {
        let access = administrator_access(context, options, cancel);
        attempt(context, options, overrides, access, draw_progress, cancel)
    });
    if draw_progress {
        context.output.stderr("\r\u{1b}[K");
    }
    let Interruptible { value, interrupted } = attempted?;

    let (outcome, declined) = match value {
        Attempt::Ran { outcome, declined } => (outcome, declined),
        Attempt::Refused(reason) => {
            let failure = OperationFailure::new(
                OperationFailureCode::PermissionDenied,
                format!("Disktop could not scan as administrator: {reason}"),
            );
            return Ok(refuse_after(context, "scan", as_json, interrupted, failure));
        }
    };
    let summary = match outcome {
        ScanOutcome::Scanned(summary) => summary,
        ScanOutcome::Unavailable(capability) => {
            let failure = OperationFailure {
                details: Some(vec![(
                    "capability".to_owned(),
                    capability.status.as_str().to_owned(),
                )]),
                ..OperationFailure::new(
                    OperationFailureCode::Unsupported,
                    format!(
                        "Disktop cannot scan on this machine: {}",
                        capability.explanation
                    ),
                )
            };
            return Ok(refuse(
                context,
                "scan",
                as_json,
                failure,
                EXIT.operational_error,
            ));
        }
    };

    let scope = RecordedScope {
        excludes: context.storage.defaults.excludes.clone(),
    };
    let (snapshot, pruned) = interruptible(context, |_| {
        let snapshots = &context.storage.snapshots;
        let snapshot = snapshots.record(&summary, &scope, context.now())?;
        let pruned = snapshots.prune(&context.storage.defaults.retention)?;
        Ok((snapshot, pruned))
    })?
    .value;

    let completeness = &summary.completeness;
    let cancelled = completeness
        .warnings
        .iter()
        .any(|warning| warning.code == "cancelled");
    let exit_code = exit_after(interrupted || cancelled, exit_for(completeness.complete));
    let mut warnings = context.startup_warnings.clone();
    warnings.extend(ordered_warnings(completeness));
    if let Some(reason) = declined {
        let missing = if completeness.inaccessible_directories > 0 {
            ", so what only root can read is missing"
        } else {
            ""
        };
        warnings.push(Warning::new(
            "scan-not-administrator",
            format!("The scan ran without administrator rights{missing}: {reason}"),
        ));
    }

    if as_json {
        let available = Capability {
            status: CapabilityStatus::Available,
            explanation: "The helper scanned the requested root.".to_owned(),
        };
        let data = without_nulls(json!({
            "capability": encode_capability(&available),
            "scanId": summary.scan_id,
            "snapshotId": snapshot.id,
            "accounting": summary.accounting.as_str(),
            "roots": encode_raw_paths(&summary.roots),
            "totals": encode_scan_totals(&summary.totals),
            "completeness": encode_completeness(completeness),
            "prunedSnapshots": pruned.to_string(),
            "administrator": summary.administrator.then_some(true),
        }));
        emit(
            context,
            "scan",
            completeness.complete,
            exit_code,
            &warnings,
            data,
        );
        return Ok(exit_code);
    }

    print_lines(
        context,
        scan_lines(&summary, &snapshot.id, context.settings.units),
    );
    print_warnings(context, &warnings);
    Ok(exit_code)
}

fn administrator_access(
    context: &CliContext,
    options: &ScanOptions,
    cancel: &CancelToken,
) -> Access {
    let offered = context.interactive
        && context.promptable
        && !options.as_json
        && context.storage.defaults.ask_administrator;
    if options.no_sudo || !(options.sudo || offered) {
        return Access::Ordinary;
    }
    let mut access = context.admin_access(false, cancel);
    if access == AdminAccess::NeedsPassword && context.promptable {
        if !options.as_json {
            context.output.stderr(
                "Reading every directory needs administrator rights, read-only; sudo may ask for your password. --no-sudo scans without them.\n",
            );
        }
        access = context.admin_access(true, cancel);
    }
    match access {
        AdminAccess::Ready => Access::Administrator,
        AdminAccess::Unavailable(reason) => Access::Declined(reason),
        AdminAccess::NeedsPassword if context.promptable => {
            Access::Declined("sudo did not accept a password.".to_owned())
        }
        AdminAccess::NeedsPassword => Access::Declined(
            "sudo needs a password, and there is no terminal to type it on. Run 'sudo -v' first."
                .to_owned(),
        ),
    }
}

fn attempt(
    context: &CliContext,
    options: &ScanOptions,
    overrides: ScanOverrides,
    access: Access,
    draw_progress: bool,
    cancel: &CancelToken,
) -> Result<Attempt> {
    let root = context.resolve_path(options.path.as_deref().unwrap_or("."));
    let run = |admin: bool| {
        let overrides = ScanOverrides { admin, ..overrides };
        context.storage.scan.run(
            std::slice::from_ref(&root),
            &overrides,
            &mut |progress| {
                if draw_progress {
                    let entries = progress.scanned_entries;
                    context
                        .output
                        .stderr(&format!("\rScanned {entries} entries..."));
                }
            },
            cancel,
        )
    };

    let reason = match access {
        Access::Ordinary => {
            return Ok(Attempt::Ran {
                outcome: run(false)?,
                declined: None,
            });
        }
        Access::Declined(reason) => reason,
        Access::Administrator => match run(true)? {
            ScanOutcome::Unavailable(capability)
                if capability.status == CapabilityStatus::PermissionDenied =>
            {
                capability.explanation
            }
            outcome => {
                return Ok(Attempt::Ran {
                    outcome,
                    declined: None,
                });
            }
        },
    };
    if options.sudo {
        return Ok(Attempt::Refused(reason));
    }
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(Attempt::Ran {
        outcome: run(false)?,
        declined: Some(reason),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::PoisonError;

    use super::*;
    use crate::commands::testing::{Fake, capability, incomplete, path};
    use disktop_core::domain::time::Timestamp;

    fn at_terminal(answers: &[AdminAccess]) -> Fake {
        let mut fake = Fake::new();
        fake.context.interactive = true;
        fake.context.promptable = true;
        *fake.admin.lock().unwrap() = answers.to_vec();
        fake
    }

    fn admin_requests(fake: &Fake) -> Vec<bool> {
        let requests = fake.scanner.requests.lock().unwrap();
        requests.iter().map(|request| request.admin).collect()
    }

    #[test]
    fn json_reports_lossless_totals_and_the_snapshot_it_saved() {
        let fake = Fake::new();
        let ran = fake.run(&["scan", "--json"]);
        let envelope = ran.envelope();
        assert_eq!(ran.status, 0);
        assert_eq!(envelope["command"], "scan");
        let data = &envelope["data"];
        assert_eq!(data["totals"]["allocatedBytes"], "91268055040");
        assert_eq!(data["totals"]["sharedBytes"], "2097152");
        assert_eq!(data["roots"][0]["display"], "/home/example/projects");
        assert_eq!(data["snapshotId"], fake.store.0.lock().unwrap()[0].id);
        assert_eq!(ran.err, "");
    }

    #[test]
    fn an_interrupted_scan_exits_130_and_still_says_what_it_measured() {
        let fake = Fake::new();
        *fake.scanner.reply.lock().unwrap() = Box::new(|_| Ok(incomplete(0, "cancelled")));
        let ran = fake.run(&["scan", "/home", "--json"]);
        assert_eq!(ran.status, 130);
        assert_eq!(ran.envelope()["status"], "incomplete");
        assert_eq!(ran.warning_codes(), ["cancelled"]);
    }

    #[test]
    fn a_scan_says_when_the_configuration_was_not_applied() {
        let mut fake = Fake::new();
        fake.context.startup_warnings = vec![Warning::new(
            "config-not-applied",
            "config.toml was not applied.",
        )];
        let ran = fake.run(&["scan", "--json"]);
        assert_eq!(ran.status, 0);
        assert_eq!(ran.warning_codes(), ["config-not-applied"]);
        assert!(fake.run(&["scan"]).err.contains("was not applied"));
    }

    #[test]
    fn a_scan_that_cannot_run_says_which_capability_is_missing() {
        let fake = Fake::new();
        *fake.scanner.reply.lock().unwrap() = Box::new(|_| {
            Err(Error::CapabilityUnavailable(capability(
                CapabilityStatus::UnsupportedKernel,
                "openat2 is unavailable.",
            )))
        });
        let ran = fake.run(&["scan", "--json"]);
        assert_eq!(ran.status, 2);
        let (code, message) = ran.error();
        assert_eq!(code, "unsupported");
        assert!(message.contains("openat2"));
        assert_eq!(
            ran.envelope()["error"]["details"]["capability"],
            "unsupported-kernel"
        );
    }

    #[test]
    fn bad_options_are_refused_before_anything_is_scanned() {
        for (args, named) in [
            (&["--throttle", "fast"][..], "--throttle"),
            (&["--max-depth", "0"], "--max-depth"),
            (&["--max-depth", "99999999999999999999"], "--max-depth"),
            (&["--sudo", "--no-sudo"], "--no-sudo"),
        ] {
            let fake = Fake::new();
            let ran = fake.run(&[&["scan", "--json"], args].concat());
            assert_eq!(ran.status, 2);
            let (code, message) = ran.error();
            assert_eq!(code, "invalid-input");
            assert!(message.contains(named));
            assert!(admin_requests(&fake).is_empty());
        }
    }

    #[test]
    fn the_options_a_person_types_are_the_ones_the_scan_runs_with() {
        let fake = Fake::new();
        fake.run(&[
            "scan",
            "--accounting",
            "apparent",
            "--cross-filesystems",
            "--throttle",
            "50MiB",
            "--max-depth",
            "6",
            "--json",
        ]);
        let request = fake.scanner.requests.lock().unwrap()[0].clone();
        assert_eq!(request.accounting, Accounting::Apparent);
        assert!(request.cross_filesystems);
        assert_eq!(request.throttle_bytes_per_second, Some(52_428_800));
        assert_eq!(request.max_depth, Some(6));
        assert_eq!(request.excludes, [path("/proc")]);
        assert!(!request.admin);
    }

    #[test]
    fn progress_is_drawn_only_on_a_terminal_and_never_beside_json() {
        for (progress, args, drawn) in [
            (false, &["scan"][..], false),
            (true, &["scan"], true),
            (true, &["scan", "--json"], false),
        ] {
            let mut fake = Fake::new();
            fake.context.progress = progress;
            let ran = fake.run(args);
            assert_eq!(ran.err.contains("\rScanned 1000 entries"), drawn);
            assert_eq!(ran.err.is_empty(), !drawn);
            assert!(!ran.out.contains('\r'));
        }
    }

    #[test]
    fn text_names_the_root_and_reports_shared_bytes_apart() {
        let ran = Fake::new().run(&["scan"]);
        assert!(ran.out.contains("Scanned /home/example/projects"));
        assert!(ran.out.contains("shared hardlinks"));
    }

    #[test]
    fn a_terminal_session_asks_for_a_password_only_when_sudo_needs_one() {
        let ready = at_terminal(&[AdminAccess::Ready]);
        let ran = ready.run(&["scan"]);
        assert_eq!((ran.status, ran.err.as_str()), (0, ""));
        assert_eq!(admin_requests(&ready), [true]);

        let asked = at_terminal(&[AdminAccess::NeedsPassword, AdminAccess::Ready]);
        let ran = asked.run(&["scan"]);
        assert!(ran.err.contains("sudo may ask for your password"));
        assert_eq!(admin_requests(&asked), [true]);
    }

    #[test]
    fn nobody_is_asked_without_a_terminal_with_no_sudo_or_when_turned_off() {
        let scripted = Fake::new();
        scripted.run(&["scan"]);
        let json = at_terminal(&[]);
        json.run(&["scan", "--json"]);
        let declined = at_terminal(&[]);
        declined.run(&["scan", "--no-sudo"]);
        let mut never = at_terminal(&[]);
        never.context.storage.defaults.ask_administrator = false;
        never.run(&["scan"]);
        for fake in [scripted, json, declined, never] {
            assert_eq!(admin_requests(&fake), [false]);
        }
    }

    #[test]
    fn a_default_scan_falls_back_and_says_so_but_sudo_fails() {
        let answers = [AdminAccess::NeedsPassword, AdminAccess::NeedsPassword];
        let fallback = at_terminal(&answers);
        let ran = fallback.run(&["scan"]);
        assert_eq!(ran.status, 0);
        assert!(ran.err.contains("scan-not-administrator"));
        assert!(!ran.err.contains("missing"), "{}", ran.err);
        assert_eq!(admin_requests(&fallback), [false]);

        let strict = at_terminal(&answers);
        let ran = strict.run(&["scan", "--sudo"]);
        assert_eq!((ran.status, ran.out.as_str()), (2, ""));
        assert!(admin_requests(&strict).is_empty());

        let scripted = Fake::new();
        scripted
            .admin
            .lock()
            .unwrap()
            .push(AdminAccess::NeedsPassword);
        let ran = scripted.run(&["scan", "--sudo", "--json"]);
        let (code, message) = ran.error();
        assert_eq!((ran.status, code.as_str()), (2, "permission-denied"));
        assert!(message.contains("no terminal"));
        assert_eq!(ran.err, "");
    }

    #[test]
    fn elevation_refused_when_the_engine_starts_is_treated_like_a_refused_password() {
        let refusing = |fake: &Fake| {
            let mut reply = fake
                .scanner
                .reply
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *reply = Box::new(|request| {
                if request.admin {
                    Err(Error::CapabilityUnavailable(capability(
                        CapabilityStatus::PermissionDenied,
                        "sudo allows no such command.",
                    )))
                } else {
                    Ok(incomplete(3, "inaccessible-directory"))
                }
            });
        };
        let fallback = at_terminal(&[AdminAccess::Ready]);
        refusing(&fallback);
        let ran = fallback.run(&["scan"]);
        assert_eq!(ran.status, 3);
        assert!(
            ran.err
                .contains("only root can read is missing: sudo allows no such command.")
        );
        assert_eq!(admin_requests(&fallback), [true, false]);

        let strict = at_terminal(&[AdminAccess::Ready]);
        refusing(&strict);
        let ran = strict.run(&["scan", "--sudo", "--json"]);
        assert_eq!(ran.error().0, "permission-denied");
        assert_eq!(admin_requests(&strict), [true]);
    }

    #[test]
    fn ctrl_c_while_the_snapshot_is_saved_does_not_kill_the_scan() {
        let mut fake = Fake::new();
        let saved = fake.store.0.lock().unwrap().len();
        let signals = fake.signals.clone();
        fake.context.now = std::sync::Arc::new(move || {
            signals.interrupt();
            Timestamp::from_millis(0)
        });
        let status = run_scan(&fake.context, &ScanOptions::default());
        assert_eq!(status, Ok(0));
        assert_eq!(fake.store.0.lock().unwrap().len(), saved + 1);
    }

    #[test]
    fn ctrl_c_at_the_password_prompt_stops_the_command() {
        for args in [&["scan"][..], &["scan", "--sudo"]] {
            let mut fake = at_terminal(&[]);
            let signals = fake.signals.clone();
            fake.context.ask_admin = std::sync::Arc::new(move |may_prompt, _| {
                if may_prompt {
                    signals.interrupt();
                }
                AdminAccess::NeedsPassword
            });
            let stopped = match fake.try_run(args) {
                Ok(ran) => ran.status == 130,
                Err(Error::StartupRefused(failure)) => {
                    failure.code == OperationFailureCode::Cancelled
                }
                Err(_) => false,
            };
            assert!(stopped, "{args:?}");
            assert!(admin_requests(&fake).is_empty());
        }
    }
}
