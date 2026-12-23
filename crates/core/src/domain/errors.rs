use super::models::Capability;
use std::fmt;

crate::string_enum!(OperationFailureCode {
    PermissionDenied => "permission-denied",
    Unsupported => "unsupported",
    ChangedTarget => "changed-target",
    ProtectedPath => "protected-path",
    IncompleteScan => "incomplete-scan",
    Cancelled => "cancelled",
    InvalidPlan => "invalid-plan",
    InvalidInput => "invalid-input",
    NotImplemented => "not-implemented",
    InternalError => "internal-error",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationFailure {
    pub code: OperationFailureCode,
    pub message: String,
    pub details: Option<Vec<(String, String)>>,
}

impl OperationFailure {
    pub fn new(code: OperationFailureCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    StaleScanIndex { scan_id: String, message: String },
    CapabilityUnavailable(Capability),
    StartupRefused(OperationFailure),
    Cancelled,
    Invalid(String),
    Internal(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::StaleScanIndex { message, .. }
            | Self::Invalid(message)
            | Self::Internal(message) => message,
            Self::CapabilityUnavailable(capability) => &capability.explanation,
            Self::StartupRefused(failure) => &failure.message,
            Self::Cancelled => "The operation was cancelled",
        })
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::models::CapabilityStatus;

    #[test]
    fn every_error_displays_its_own_message() {
        let capability = Capability {
            status: CapabilityStatus::MissingTool,
            explanation: "no lsblk".into(),
        };
        let failure = OperationFailure::new(OperationFailureCode::Unsupported, "not here");
        for (error, text) in [
            (
                Error::StaleScanIndex {
                    scan_id: "1".into(),
                    message: "gone".into(),
                },
                "gone",
            ),
            (Error::CapabilityUnavailable(capability), "no lsblk"),
            (Error::StartupRefused(failure), "not here"),
            (Error::Invalid("bad".into()), "bad"),
            (Error::Internal("broke".into()), "broke"),
        ] {
            assert_eq!(error.to_string(), text);
        }
    }

    #[test]
    fn failure_codes_round_trip() {
        for code in OperationFailureCode::ALL {
            assert_eq!(OperationFailureCode::parse(code.as_str()), Some(*code));
        }
        assert_eq!(OperationFailureCode::parse("PermissionDenied"), None);
    }
}
