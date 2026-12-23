use crate::domain::errors::OperationFailure;
use crate::domain::models::Warning;
use crate::domain::paths::RawPath;

#[derive(Clone, Debug, PartialEq)]
pub enum ReportTargetCheck {
    Clear,
    Refused(OperationFailure),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReportWriteOutcome {
    Written {
        bytes_written: u64,
        warnings: Vec<Warning>,
    },
    Refused(OperationFailure),
}

pub trait ReportFilePort: Send + Sync {
    fn check(&self, target: &RawPath) -> ReportTargetCheck;
    fn create_exclusive(&self, target: &RawPath, content: &[u8]) -> ReportWriteOutcome;
}
