use std::collections::BTreeMap;

use crate::cancel::CancelToken;
use crate::domain::actions::{ActionPlan, ActionResult, SubtreeManifest};
use crate::domain::errors::Result;
use crate::domain::managers::ManagerPrivilege;
use crate::domain::models::Bytes;
use crate::domain::paths::RawPath;
use crate::domain::time::Timestamp;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ApplyOptions {
    pub interactive: bool,
}

pub trait ActionPort: Send + Sync {
    fn apply(
        &self,
        plan: &ActionPlan,
        options: ApplyOptions,
        cancel: &CancelToken,
    ) -> Result<ActionResult>;
    fn restore(&self, journal_id: &str, cancel: &CancelToken) -> Result<ActionResult>;
}

#[derive(Clone, Debug, PartialEq)]
pub enum InspectOutcome {
    Inspected(SubtreeManifest),
    Refused { code: String, message: String },
}

pub trait InspectPort: Send + Sync {
    fn inspect(
        &self,
        paths: &[RawPath],
        cancel: &CancelToken,
    ) -> Result<BTreeMap<String, InspectOutcome>>;
}

crate::string_enum!(ItemOutcome {
    InProgress => "in-progress",
    Completed => "completed",
    Skipped => "skipped",
    Failed => "failed",
    Uncertain => "uncertain",
});

#[derive(Clone, Debug, PartialEq)]
pub struct JournalItem {
    pub path: RawPath,
    pub destination: Option<RawPath>,
    pub outcome: ItemOutcome,
    pub message: Option<String>,
    pub bytes: Bytes,
}

crate::string_enum!(JournalCommandState {
    Pending => "pending",
    Started => "started",
    Finished => "finished",
    Uncertain => "uncertain",
});

#[derive(Clone, Debug, PartialEq)]
pub struct JournalManagerCommand {
    pub tool: String,
    pub arguments: Vec<String>,
    pub state: JournalCommandState,
    pub exit_code: Option<i32>,
    pub output: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JournalManager {
    pub adapter: String,
    pub action: String,
    pub privilege: ManagerPrivilege,
    pub estimated_bytes: Option<Bytes>,
    pub commands: Vec<JournalManagerCommand>,
}

crate::string_enum!(JournalState {
    InProgress => "in-progress",
    Complete => "complete",
    Partial => "partial",
    Uncertain => "uncertain",
});

#[derive(Clone, Debug, PartialEq)]
pub struct JournalRecord {
    pub id: String,
    pub plan_id: String,
    pub operation: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub state: JournalState,
    pub completed: u64,
    pub skipped: u64,
    pub failed: u64,
    pub selected_bytes: Option<Bytes>,
    pub bytes_moved_to_trash: Bytes,
    pub free_bytes_before: Option<Bytes>,
    pub free_bytes_after: Option<Bytes>,
    pub items: Vec<JournalItem>,
    pub items_omitted: Option<u64>,
    pub manager: Option<JournalManager>,
}

impl JournalRecord {
    pub fn can_undo(&self, newest_first: &[JournalRecord]) -> bool {
        matches!(self.operation.as_str(), "trash" | "copy-move" | "compress")
            && matches!(self.state, JournalState::Complete | JournalState::Partial)
            && (self.items_omitted.unwrap_or(0) > 0
                || self.items.iter().any(|item| {
                    item.outcome == ItemOutcome::Completed
                        && item.destination.is_some()
                        && !self.put_back(item, newest_first)
                }))
    }

    fn put_back(&self, item: &JournalItem, newest_first: &[JournalRecord]) -> bool {
        newest_first
            .iter()
            .take_while(|later| later.id != self.id)
            .filter(|later| later.operation == "restore")
            .flat_map(|later| &later.items)
            .any(|restored| {
                restored.outcome == ItemOutcome::Completed
                    && restored.destination == item.destination
            })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct JournalPage {
    pub records: Vec<JournalRecord>,
    pub next_cursor: Option<String>,
    pub reconciled: u64,
}

pub trait ActionJournalPort: Send + Sync {
    fn list(&self, cursor: Option<&str>, limit: Option<usize>) -> Result<JournalPage>;
    fn get(&self, id: &str) -> Result<Option<JournalRecord>>;
}

pub trait PlanStore: Send + Sync {
    fn save(&self, plan: &ActionPlan) -> Result<()>;
    fn get(&self, id: &str) -> Result<Option<ActionPlan>>;
    fn prune(&self, now: Timestamp) -> Result<usize>;
}
