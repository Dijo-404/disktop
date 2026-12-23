use std::collections::{BTreeMap, BTreeSet};

use crate::cancel::CancelToken;
use crate::domain::actions::VerificationCheck;
use crate::domain::errors::Result;
use crate::domain::managers::{
    ManagerActionId, ManagerAdapterId, ManagerCommand, ManagerCount, ManagerItem,
    ManagerParameters, ManagerPreview, ManagerPrivilege, ManagerScope,
};
use crate::domain::models::{Bytes, Capability, Warning};

crate::string_enum!(CommandStatus {
    Ran => "ran",
    Denied => "denied",
    MissingTool => "missing-tool",
    Cancelled => "cancelled",
    NotStarted => "not-started",
});

#[derive(Clone, Debug, PartialEq)]
pub struct CommandRun {
    pub status: CommandStatus,
    pub exit_code: Option<i32>,
    pub output: String,
    pub explanation: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunOptions {
    pub interactive: bool,
}

pub trait CommandRunner: Send + Sync {
    fn run(
        &self,
        command: &ManagerCommand,
        privilege: ManagerPrivilege,
        options: RunOptions,
        cancel: &CancelToken,
    ) -> CommandRun;
}

crate::string_enum!(BytesBasis {
    ManagerReported => "manager-reported",
    Stat => "stat",
    Unknown => "unknown",
});

#[derive(Clone, Debug, PartialEq)]
pub struct ManagerProposal {
    pub action: ManagerActionId,
    pub slug: Option<String>,
    pub title: String,
    pub evidence: Vec<String>,
    pub items: Vec<ManagerItem>,
    pub count: ManagerCount,
    pub estimated_bytes: Option<Bytes>,
    pub bytes_basis: BytesBasis,
    pub preview: ManagerPreview,
    pub offered: bool,
    pub parameters: ManagerParameters,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ManagerDiscovery {
    pub adapter: ManagerAdapterId,
    pub capability: Capability,
    pub proposals: Vec<ManagerProposal>,
    pub warnings: Vec<Warning>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ManagerPreviewOutcome {
    Proposal(ManagerProposal),
    Refused {
        message: String,
        capability: Option<Capability>,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PreflightResult {
    pub refusal: Option<String>,
    pub skipped: BTreeMap<usize, String>,
}

crate::string_enum!(VerdictOutcome {
    Completed => "completed",
    Failed => "failed",
});

#[derive(Clone, Debug, PartialEq)]
pub struct ItemVerdict {
    pub outcome: VerdictOutcome,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ManagerVerification {
    pub verdicts: BTreeMap<usize, ItemVerdict>,
    pub observed: Vec<ManagerItem>,
    pub checks: Vec<VerificationCheck>,
}

pub trait ManagerAdapter: Send + Sync {
    fn id(&self) -> ManagerAdapterId;
    fn discover(&self, cancel: &CancelToken) -> Result<ManagerDiscovery>;
    fn preview(
        &self,
        action: ManagerActionId,
        parameters: &ManagerParameters,
        cancel: &CancelToken,
    ) -> Result<ManagerPreviewOutcome>;
    fn preflight(&self, scope: &ManagerScope, cancel: &CancelToken) -> Result<PreflightResult>;
    fn verify(
        &self,
        scope: &ManagerScope,
        attempted: &BTreeSet<usize>,
        runs: &[CommandRun],
    ) -> Result<ManagerVerification>;
    fn space_path(&self, scope: &ManagerScope) -> Option<String>;
}

pub trait ManagerInventoryPort: Send + Sync {
    fn discover(&self, cancel: &CancelToken) -> Result<Vec<ManagerDiscovery>>;
    fn preview(
        &self,
        action: ManagerActionId,
        parameters: &ManagerParameters,
        cancel: &CancelToken,
    ) -> Result<ManagerPreviewOutcome>;
}
