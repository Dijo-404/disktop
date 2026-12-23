use disktop_app::encode::without_nulls;
pub use disktop_app::encode::{
    encode_alert, encode_capability, encode_category_total, encode_completeness, encode_device,
    encode_filesystem, encode_finding, encode_finding_size, encode_indexed_entry,
    encode_provider_report, encode_raw_path, encode_raw_paths, encode_scan_totals,
    encode_storage_volume, encode_type_total, encode_unmounted_volume, encode_warning,
};
use disktop_app::snapshots::DirectoryChange;
use disktop_core::domain::actions::{ActionPlan, ActionResult, PlannedEntry};
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::managers::{ManagerCount, ManagerScope, describe_command};
use disktop_core::domain::models::Warning;
use disktop_core::domain::sizes::decimal_bytes;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::{JournalManager, JournalRecord};
use disktop_core::ports::snapshots::SnapshotSummary;
use serde_json::{Value, json};

pub const SCHEMA_VERSION: &str = "1";

disktop_core::string_enum!(EnvelopeStatus {
    Complete => "complete",
    Incomplete => "incomplete",
    Error => "error",
});

pub struct ExitCodes {
    pub complete: i32,
    pub alert_threshold_reached: i32,
    pub operational_error: i32,
    pub incomplete: i32,
    pub interrupted: i32,
}

pub const EXIT: ExitCodes = ExitCodes {
    complete: 0,
    alert_threshold_reached: 1,
    operational_error: 2,
    incomplete: 3,
    interrupted: 130,
};

pub struct EnvelopeInput {
    pub command: String,
    pub generated_at: Timestamp,
    pub status: EnvelopeStatus,
    pub exit_code: i32,
    pub warnings: Vec<Warning>,
    pub data: Option<Value>,
    pub failure: Option<OperationFailure>,
}

pub fn build_envelope(input: EnvelopeInput) -> Value {
    let warnings: Vec<_> = input.warnings.iter().map(encode_warning).collect();
    let mut envelope = json!({
        "schemaVersion": SCHEMA_VERSION,
        "command": input.command,
        "generatedAt": input.generated_at.to_iso(),
        "status": input.status.as_str(),
        "exitCode": input.exit_code,
    });
    if !warnings.is_empty() {
        envelope["warnings"] = warnings.into();
    }
    if input.status == EnvelopeStatus::Error {
        let failure = input.failure.unwrap_or_else(|| {
            OperationFailure::new(
                OperationFailureCode::InternalError,
                "The command failed without a reason.",
            )
        });
        envelope["error"] = encode_failure(&failure);
    } else {
        envelope["data"] = input.data.unwrap_or_else(|| json!({}));
    }
    envelope
}

pub fn write_envelope(write: &mut dyn FnMut(&str), envelope: &Value) {
    write(&format!("{envelope:#}\n"));
}

pub fn encode_failure(failure: &OperationFailure) -> Value {
    let details = failure.details.as_ref().map(|details| {
        details
            .iter()
            .map(|(key, value)| (key.clone(), Value::from(value.as_str())))
            .collect::<serde_json::Map<_, _>>()
    });
    without_nulls(json!({
        "code": failure.code.as_str(),
        "message": failure.message,
        "details": details,
    }))
}

pub fn encode_snapshot(snapshot: &SnapshotSummary) -> Value {
    let scope = &snapshot.scope;
    let directories: Vec<_> = snapshot
        .directories
        .iter()
        .map(|entry| {
            json!({
                "path": encode_raw_path(&entry.path),
                "allocatedBytes": decimal_bytes(entry.allocated_bytes),
                "apparentBytes": decimal_bytes(entry.apparent_bytes),
            })
        })
        .collect();
    json!({
        "id": snapshot.id,
        "scanId": snapshot.scan_id,
        "scannedAt": snapshot.scanned_at,
        "scope": without_nulls(json!({
            "roots": encode_raw_paths(&scope.roots),
            "excludes": encode_raw_paths(&scope.excludes),
            "accounting": scope.accounting.as_str(),
            "crossFilesystems": scope.cross_filesystems,
            "filesystems": scope.filesystems,
            "administrator": scope.administrator.then_some(true),
        })),
        "totals": encode_scan_totals(&snapshot.totals),
        "completeness": encode_completeness(&snapshot.completeness),
        "directories": directories,
    })
}

pub fn encode_directory_change(change: &DirectoryChange) -> Value {
    json!({
        "path": encode_raw_path(&change.path),
        "kind": change.kind.as_str(),
        "earlierBytes": decimal_bytes(change.earlier_bytes),
        "laterBytes": decimal_bytes(change.later_bytes),
        "deltaBytes": change.delta_bytes.to_string(),
    })
}

pub fn encode_manager_scope(scope: &ManagerScope) -> Value {
    let items: Vec<_> = scope
        .items
        .iter()
        .map(|item| without_nulls(json!({ "id": item.id, "bytes": item.bytes.map(decimal_bytes) })))
        .collect();
    let commands: Vec<_> = scope
        .commands
        .iter()
        .map(|command| {
            json!({
                "tool": command.tool,
                "arguments": command.arguments,
                "display": describe_command(command, scope.privilege),
            })
        })
        .collect();
    let count = match scope.count {
        ManagerCount::Unknown => json!({ "kind": "unknown" }),
        ManagerCount::Exact(value) => json!({ "kind": "exact", "value": decimal_bytes(value) }),
        ManagerCount::Estimated(value) => {
            json!({ "kind": "estimated", "value": decimal_bytes(value) })
        }
    };
    without_nulls(json!({
        "action": scope.action.as_str(),
        "adapter": scope.adapter.as_str(),
        "privilege": scope.privilege.as_str(),
        "parameters": scope.parameters,
        "items": items,
        "commands": commands,
        "perItem": scope.per_item,
        "count": count,
        "estimatedBytes": scope.estimated_bytes.map(decimal_bytes),
        "preview": scope.preview.as_str(),
    }))
}

fn encode_planned_entry(entry: &PlannedEntry) -> Value {
    let expected = &entry.expected;
    let subtree = entry.subtree.as_ref().map(
        |subtree| json!({ "entries": decimal_bytes(subtree.entries), "digest": subtree.digest }),
    );
    without_nulls(json!({
        "path": encode_raw_path(&entry.path),
        "expected": {
            "device": decimal_bytes(expected.device),
            "inode": decimal_bytes(expected.inode),
            "mountId": expected.mount_id,
            "kind": expected.kind.as_str(),
            "apparentBytes": decimal_bytes(expected.apparent_bytes),
            "modifiedNanoseconds": expected.modified_nanoseconds.max(0).to_string(),
        },
        "reviewedBytes": decimal_bytes(entry.reviewed_bytes),
        "subtree": subtree,
    }))
}

pub fn encode_action_plan(plan: &ActionPlan) -> Value {
    let entries = plan
        .entries
        .as_ref()
        .map(|entries| entries.iter().map(encode_planned_entry).collect::<Vec<_>>());
    without_nulls(json!({
        "id": plan.id,
        "operation": plan.operation.as_str(),
        "createdAt": plan.created_at,
        "expiresAt": plan.expires_at,
        "providerId": plan.provider_id,
        "findingId": plan.finding_id,
        "scopeSummary": plan.scope_summary,
        "reversibility": plan.reversibility.as_str(),
        "permission": plan.permission.as_str(),
        "exactItemCount": plan.exact_item_count.map(decimal_bytes),
        "selectedBytes": plan.selected_bytes.map(decimal_bytes),
        "entries": entries,
        "managerScope": plan.manager_scope,
        "manager": plan.manager.as_ref().map(encode_manager_scope),
        "regenerationCost": plan.regeneration_cost,
        "destination": plan.destination.as_ref().map(encode_raw_path),
        "sourceDisposition": plan.source_disposition.map(|disposition| disposition.as_str()),
        "keepPath": plan.keep_path.as_ref().map(encode_raw_path),
        "ruleHash": plan.rule_hash,
        "warnings": plan.warnings,
    }))
}

pub fn encode_action_result(
    result: &ActionResult,
    observed_free_space_change: Option<i128>,
    notes: &[String],
) -> Value {
    let verification: Vec<_> = result
        .verification
        .iter()
        .map(|check| {
            json!({
                "check": check.check.as_str(),
                "outcome": check.outcome.as_str(),
                "detail": check.detail,
            })
        })
        .collect();
    without_nulls(json!({
        "planId": result.plan_id,
        "journalId": result.journal_id,
        "state": result.state.as_str(),
        "completed": decimal_bytes(result.completed),
        "skipped": decimal_bytes(result.skipped),
        "failed": decimal_bytes(result.failed),
        "selectedBytes": result.selected_bytes.map(decimal_bytes),
        "bytesMovedToTrash": decimal_bytes(result.bytes_moved_to_trash),
        "freeBytesBefore": result.free_bytes_before.map(decimal_bytes),
        "freeBytesAfter": result.free_bytes_after.map(decimal_bytes),
        "observedFreeSpaceChange": observed_free_space_change.map(|change| change.to_string()),
        "undoAvailable": result.undo_available,
        "verification": verification,
        "notes": (!notes.is_empty()).then_some(notes),
    }))
}

fn encode_journal_manager(manager: &JournalManager) -> Value {
    let commands: Vec<_> = manager
        .commands
        .iter()
        .map(|command| {
            without_nulls(json!({
                "tool": command.tool,
                "arguments": command.arguments,
                "state": command.state.as_str(),
                "exitCode": command.exit_code.map(|code| code.to_string()),
                "output": command.output,
            }))
        })
        .collect();
    without_nulls(json!({
        "adapter": manager.adapter,
        "action": manager.action,
        "privilege": manager.privilege.as_str(),
        "estimatedBytes": manager.estimated_bytes.map(decimal_bytes),
        "commands": commands,
    }))
}

pub fn encode_journal_record(record: &JournalRecord) -> Value {
    let items: Vec<_> = record
        .items
        .iter()
        .map(|item| {
            without_nulls(json!({
                "path": encode_raw_path(&item.path),
                "destination": item.destination.as_ref().map(encode_raw_path),
                "outcome": item.outcome.as_str(),
                "message": item.message,
                "bytes": decimal_bytes(item.bytes),
            }))
        })
        .collect();
    without_nulls(json!({
        "id": record.id,
        "planId": record.plan_id,
        "operation": record.operation,
        "startedAt": record.started_at,
        "finishedAt": record.finished_at,
        "state": record.state.as_str(),
        "completed": decimal_bytes(record.completed),
        "skipped": decimal_bytes(record.skipped),
        "failed": decimal_bytes(record.failed),
        "selectedBytes": record.selected_bytes.map(decimal_bytes),
        "bytesMovedToTrash": decimal_bytes(record.bytes_moved_to_trash),
        "manager": record.manager.as_ref().map(encode_journal_manager),
        "freeBytesBefore": record.free_bytes_before.map(decimal_bytes),
        "freeBytesAfter": record.free_bytes_after.map(decimal_bytes),
        "items": items,
        "itemsOmitted": record.items_omitted.filter(|&count| count > 0).map(decimal_bytes),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::models::RawPath;
    use disktop_core::ports::actions::JournalState;

    fn input(status: EnvelopeStatus) -> EnvelopeInput {
        EnvelopeInput {
            command: "scan".into(),
            generated_at: Timestamp::from_millis(0),
            status,
            exit_code: 3,
            warnings: vec![],
            data: None,
            failure: None,
        }
    }

    #[test]
    fn an_envelope_is_written_as_javascript_wrote_it() {
        let mut written = String::new();
        let envelope = build_envelope(EnvelopeInput {
            data: Some(json!({ "entries": [], "names": ["a\u{1b}"] })),
            warnings: vec![Warning {
                path: Some(RawPath::from_utf8("/a")),
                ..Warning::new("x", "y")
            }],
            ..input(EnvelopeStatus::Incomplete)
        });
        write_envelope(&mut |text| written.push_str(text), &envelope);
        assert_eq!(
            written,
            r#"{
  "schemaVersion": "1",
  "command": "scan",
  "generatedAt": "1970-01-01T00:00:00.000Z",
  "status": "incomplete",
  "exitCode": 3,
  "warnings": [
    {
      "code": "x",
      "message": "y",
      "path": {
        "bytesBase64": "L2E=",
        "display": "/a",
        "utf8": "/a"
      }
    }
  ],
  "data": {
    "entries": [],
    "names": [
      "a\u001b"
    ]
  }
}
"#
        );
    }

    #[test]
    fn an_error_envelope_always_carries_a_reason_and_never_data() {
        let envelope = build_envelope(input(EnvelopeStatus::Error));
        assert_eq!(envelope["error"]["code"], "internal-error");
        assert!(envelope.get("data").is_none() && envelope.get("warnings").is_none());

        let mut failure = OperationFailure::new(OperationFailureCode::InvalidInput, "no");
        failure.details = Some(vec![("path".into(), "/a".into())]);
        assert_eq!(
            encode_failure(&failure).to_string(),
            r#"{"code":"invalid-input","message":"no","details":{"path":"/a"}}"#
        );
    }

    #[test]
    fn a_record_whose_page_left_items_out_says_how_many() {
        let mut record = JournalRecord {
            id: "journal-1".into(),
            plan_id: "plan-1".into(),
            operation: "trash".into(),
            started_at: "2026-10-03T09:00:00.000Z".into(),
            finished_at: None,
            state: JournalState::Partial,
            completed: 499_000,
            skipped: 0,
            failed: 1_000,
            selected_bytes: None,
            bytes_moved_to_trash: 1,
            free_bytes_before: None,
            free_bytes_after: None,
            items: vec![],
            items_omitted: Some(499_999),
            manager: None,
        };
        assert_eq!(encode_journal_record(&record)["itemsOmitted"], "499999");
        for none in [None, Some(0)] {
            record.items_omitted = none;
            assert!(encode_journal_record(&record).get("itemsOmitted").is_none());
        }
    }
}
