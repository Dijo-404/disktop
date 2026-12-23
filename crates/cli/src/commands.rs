pub mod actions;
pub mod alerts;
pub mod clean;
pub mod completion;
pub mod dashboard;
pub mod devices;
pub mod explore;
pub mod report;
pub mod scan;
pub mod snapshots;
pub mod timer;

#[cfg(test)]
pub mod testing;

use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::models::Warning;
use disktop_core::domain::paths::sanitize_text;
use serde_json::Value;

use crate::context::CliContext;
use crate::interrupt::refusal_after;
use crate::output::{EXIT, EnvelopeInput, EnvelopeStatus, build_envelope, write_envelope};
use crate::text::warning_lines;

fn exit_for(complete: bool) -> i32 {
    if complete {
        EXIT.complete
    } else {
        EXIT.incomplete
    }
}

fn emit(
    context: &CliContext,
    command: &str,
    complete: bool,
    exit_code: i32,
    warnings: &[Warning],
    data: Value,
) {
    write_envelope(
        &mut |text| context.output.stdout(text),
        &build_envelope(EnvelopeInput {
            command: command.to_owned(),
            generated_at: context.now(),
            status: if complete {
                EnvelopeStatus::Complete
            } else {
                EnvelopeStatus::Incomplete
            },
            exit_code,
            warnings: warnings.to_vec(),
            data: Some(data),
            failure: None,
        }),
    );
}

fn refuse(
    context: &CliContext,
    command: &str,
    as_json: bool,
    failure: OperationFailure,
    exit_code: i32,
) -> i32 {
    if as_json {
        write_envelope(
            &mut |text| context.output.stdout(text),
            &build_envelope(EnvelopeInput {
                command: command.to_owned(),
                generated_at: context.now(),
                status: EnvelopeStatus::Error,
                exit_code,
                warnings: Vec::new(),
                data: None,
                failure: Some(failure),
            }),
        );
    } else {
        context
            .output
            .stderr(&format!("{}\n", sanitize_text(&failure.message)));
    }
    exit_code
}

fn refuse_input(
    context: &CliContext,
    command: &str,
    as_json: bool,
    message: impl Into<String>,
) -> i32 {
    let failure = OperationFailure::new(OperationFailureCode::InvalidInput, message);
    refuse(context, command, as_json, failure, EXIT.operational_error)
}

fn refuse_unsupported(
    context: &CliContext,
    command: &str,
    as_json: bool,
    message: impl Into<String>,
) -> i32 {
    let failure = OperationFailure::new(OperationFailureCode::Unsupported, message);
    refuse(context, command, as_json, failure, EXIT.operational_error)
}

fn refuse_after(
    context: &CliContext,
    command: &str,
    as_json: bool,
    interrupted: bool,
    failure: OperationFailure,
) -> i32 {
    let after = refusal_after(interrupted, failure);
    refuse(context, command, as_json, after.failure, after.exit_code)
}

fn print_lines(context: &CliContext, lines: impl IntoIterator<Item = String>) {
    for line in lines {
        context.output.stdout(&format!("{line}\n"));
    }
}

fn print_warnings(context: &CliContext, warnings: &[Warning]) {
    for line in warning_lines(warnings) {
        context.output.stderr(&format!("{line}\n"));
    }
}

fn whole_number(text: &str) -> Option<u64> {
    let digits = text.bytes().all(|byte| byte.is_ascii_digit());
    let canonical = text == "0" || !text.starts_with('0');
    if digits && canonical {
        text.parse().ok()
    } else {
        None
    }
}

fn count_up_to(text: &str, maximum: usize) -> Option<usize> {
    let count = usize::try_from(whole_number(text)?).ok()?;
    (1..=maximum).contains(&count).then_some(count)
}

fn is_cursor(text: &str) -> bool {
    (1..=512).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._~-".contains(&byte))
}
