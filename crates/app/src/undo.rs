use std::sync::Arc;

use disktop_core::domain::actions::ActionResult;
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode as Code};
use disktop_core::domain::models::Capability;
use disktop_core::ports::actions::{
    ActionJournalPort, ActionPort, ItemOutcome, JournalPage, JournalRecord, JournalState,
};
use disktop_core::{CancelToken, Error, Result};

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum UndoOutcome {
    Restored {
        record: JournalRecord,
        result: ActionResult,
        notes: Vec<String>,
    },
    Refused(OperationFailure),
    Unavailable(Capability),
}

#[derive(Clone)]
pub struct UndoDependencies {
    pub journal: Arc<dyn ActionJournalPort>,
    pub actions: Arc<dyn ActionPort>,
}

pub struct UndoService {
    dependencies: UndoDependencies,
}

impl UndoService {
    pub fn new(dependencies: UndoDependencies) -> Self {
        Self { dependencies }
    }

    pub fn history(&self, cursor: Option<&str>, limit: Option<usize>) -> Result<JournalPage> {
        self.dependencies.journal.list(cursor, limit)
    }

    pub fn restore(&self, journal_id: &str, cancel: &CancelToken) -> Result<UndoOutcome> {
        let record = match self.dependencies.journal.get(journal_id) {
            Ok(Some(record)) => record,
            Ok(None) => {
                return Ok(UndoOutcome::Refused(OperationFailure::new(
                    Code::InvalidInput,
                    format!(
                        "No action called '{journal_id}' is in the journal. Run 'disktop history' to see what is there."
                    ),
                )));
            }
            Err(Error::CapabilityUnavailable(capability)) => {
                return Ok(UndoOutcome::Unavailable(capability));
            }
            Err(error) => return Err(error),
        };
        if let Some(failure) = refusal(&record) {
            return Ok(UndoOutcome::Refused(failure));
        }
        match self.dependencies.actions.restore(journal_id, cancel) {
            Ok(mut result) => {
                result.plan_id.clone_from(&record.plan_id);
                Ok(UndoOutcome::Restored {
                    notes: notes_for(&record, &result),
                    record,
                    result,
                })
            }
            Err(Error::CapabilityUnavailable(capability)) => {
                Ok(UndoOutcome::Unavailable(capability))
            }
            Err(Error::StartupRefused(failure)) => Ok(UndoOutcome::Refused(failure)),
            Err(error) => Err(error),
        }
    }
}

fn publishes(record: &JournalRecord) -> bool {
    matches!(record.operation.as_str(), "copy-move" | "compress")
}

fn trashed_anything(record: &JournalRecord) -> bool {
    record.items_omitted.unwrap_or(0) > 0
        || record
            .items
            .iter()
            .any(|item| item.outcome == ItemOutcome::Completed && item.destination.is_some())
}

fn refusal(record: &JournalRecord) -> Option<OperationFailure> {
    let (code, message) = if record.operation != "trash" && !publishes(record) {
        let what = if record.operation == "erase" {
            "removed its targets permanently".into()
        } else {
            format!("was a '{}'", record.operation)
        };
        (
            Code::Unsupported,
            format!("That action {what}, so it cannot be undone."),
        )
    } else if publishes(record) && !trashed_anything(record) {
        let what = if record.operation == "compress" {
            "compression"
        } else {
            "move"
        };
        (
            Code::Unsupported,
            format!(
                "That {what} removed its source permanently, so there is nothing to put back. What it published is still where it was put; remove it with 'disktop clean plan --path' if you no longer want it."
            ),
        )
    } else if matches!(
        record.state,
        JournalState::InProgress | JournalState::Uncertain
    ) {
        (
            Code::InvalidPlan,
            format!(
                "That action is {}: Disktop cannot yet tell what it did, so it will not act on it. Run 'disktop history' to reconcile it first.",
                record.state.as_str()
            ),
        )
    } else {
        return None;
    };
    Some(OperationFailure::new(code, message))
}

fn notes_for(record: &JournalRecord, result: &ActionResult) -> Vec<String> {
    if !publishes(record) || result.completed == 0 {
        return Vec::new();
    }
    let what = if record.operation == "compress" {
        "archive"
    } else {
        "copy"
    };
    vec![
        format!(
            "The original is back. The {what} this action published is still where it was put: an undo brings the source back and does not remove anything else."
        ),
        format!(
            "Disktop's history records where the original went, not where the {what} was published, so it cannot name it here. Look in the destination the plan fixed, and review it with 'disktop clean plan --path PATH' if you no longer want it."
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::actions::{ActionPlan, ActionState};
    use disktop_core::domain::models::CapabilityStatus;
    use disktop_core::domain::paths::RawPath;
    use disktop_core::ports::actions::{ApplyOptions, JournalItem};
    use std::sync::Mutex;

    struct Fake {
        record: Result<Option<JournalRecord>>,
        answer: Result<ActionResult>,
        restored: Mutex<Vec<String>>,
    }

    impl ActionJournalPort for Fake {
        fn list(&self, cursor: Option<&str>, limit: Option<usize>) -> Result<JournalPage> {
            assert_eq!((cursor, limit), (Some("c1"), Some(5)));
            Ok(JournalPage {
                records: self.record.clone()?.into_iter().collect(),
                next_cursor: None,
                reconciled: 2,
            })
        }

        fn get(&self, _: &str) -> Result<Option<JournalRecord>> {
            self.record.clone()
        }
    }

    impl ActionPort for Fake {
        fn apply(&self, _: &ActionPlan, _: ApplyOptions, _: &CancelToken) -> Result<ActionResult> {
            unreachable!()
        }

        fn restore(&self, journal_id: &str, _: &CancelToken) -> Result<ActionResult> {
            self.restored.lock().unwrap().push(journal_id.into());
            self.answer.clone()
        }
    }

    fn record(operation: &str) -> JournalRecord {
        JournalRecord {
            id: "act-1".into(),
            plan_id: "plan-01HQ8Z3M4K5N6P7Q".into(),
            operation: operation.into(),
            started_at: "2025-10-01T08:01:19.004Z".into(),
            finished_at: Some("2025-10-01T08:01:19.231Z".into()),
            state: JournalState::Complete,
            completed: 1,
            skipped: 0,
            failed: 0,
            selected_bytes: Some(41_943_040),
            bytes_moved_to_trash: 41_943_040,
            free_bytes_before: None,
            free_bytes_after: None,
            items: vec![JournalItem {
                path: RawPath::from_utf8("/home/example/.cache/pip"),
                destination: Some(RawPath::from_utf8(
                    "/home/example/.local/share/Trash/files/pip",
                )),
                outcome: ItemOutcome::Completed,
                message: None,
                bytes: 41_943_040,
            }],
            items_omitted: None,
            manager: None,
        }
    }

    fn result() -> ActionResult {
        ActionResult {
            plan_id: String::new(),
            completed: 1,
            skipped: 0,
            failed: 0,
            selected_bytes: Some(41_943_040),
            bytes_moved_to_trash: 0,
            free_bytes_before: None,
            free_bytes_after: None,
            state: ActionState::Complete,
            journal_id: "act-restore".into(),
            undo_available: false,
            verification: Vec::new(),
        }
    }

    fn service(
        record: Result<Option<JournalRecord>>,
        answer: Result<ActionResult>,
    ) -> (UndoService, Arc<Fake>) {
        let fake = Arc::new(Fake {
            record,
            answer,
            restored: Mutex::default(),
        });
        let undo = UndoService::new(UndoDependencies {
            journal: fake.clone(),
            actions: fake.clone(),
        });
        (undo, fake)
    }

    fn restored(record: JournalRecord) -> Vec<String> {
        let (undo, fake) = service(Ok(Some(record.clone())), Ok(result()));
        match undo.restore("act-1", &CancelToken::new()).unwrap() {
            UndoOutcome::Restored {
                record: undone,
                result,
                notes,
            } => {
                assert_eq!(undone, record);
                assert_eq!(result.plan_id, record.plan_id);
                assert_eq!(*fake.restored.lock().unwrap(), ["act-1"]);
                notes
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn what_cannot_be_restored_is_refused_without_asking_the_engine() {
        let without_destination = |operation: &str| {
            let mut record = record(operation);
            record.items[0].destination = None;
            record
        };
        let in_state = |state| JournalRecord {
            state,
            ..record("trash")
        };
        for (found, code, text) in [
            (None, Code::InvalidInput, "'act-1' is in the journal"),
            (
                Some(record("erase")),
                Code::Unsupported,
                "removed its targets permanently, so it cannot be undone",
            ),
            (
                Some(record("manager")),
                Code::Unsupported,
                "was a 'manager', so it cannot be undone",
            ),
            (
                Some(without_destination("copy-move")),
                Code::Unsupported,
                "That move removed its source permanently",
            ),
            (
                Some(without_destination("compress")),
                Code::Unsupported,
                "That compression removed its source permanently",
            ),
            (
                Some(in_state(JournalState::Uncertain)),
                Code::InvalidPlan,
                "That action is uncertain",
            ),
            (
                Some(in_state(JournalState::InProgress)),
                Code::InvalidPlan,
                "That action is in-progress",
            ),
        ] {
            let (undo, fake) = service(Ok(found), Ok(result()));
            match undo.restore("act-1", &CancelToken::new()).unwrap() {
                UndoOutcome::Refused(failure) => {
                    assert_eq!(failure.code, code);
                    assert!(failure.message.contains(text), "{}", failure.message);
                }
                other => panic!("{other:?}"),
            }
            assert!(fake.restored.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn a_trash_undo_reports_its_plan_and_adds_no_note() {
        assert!(restored(record("trash")).is_empty());
    }

    #[test]
    fn a_publishing_undo_says_its_output_is_still_there() {
        for (operation, what) in [("copy-move", "copy"), ("compress", "archive")] {
            let notes = restored(record(operation));
            assert_eq!(notes.len(), 2);
            assert!(notes[0].contains(&format!("The {what} this action published is still")));
            assert!(notes[1].contains(&format!("not where the {what} was published")));
            assert!(!notes.concat().contains("/home/example/.cache/pip"));

            let skipped = ActionResult {
                completed: 0,
                skipped: 1,
                state: ActionState::Partial,
                ..result()
            };
            let (undo, _) = service(Ok(Some(record(operation))), Ok(skipped));
            match undo.restore("act-1", &CancelToken::new()).unwrap() {
                UndoOutcome::Restored { notes, .. } => assert!(notes.is_empty()),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn items_left_out_of_a_page_do_not_block_an_undo() {
        let mut shortened = record("copy-move");
        shortened.items[0].destination = None;
        shortened.items[0].outcome = ItemOutcome::Failed;
        shortened.items_omitted = Some(499_999);
        restored(shortened);
    }

    #[test]
    fn history_passes_its_page_through() {
        let (undo, _) = service(Ok(Some(record("trash"))), Ok(result()));
        let page = undo.history(Some("c1"), Some(5)).unwrap();
        assert_eq!((page.reconciled, page.records.len()), (2, 1));
    }

    #[test]
    fn engine_refusals_become_outcomes_and_faults_stay_errors() {
        let failure = OperationFailure::new(Code::ChangedTarget, "it changed");
        let capability = Capability {
            status: CapabilityStatus::UnsupportedKernel,
            explanation: "openat2 is missing".into(),
        };
        let found = || Ok(Some(record("trash")));
        let unavailable = Error::CapabilityUnavailable(capability.clone());
        let fault = Error::Internal("the engine closed".into());
        for (journal, answer, expected) in [
            (
                found(),
                Err(Error::StartupRefused(failure.clone())),
                Ok(UndoOutcome::Refused(failure)),
            ),
            (
                found(),
                Err(unavailable.clone()),
                Ok(UndoOutcome::Unavailable(capability.clone())),
            ),
            (
                Err(unavailable),
                Ok(result()),
                Ok(UndoOutcome::Unavailable(capability)),
            ),
            (found(), Err(fault.clone()), Err(fault.clone())),
            (Err(fault.clone()), Ok(result()), Err(fault)),
        ] {
            let (undo, _) = service(journal, answer);
            assert_eq!(undo.restore("act-1", &CancelToken::new()), expected);
        }
    }
}
