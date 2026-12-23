use std::collections::BTreeMap;
use std::path::PathBuf;

use disktop_core::domain::actions::{
    ActionOperation, ActionPlan, ActionResult, PlannedEntry, SubtreeManifest,
};
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::models::{Capability, CapabilityStatus};
use disktop_core::domain::paths::{RawPath, sanitize_text};
use disktop_core::ports::actions::{
    ActionJournalPort, ActionPort, ApplyOptions, InspectOutcome, InspectPort, JournalPage,
    JournalRecord,
};
use disktop_core::{CancelToken, Error, Result};
use serde_json::{Value, json};

use crate::engine_client::{HelperEvent, HelperFailure, NativeHelperClient, StartEngine};
use crate::engine_protocol::{
    decimal, object, parse_action_result, parse_journal_page, path, text,
};

const PAGE_SIZE: usize = 50;

pub struct NativeActionOptions {
    pub journal_directory: PathBuf,
    pub home_trash_directory: PathBuf,
    pub start: StartEngine,
}

pub struct NativeActions {
    journal_directory: String,
    home_trash_directory: String,
    start: StartEngine,
}

impl NativeActions {
    pub fn new(options: NativeActionOptions) -> Self {
        let encode = |path: PathBuf| {
            RawPath::from_bytes(path.into_os_string().into_encoded_bytes()).base64()
        };
        Self {
            journal_directory: encode(options.journal_directory),
            home_trash_directory: encode(options.home_trash_directory),
            start: options.start,
        }
    }

    fn ask(&self, operation: &str, arguments: Value, cancel: &CancelToken) -> Result<Value> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mut client = (self.start)()?;
        let event = client.request(operation, arguments, cancel)?;
        refuse_error(&event, &client)?;
        Ok(event.field("result").clone())
    }

    fn arguments(&self, plan: &ActionPlan) -> Result<(&'static str, Value)> {
        let entries = plan.entries.as_deref().unwrap_or_default();
        let mut arguments = json!({
            "planId": plan.id,
            "journalDirectory": self.journal_directory,
        });
        let operation = match plan.operation {
            ActionOperation::Trash => "trash",
            ActionOperation::Permanent => "erase",
            ActionOperation::EmptyTrash => "empty-trash",
            ActionOperation::DedupHardlink => "dedup-hardlink",
            ActionOperation::Move => "copy-move",
            ActionOperation::Compress => "compress",
            ActionOperation::Manager => {
                return Err(Error::CapabilityUnavailable(Capability {
                    status: CapabilityStatus::UnsupportedKernel,
                    explanation: format!(
                        "Disktop cannot carry out a '{}' plan yet.",
                        plan.operation.as_str()
                    ),
                }));
            }
        };
        if !matches!(
            plan.operation,
            ActionOperation::Permanent | ActionOperation::DedupHardlink
        ) {
            arguments["homeTrashDirectory"] = self.home_trash_directory.clone().into();
        }
        match plan.operation {
            ActionOperation::EmptyTrash => {
                arguments["trashDirectories"] = entries
                    .iter()
                    .map(|entry| {
                        let subtree = entry.subtree.as_ref().ok_or_else(|| {
                            Error::Internal(format!(
                                "{} reached apply without what it held at review",
                                entry.path.display()
                            ))
                        })?;
                        Ok(json!({
                            "path": entry.path.base64(),
                            "subtree": encode_subtree(subtree),
                        }))
                    })
                    .collect::<Result<_>>()?;
                return Ok((operation, arguments));
            }
            ActionOperation::DedupHardlink => {
                let keep = entries
                    .iter()
                    .position(|entry| Some(&entry.path) == plan.keep_path.as_ref())
                    .ok_or_else(|| {
                        Error::Internal(
                            "A hardlink plan reached apply without the copy it keeps among its entries"
                                .into(),
                        )
                    })?;
                arguments["keep"] = encode_target(&entries[keep]);
                arguments["targets"] = entries
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| *index != keep)
                    .map(|(_, entry)| encode_target(entry))
                    .collect();
                return Ok((operation, arguments));
            }
            ActionOperation::Move | ActionOperation::Compress => {
                let missing = |what: &str| {
                    Error::Internal(format!("Plan {} reached apply without {what}", plan.id))
                };
                arguments["destinationDirectory"] = plan
                    .destination
                    .as_ref()
                    .ok_or_else(|| missing("the destination it publishes into"))?
                    .base64()
                    .into();
                arguments["sourceDisposition"] = plan
                    .source_disposition
                    .ok_or_else(|| missing("saying what becomes of its source"))?
                    .as_str()
                    .into();
            }
            _ => {}
        }
        arguments["targets"] = entries.iter().map(encode_target).collect();
        Ok((operation, arguments))
    }
}

impl ActionPort for NativeActions {
    fn apply(
        &self,
        plan: &ActionPlan,
        _options: ApplyOptions,
        cancel: &CancelToken,
    ) -> Result<ActionResult> {
        let (operation, arguments) = self.arguments(plan)?;
        let result = self.ask(operation, arguments, cancel)?;
        Ok(ActionResult {
            plan_id: plan.id.clone(),
            ..parse_action_result(&result)?
        })
    }

    fn restore(&self, journal_id: &str, cancel: &CancelToken) -> Result<ActionResult> {
        let arguments =
            json!({ "journalDirectory": self.journal_directory, "journalId": journal_id });
        parse_action_result(&self.ask("restore", arguments, cancel)?)
    }
}

impl InspectPort for NativeActions {
    fn inspect(
        &self,
        paths: &[RawPath],
        cancel: &CancelToken,
    ) -> Result<BTreeMap<String, InspectOutcome>> {
        let paths: Vec<String> = paths.iter().map(RawPath::base64).collect();
        parse_inspection(&self.ask("inspect", json!({ "paths": paths }), cancel)?)
    }
}

impl ActionJournalPort for NativeActions {
    fn list(&self, cursor: Option<&str>, limit: Option<usize>) -> Result<JournalPage> {
        let mut arguments = json!({
            "journalDirectory": self.journal_directory,
            "limit": limit.unwrap_or(PAGE_SIZE).max(1).to_string(),
        });
        if let Some(cursor) = cursor {
            arguments["cursor"] = cursor.into();
        }
        parse_journal_page(&self.ask("journal-reconcile", arguments, &CancelToken::new())?)
    }

    fn get(&self, id: &str) -> Result<Option<JournalRecord>> {
        let mut cursor = None;
        loop {
            let page = self.list(cursor.as_deref(), None)?;
            if let Some(found) = page.records.into_iter().find(|record| record.id == id) {
                return Ok(Some(found));
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(None);
            }
        }
    }
}

fn encode_target(entry: &PlannedEntry) -> Value {
    let expected = &entry.expected;
    let mut target = json!({
        "path": entry.path.base64(),
        "expected": {
            "device": expected.device.to_string(),
            "inode": expected.inode.to_string(),
            "mountId": expected.mount_id,
            "kind": expected.kind.as_str(),
            "apparentBytes": expected.apparent_bytes.to_string(),
            "modifiedNanoseconds": expected.modified_nanoseconds.to_string(),
        },
        "reviewedBytes": entry.reviewed_bytes.to_string(),
    });
    if let Some(subtree) = &entry.subtree {
        target["subtree"] = encode_subtree(subtree);
    }
    target
}

fn encode_subtree(subtree: &SubtreeManifest) -> Value {
    json!({ "entries": subtree.entries.to_string(), "digest": subtree.digest })
}

fn parse_inspection(result: &Value) -> Result<BTreeMap<String, InspectOutcome>> {
    let answers = result["paths"]
        .as_array()
        .ok_or_else(|| Error::Internal("The helper's inspection named no paths.".into()))?;
    answers
        .iter()
        .map(|answer| {
            let fields = object(answer, "an inspected path")?;
            let outcome = if let Some(subtree) = fields.get("subtree") {
                let subtree = object(subtree, "a subtree")?;
                InspectOutcome::Inspected(SubtreeManifest {
                    entries: decimal(subtree, "entries")?,
                    digest: text(subtree, "digest")?,
                })
            } else {
                let refusal = object(&answer["refusal"], "an inspection refusal")?;
                InspectOutcome::Refused {
                    code: text(refusal, "code")?,
                    message: sanitize_text(&text(refusal, "message")?),
                }
            };
            let hexadecimal = |digest: &str| {
                digest
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            };
            if let InspectOutcome::Inspected(subtree) = &outcome
                && (subtree.digest.len() != 64 || !hexadecimal(&subtree.digest))
            {
                return Err(Error::Internal(
                    "The helper answered an inspection in a shape Disktop does not recognise."
                        .into(),
                ));
            }
            Ok((path(fields, "path")?.base64(), outcome))
        })
        .collect()
}

pub fn refuse_error(event: &HelperEvent, client: &NativeHelperClient) -> Result<()> {
    let Some(failure) = event.failure() else {
        return Ok(());
    };
    Err(client
        .missing_capability(&failure)
        .unwrap_or_else(|| refusal(&failure, client.explain(&failure.message))))
}

fn refusal(failure: &HelperFailure, explanation: String) -> Error {
    let code = match failure.code.as_str() {
        "protected-path" | "unsafe-parent" => OperationFailureCode::ProtectedPath,
        "changed-target" => OperationFailureCode::ChangedTarget,
        "expired-plan" | "different-filesystem" | "invalid-arguments" | "unknown-request" => {
            OperationFailureCode::InvalidPlan
        }
        "no-safe-trash" => OperationFailureCode::Unsupported,
        "journal-write-failed" => OperationFailureCode::InternalError,
        "cancelled" => OperationFailureCode::Cancelled,
        _ => return Error::Internal(explanation),
    };
    Error::StartupRefused(OperationFailure {
        details: Some(vec![("helperCode".into(), failure.code.clone())]),
        ..OperationFailure::new(code, explanation)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine_client::ClientLimits;
    use disktop_core::domain::actions::{
        ActionState, EntryFingerprint, PlanInput, SourceDisposition, build_plan,
    };
    use disktop_core::domain::models::EntryKind;
    use disktop_core::domain::time::Timestamp;
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;
    use tempfile::TempDir;

    const JOURNAL: &str = "/home/example/.local/state/disktop";
    const TRASH: &str = "/home/example/.local/share/Trash";
    const ENGINE: &str = r#"read -r hello
printf '%s\n' '{"protocolVersion":1,"requestId":"hello-1","eventId":"1","event":"complete","result":{"helperVersion":"2","supportedOperations":[]}}'
read -r request
printf '%s\n' "$request" >> "$1/requests"
count=$(wc -l < "$1/requests")
cat "$1/reply-$count""#;

    fn encoded(path: &str) -> String {
        RawPath::from_utf8(path).base64()
    }

    fn entry(path: &str) -> PlannedEntry {
        PlannedEntry {
            path: RawPath::from_utf8(path),
            expected: EntryFingerprint {
                device: 66306,
                inode: 1_179_651,
                mount_id: "29".into(),
                kind: EntryKind::Directory,
                apparent_bytes: 4096,
                modified_nanoseconds: 1_758_000_000_123_456_789,
            },
            subtree: None,
            reviewed_bytes: 41_943_040,
        }
    }

    fn encoded_entry(path: &str) -> Value {
        json!({
            "path": encoded(path),
            "expected": {
                "device": "66306", "inode": "1179651", "mountId": "29", "kind": "directory",
                "apparentBytes": "4096", "modifiedNanoseconds": "1758000000123456789",
            },
            "reviewedBytes": "41943040",
        })
    }

    fn plan(operation: ActionOperation, change: impl FnOnce(&mut PlanInput)) -> ActionPlan {
        let mut input = PlanInput {
            operation,
            provider_id: "cache.language".into(),
            finding_id: None,
            scope_summary: "1 directory".into(),
            created_at: Timestamp::from_millis(1_790_845_200_000),
            expiry_minutes: 60,
            entries: vec![entry("/h/a")],
            manager: None,
            regeneration_cost: None,
            destination: None,
            source_disposition: None,
            keep_path: None,
            rule_hash: None,
            warnings: Vec::new(),
            id: Some("plan-1".into()),
        };
        change(&mut input);
        build_plan(input).unwrap()
    }

    fn trash_plan() -> ActionPlan {
        plan(ActionOperation::Trash, |_| {})
    }

    fn actions_with(start: StartEngine) -> NativeActions {
        NativeActions::new(NativeActionOptions {
            journal_directory: JOURNAL.into(),
            home_trash_directory: TRASH.into(),
            start,
        })
    }

    fn silent() -> NativeActions {
        actions_with(Arc::new(|| panic!("no engine should start")))
    }

    fn answering(operation: &str, answers: &[Value]) -> (TempDir, NativeActions) {
        let root = tempfile::tempdir().unwrap();
        for (index, answer) in answers.iter().enumerate() {
            let kind = if answer.get("code").is_some() {
                "error"
            } else {
                "complete"
            };
            let field = if kind == "error" { "error" } else { "result" };
            let event = json!({
                "protocolVersion": 1, "requestId": format!("{operation}-2"),
                "eventId": "2", "event": kind, field: answer,
            });
            fs::write(
                root.path().join(format!("reply-{}", index + 1)),
                format!("{event}\n"),
            )
            .unwrap();
        }
        let directory = root.path().display().to_string();
        let start: StartEngine = Arc::new(move || {
            NativeHelperClient::launch(
                Path::new("/bin/sh"),
                &["-c", ENGINE, "engine", &directory],
                ClientLimits::default(),
            )
        });
        (root, actions_with(start))
    }

    fn requests(root: &TempDir) -> Vec<Value> {
        fs::read_to_string(root.path().join("requests"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn completed() -> Value {
        json!({
            "journalId": "act-1", "state": "complete", "completed": "1", "skipped": "0",
            "failed": "0", "selectedBytes": "41943040", "bytesMovedToTrash": "41943039",
            "freeBytesBefore": "42949672960", "freeBytesAfter": "42949672961", "undoAvailable": true,
        })
    }

    #[test]
    fn every_reviewed_identity_is_sent_for_the_operation_the_plan_fixed() {
        let two = |input: &mut PlanInput| {
            input.entries = vec![entry("/h/a"), entry("/h/b")];
            input.keep_path = Some(RawPath::from_utf8("/h/b"));
        };
        let publish = |input: &mut PlanInput| {
            input.destination = Some(RawPath::from_utf8("/mnt/big"));
            input.source_disposition = Some(SourceDisposition::Permanent);
        };
        let base = |more: Value| {
            let mut value = json!({ "planId": "plan-1", "journalDirectory": encoded(JOURNAL) });
            for (name, field) in more.as_object().unwrap() {
                value[name] = field.clone();
            }
            value
        };
        let a = encoded_entry("/h/a");
        let trash = encoded(TRASH);
        for (plan, operation, expected) in [
            (
                trash_plan(),
                "trash",
                json!({ "homeTrashDirectory": trash, "targets": [a] }),
            ),
            (
                plan(ActionOperation::Permanent, |_| {}),
                "erase",
                json!({ "targets": [a] }),
            ),
            (
                plan(ActionOperation::DedupHardlink, two),
                "dedup-hardlink",
                json!({ "keep": encoded_entry("/h/b"), "targets": [a] }),
            ),
            (
                plan(ActionOperation::Move, publish),
                "copy-move",
                json!({ "homeTrashDirectory": trash, "destinationDirectory": encoded("/mnt/big"), "sourceDisposition": "permanent", "targets": [a] }),
            ),
            (
                plan(ActionOperation::Compress, publish),
                "compress",
                json!({ "homeTrashDirectory": trash, "destinationDirectory": encoded("/mnt/big"), "sourceDisposition": "permanent", "targets": [a] }),
            ),
        ] {
            assert_eq!(
                silent().arguments(&plan).unwrap(),
                (operation, base(expected))
            );
        }
    }

    #[test]
    fn reviewed_subtrees_reach_the_engine_and_an_unreviewed_trash_does_not() {
        let subtree = SubtreeManifest {
            entries: 9,
            digest: "b".repeat(64),
        };
        let encoded_subtree = json!({ "entries": "9", "digest": "b".repeat(64) });
        let with_subtree = |input: &mut PlanInput| input.entries[0].subtree = Some(subtree.clone());
        let (_, arguments) = silent()
            .arguments(&plan(ActionOperation::Trash, with_subtree))
            .unwrap();
        assert_eq!(arguments["targets"][0]["subtree"], encoded_subtree);

        let (operation, arguments) = silent()
            .arguments(&plan(ActionOperation::EmptyTrash, with_subtree))
            .unwrap();
        assert_eq!(operation, "empty-trash");
        assert_eq!(
            arguments["trashDirectories"],
            json!([{ "path": encoded("/h/a"), "subtree": encoded_subtree }])
        );
        assert!(
            silent()
                .arguments(&plan(ActionOperation::EmptyTrash, |_| {}))
                .is_err()
        );
    }

    #[test]
    fn a_plan_missing_what_it_must_fix_never_starts_an_engine() {
        for change in [
            |plan: &mut ActionPlan| plan.operation = ActionOperation::Move,
            |plan: &mut ActionPlan| plan.operation = ActionOperation::DedupHardlink,
            |plan: &mut ActionPlan| plan.operation = ActionOperation::Manager,
        ] {
            let mut broken = trash_plan();
            change(&mut broken);
            let answer = silent().apply(&broken, ApplyOptions::default(), &CancelToken::new());
            assert!(answer.is_err());
        }
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert_eq!(
            silent().apply(&trash_plan(), ApplyOptions::default(), &cancelled),
            Err(Error::Cancelled)
        );
    }

    #[test]
    fn a_result_keeps_its_byte_counts_apart_and_names_its_plan() {
        let (root, actions) = answering("trash", &[completed()]);
        let result = actions
            .apply(&trash_plan(), ApplyOptions::default(), &CancelToken::new())
            .unwrap();
        assert_eq!(result.plan_id, "plan-1");
        assert_eq!(result.journal_id, "act-1");
        assert_eq!(result.state, ActionState::Complete);
        assert_eq!(result.selected_bytes, Some(41_943_040));
        assert_eq!(result.bytes_moved_to_trash, 41_943_039);
        assert_eq!(result.free_bytes_before, Some(42_949_672_960));
        assert_eq!(result.free_bytes_after, Some(42_949_672_961));
        assert!(result.undo_available);
        let sent = &requests(&root)[0];
        assert_eq!(sent["operation"], "trash");
        assert_eq!(sent["arguments"]["targets"], json!([encoded_entry("/h/a")]));
    }

    #[test]
    fn a_success_without_a_journal_record_is_refused() {
        let mut result = completed();
        result["journalId"] = "".into();
        let (_root, actions) = answering("restore", &[result]);
        let error = actions.restore("act-1", &CancelToken::new()).unwrap_err();
        assert!(error.to_string().contains("journal"));
    }

    #[test]
    fn a_refusal_reaches_the_caller_as_a_failure_or_a_missing_capability() {
        let (_root, actions) = answering(
            "restore",
            &[
                json!({ "code": "protected-path", "message": "A protected root." }),
                json!({ "code": "permission-denied", "message": "Not yours." }),
            ],
        );
        let refused =
            |actions: &NativeActions| actions.restore("act-1", &CancelToken::new()).unwrap_err();
        let Error::StartupRefused(failure) = refused(&actions) else {
            panic!("a protected path is a refusal");
        };
        assert_eq!(failure.code, OperationFailureCode::ProtectedPath);
        assert_eq!(failure.message, "A protected root.");
        assert_eq!(
            failure.details,
            Some(vec![("helperCode".into(), "protected-path".into())])
        );
        let Error::CapabilityUnavailable(capability) = refused(&actions) else {
            panic!("a denied permission is a missing capability");
        };
        assert_eq!(capability.status, CapabilityStatus::PermissionDenied);

        for (code, expected) in [
            ("unsafe-parent", Some(OperationFailureCode::ProtectedPath)),
            ("changed-target", Some(OperationFailureCode::ChangedTarget)),
            ("expired-plan", Some(OperationFailureCode::InvalidPlan)),
            ("no-safe-trash", Some(OperationFailureCode::Unsupported)),
            (
                "journal-write-failed",
                Some(OperationFailureCode::InternalError),
            ),
            ("cancelled", Some(OperationFailureCode::Cancelled)),
            ("something-new", None),
        ] {
            let failure = HelperFailure {
                code: code.into(),
                message: String::new(),
            };
            let found = match refusal(&failure, "why".into()) {
                Error::StartupRefused(failure) => Some(failure.code),
                _ => None,
            };
            assert_eq!(found, expected, "{code}");
        }
    }

    fn record(id: &str) -> Value {
        json!({
            "id": id, "planId": "plan-1", "operation": "trash",
            "startedAtMilliseconds": "1759305679004", "state": "partial",
            "completed": "0", "skipped": "1", "failed": "0",
            "selectedBytes": "9007199254740993", "bytesMovedToTrash": "0",
            "items": [{
                "position": "0", "path": encoded("/h/a"), "outcome": "skipped",
                "message": "changed\u{1b}[2J\nsecond", "bytes": "1",
            }],
        })
    }

    #[test]
    fn a_record_is_found_across_journal_pages() {
        let (root, actions) = answering(
            "journal-reconcile",
            &[
                json!({ "reconciled": "1", "records": [record("act-1")], "nextCursor": "next" }),
                json!({ "reconciled": "0", "records": [record("act-2")] }),
            ],
        );
        let found = actions.get("act-2").unwrap().unwrap();
        assert_eq!(found.selected_bytes, Some(9_007_199_254_740_993));
        assert_eq!(found.started_at, "2025-10-01T08:01:19.004Z");
        let message = found.items[0].message.as_ref().unwrap();
        assert!(!message.chars().any(char::is_control));
        let sent = requests(&root);
        assert_eq!(
            sent[0]["arguments"],
            json!({ "journalDirectory": encoded(JOURNAL), "limit": "50" })
        );
        assert_eq!(sent[1]["arguments"]["cursor"], "next");
    }

    #[test]
    fn an_inspection_answers_per_path() {
        let answer = json!({ "paths": [
            { "path": encoded("/h/a"), "subtree": { "entries": "4", "digest": "c".repeat(64) } },
            { "path": encoded("/h/b"), "refusal": { "code": "protected-path", "message": "A mount\n below." } },
        ] });
        let (root, actions) = answering("inspect", &[answer]);
        let paths = ["/h/a", "/h/b"].map(RawPath::from_utf8);
        let answers = actions.inspect(&paths, &CancelToken::new()).unwrap();
        assert_eq!(
            requests(&root)[0]["arguments"],
            json!({ "paths": [encoded("/h/a"), encoded("/h/b")] })
        );
        assert_eq!(
            answers[&encoded("/h/a")],
            InspectOutcome::Inspected(SubtreeManifest {
                entries: 4,
                digest: "c".repeat(64)
            })
        );
        assert_eq!(
            answers[&encoded("/h/b")],
            InspectOutcome::Refused {
                code: "protected-path".into(),
                message: "A mount\u{240a} below.".into()
            }
        );
        for unreadable in [
            json!({}),
            json!({ "paths": [{ "path": encoded("/h/a") }] }),
            json!({ "paths": [{ "path": 7, "refusal": { "code": "a", "message": "b" } }] }),
            json!({ "paths": [{ "path": encoded("/h/a"), "subtree": { "entries": "4", "digest": "C" } }] }),
        ] {
            assert!(parse_inspection(&unreadable).is_err());
        }
    }
}
