use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::{CancelToken, Error, Result};

use crate::context::CliContext;
use crate::output::EXIT;

#[derive(Clone, Debug, PartialEq)]
pub struct Interruptible<T> {
    pub value: T,
    pub interrupted: bool,
}

fn stopped_by_interrupt(cause: &str) -> OperationFailure {
    OperationFailure::new(
        OperationFailureCode::Cancelled,
        format!("Stopped by an interrupt before it finished: {cause}"),
    )
}

pub fn interruptible<T>(
    context: &CliContext,
    work: impl FnOnce(&CancelToken) -> Result<T>,
) -> Result<Interruptible<T>> {
    let cancel = CancelToken::new();
    context.signals.listen(&cancel);
    let outcome = work(&cancel);
    context.signals.stop();
    match outcome {
        Ok(value) => Ok(Interruptible {
            value,
            interrupted: cancel.is_cancelled(),
        }),
        Err(error) if cancel.is_cancelled() => Err(Error::StartupRefused(stopped_by_interrupt(
            &error.to_string(),
        ))),
        Err(error) => Err(error),
    }
}

pub fn exit_after(interrupted: bool, exit_code: i32) -> i32 {
    if interrupted && exit_code == EXIT.incomplete {
        EXIT.interrupted
    } else {
        exit_code
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AfterRefusal {
    pub failure: OperationFailure,
    pub exit_code: i32,
}

pub fn refusal_after(interrupted: bool, failure: OperationFailure) -> AfterRefusal {
    if !interrupted {
        return AfterRefusal {
            failure,
            exit_code: EXIT.operational_error,
        };
    }
    AfterRefusal {
        failure: if failure.code == OperationFailureCode::Cancelled {
            failure
        } else {
            stopped_by_interrupt(&failure.message)
        },
        exit_code: EXIT.interrupted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_incomplete_result_becomes_interrupted() {
        assert_eq!(exit_after(true, EXIT.incomplete), EXIT.interrupted);
        assert_eq!(exit_after(true, EXIT.complete), EXIT.complete);
        assert_eq!(exit_after(false, EXIT.incomplete), EXIT.incomplete);
    }

    #[test]
    fn a_refusal_after_an_interrupt_is_a_cancellation() {
        let failure = |code, message: &str| OperationFailure::new(code, message);
        let crashed = failure(OperationFailureCode::InternalError, "engine left");
        let cancelled = failure(OperationFailureCode::Cancelled, "stopped");
        for (interrupted, given, expected, exit_code) in [
            (false, &crashed, crashed.clone(), EXIT.operational_error),
            (
                true,
                &crashed,
                failure(
                    OperationFailureCode::Cancelled,
                    "Stopped by an interrupt before it finished: engine left",
                ),
                EXIT.interrupted,
            ),
            (true, &cancelled, cancelled.clone(), EXIT.interrupted),
        ] {
            let after = refusal_after(interrupted, given.clone());
            assert_eq!((after.failure, after.exit_code), (expected, exit_code));
        }
    }
}
