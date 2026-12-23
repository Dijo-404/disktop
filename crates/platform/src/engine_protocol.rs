use std::str::FromStr;

use disktop_core::domain::actions::{ActionResult, ActionState};
use disktop_core::domain::duplicates::{DuplicateFile, DuplicateGroup};
use disktop_core::domain::managers::ManagerPrivilege;
use disktop_core::domain::models::{
    EntryKind, IndexedEntry, NotEntered, RawPath, ScanCompleteness, Warning,
};
use disktop_core::domain::paths::sanitize_text;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::{
    ItemOutcome, JournalCommandState, JournalItem, JournalManager, JournalManagerCommand,
    JournalPage, JournalRecord, JournalState,
};
use disktop_core::ports::duplicates::DuplicateReading;
use disktop_core::ports::scan::{
    Accounting, EntryPage, OwnerTotal, ScanEvent, ScanTotals, TypeTotal,
};
use disktop_core::{Error, Result};
use serde_json::{Map, Value};

pub const PROTOCOL_VERSION: u64 = 1;

pub fn parse_scan_result(result: &Value) -> Result<ScanEvent> {
    let fields = object(result, "a scan result")?;
    let complete = flag(fields, "complete")?;
    let warnings = list(fields, "warnings", parse_warning)?;
    if !complete && warnings.is_empty() {
        return Err(refused(
            "The helper reported a partial scan without saying what it missed",
        ));
    }
    Ok(ScanEvent::Complete {
        scan_id: text(fields, "scanId")?,
        accounting: choice(fields, "accounting", Accounting::parse)?,
        roots: list(fields, "roots", path_value)?,
        completeness: ScanCompleteness {
            complete,
            scanned_entries: decimal(fields, "scannedEntries")?,
            inaccessible_directories: decimal(fields, "inaccessibleDirectories")?,
            excluded_mounts: list(fields, "excludedMounts", path_value)?,
            warnings,
        },
        totals: ScanTotals {
            allocated_bytes: decimal(fields, "allocatedBytes")?,
            apparent_bytes: decimal(fields, "apparentBytes")?,
            shared_bytes: decimal(fields, "sharedBytes")?,
        },
        filesystems: list(fields, "filesystems", |value| {
            value
                .as_str()
                .filter(|text| is_decimal(text))
                .map(str::to_owned)
                .ok_or_else(|| {
                    refused("The helper returned 'filesystems' without decimal identities")
                })
        })?,
    })
}

pub fn parse_progress(progress: &Value) -> Result<ScanEvent> {
    let fields = object(progress, "a progress event")?;
    Ok(ScanEvent::Progress {
        scanned_entries: decimal(fields, "scannedEntries")?,
        processed_bytes: optional(fields, "processedBytes", decimal)?.unwrap_or(0),
        inaccessible_directories: optional(fields, "inaccessibleDirectories", decimal)?
            .unwrap_or(0),
        current_path: optional(fields, "currentPath", path)?,
    })
}

pub fn parse_index_page(result: &Value) -> Result<EntryPage> {
    let fields = object(result, "an index page")?;
    Ok(EntryPage {
        entries: list(fields, "entries", parse_index_entry)?,
        next_cursor: optional(fields, "nextCursor", text)?,
        type_totals: optional(fields, "typeTotals", |fields, name| {
            list(fields, name, |value| {
                let total = object(value, "a type total")?;
                Ok(TypeTotal {
                    extension: text(total, "extension")?,
                    entries: decimal(total, "entries")?,
                    allocated_bytes: decimal(total, "allocatedBytes")?,
                    apparent_bytes: decimal(total, "apparentBytes")?,
                })
            })
        })?,
        owner_totals: optional(fields, "ownerTotals", |fields, name| {
            list(fields, name, |value| {
                let total = object(value, "an owner total")?;
                Ok(OwnerTotal {
                    owner_id: decimal(total, "ownerId")?,
                    entries: decimal(total, "entries")?,
                    allocated_bytes: decimal(total, "allocatedBytes")?,
                    apparent_bytes: decimal(total, "apparentBytes")?,
                })
            })
        })?,
    })
}

fn parse_index_entry(value: &Value) -> Result<IndexedEntry> {
    let fields = object(value, "an index entry")?;
    Ok(IndexedEntry {
        id: text(fields, "id")?,
        parent_id: optional(fields, "parentId", text)?,
        path: path(fields, "path")?,
        kind: choice(fields, "kind", EntryKind::parse)?,
        device: decimal(fields, "device")?,
        inode: decimal(fields, "inode")?,
        mount_id: text(fields, "mountId")?,
        link_count: decimal(fields, "linkCount")?,
        apparent_bytes: decimal(fields, "apparentBytes")?,
        allocated_bytes: decimal(fields, "allocatedBytes")?,
        owner_id: decimal(fields, "ownerId")?,
        modified_nanoseconds: decimal(fields, "modifiedNanoseconds")?,
        shared: flag(fields, "shared")?,
        child_entries: optional(fields, "childEntries", decimal)?,
        not_entered: optional(fields, "notEntered", |fields, name| {
            choice(fields, name, NotEntered::parse)
        })?,
        broken: optional(fields, "broken", flag)?,
    })
}

fn parse_warning(value: &Value) -> Result<Warning> {
    let fields = object(value, "a scan warning")?;
    Ok(Warning {
        code: text(fields, "code")?,
        message: text(fields, "message")?,
        path: optional(fields, "path", path)?,
    })
}

pub fn parse_duplicate_result(result: &Value) -> Result<DuplicateReading> {
    let fields = object(result, "a duplicate result")?;
    let complete = flag(fields, "complete")?;
    let warnings = list(fields, "warnings", |value| {
        let message = value
            .as_str()
            .ok_or_else(|| unexpected("warnings", "a list of sentences"))?;
        Ok(Warning::new("incomplete-search", message))
    })?;
    if !complete && warnings.is_empty() {
        return Err(refused(
            "The helper reported an incomplete duplicate search without saying what it missed",
        ));
    }
    Ok(DuplicateReading {
        groups: list(fields, "groups", parse_duplicate_group)?,
        complete,
        warnings,
        candidates_read: decimal(fields, "candidatesRead")?,
        files_hashed: decimal(fields, "filesHashed")?,
    })
}

fn parse_duplicate_group(value: &Value) -> Result<DuplicateGroup> {
    let fields = object(value, "a duplicate group")?;
    let digest = text(fields, "digest")?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(refused(
            "The helper returned a duplicate group without a hexadecimal digest",
        ));
    }
    let files = list(fields, "files", |value| {
        let file = object(value, "a duplicate file")?;
        Ok(DuplicateFile {
            path: path(file, "path")?,
            device: decimal(file, "device")?,
            inode: decimal(file, "inode")?,
            apparent_bytes: decimal(file, "apparentBytes")?,
            modified_nanoseconds: decimal(file, "modifiedNanoseconds")?,
            owner_id: decimal(file, "ownerId")?,
            group_id: decimal(file, "groupId")?,
            permissions: file
                .get("permissions")
                .and_then(Value::as_u64)
                .and_then(|bits| u32::try_from(bits).ok())
                .ok_or_else(|| unexpected("permissions", "permission bits"))?,
        })
    })?;
    if files.len() < 2 {
        return Err(refused(
            "The helper returned a duplicate group holding fewer than two files",
        ));
    }
    Ok(DuplicateGroup {
        apparent_bytes: decimal(fields, "apparentBytes")?,
        digest,
        files,
    })
}

pub fn parse_action_result(result: &Value) -> Result<ActionResult> {
    let fields = object(result, "an action result")?;
    let journal_id = optional(fields, "journalId", text)?
        .filter(|id| !id.is_empty())
        .ok_or_else(|| refused("The helper reported an action with no durable journal record"))?;
    Ok(ActionResult {
        plan_id: String::new(),
        completed: decimal(fields, "completed")?,
        skipped: decimal(fields, "skipped")?,
        failed: decimal(fields, "failed")?,
        selected_bytes: optional(fields, "selectedBytes", decimal)?,
        bytes_moved_to_trash: decimal(fields, "bytesMovedToTrash")?,
        free_bytes_before: optional(fields, "freeBytesBefore", decimal)?,
        free_bytes_after: optional(fields, "freeBytesAfter", decimal)?,
        state: choice(fields, "state", ActionState::parse)?,
        journal_id,
        undo_available: flag(fields, "undoAvailable")?,
        verification: Vec::new(),
    })
}

pub fn parse_journal_page(result: &Value) -> Result<JournalPage> {
    let fields = object(result, "a journal page")?;
    Ok(JournalPage {
        records: list(fields, "records", parse_journal_record)?,
        next_cursor: optional(fields, "nextCursor", text)?,
        reconciled: decimal(fields, "reconciled")?,
    })
}

fn parse_journal_record(value: &Value) -> Result<JournalRecord> {
    let fields = object(value, "a journal record")?;
    let operation = text(fields, "operation")?;
    let manager = optional(fields, "manager", |fields, name| {
        parse_manager_record(&fields[name])
    })?;
    if (operation == "manager") != manager.is_some() {
        return Err(refused(
            "The helper returned a journal record whose manager details do not match its operation",
        ));
    }
    let selected_bytes = optional(fields, "selectedBytes", decimal)?;
    if manager.is_none() && selected_bytes.is_none() {
        return Err(refused(
            "The helper returned a journal record without the bytes it selected",
        ));
    }
    Ok(JournalRecord {
        id: text(fields, "id")?,
        plan_id: text(fields, "planId")?,
        operation,
        started_at: instant(fields, "startedAtMilliseconds")?,
        finished_at: optional(fields, "finishedAtMilliseconds", instant)?,
        state: choice(fields, "state", JournalState::parse)?,
        completed: decimal(fields, "completed")?,
        skipped: decimal(fields, "skipped")?,
        failed: decimal(fields, "failed")?,
        selected_bytes,
        bytes_moved_to_trash: decimal(fields, "bytesMovedToTrash")?,
        free_bytes_before: optional(fields, "freeBytesBefore", decimal)?,
        free_bytes_after: optional(fields, "freeBytesAfter", decimal)?,
        items: list(fields, "items", |value| {
            let item = object(value, "a journal item")?;
            Ok(JournalItem {
                path: path(item, "path")?,
                destination: optional(item, "destination", path)?,
                outcome: choice(item, "outcome", ItemOutcome::parse)?,
                message: optional(item, "message", text)?.map(|message| sanitize_text(&message)),
                bytes: decimal(item, "bytes")?,
            })
        })?,
        items_omitted: optional(fields, "itemsOmitted", decimal)?,
        manager,
    })
}

fn parse_manager_record(value: &Value) -> Result<JournalManager> {
    let fields = object(value, "a manager record")?;
    Ok(JournalManager {
        adapter: text(fields, "adapter")?,
        action: text(fields, "action")?,
        privilege: choice(fields, "privilege", ManagerPrivilege::parse)?,
        estimated_bytes: optional(fields, "estimatedBytes", decimal)?,
        commands: list(fields, "commands", |value| {
            let command = object(value, "a manager command")?;
            Ok(JournalManagerCommand {
                tool: text(command, "tool")?,
                arguments: list(command, "arguments", |argument| {
                    argument
                        .as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| unexpected("arguments", "a list of words"))
                })?,
                state: choice(command, "state", JournalCommandState::parse)?,
                exit_code: optional(command, "exitCode", |fields, name| {
                    text(fields, name)?
                        .parse()
                        .map_err(|_| unexpected(name, "a decimal integer"))
                })?,
                output: optional(command, "output", text)?.map(|output| sanitize_text(&output)),
            })
        })?,
    })
}

fn refused(message: impl Into<String>) -> Error {
    Error::Internal(message.into())
}

fn unexpected(field: &str, wanted: &str) -> Error {
    refused(format!(
        "The helper returned '{field}' as something other than {wanted}"
    ))
}

pub fn object<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| refused(format!("The helper returned {what} that is not an object")))
}

fn optional<T>(
    fields: &Map<String, Value>,
    name: &str,
    read: impl FnOnce(&Map<String, Value>, &str) -> Result<T>,
) -> Result<Option<T>> {
    fields
        .contains_key(name)
        .then(|| read(fields, name))
        .transpose()
}

pub fn text(fields: &Map<String, Value>, name: &str) -> Result<String> {
    fields
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| unexpected(name, "text"))
}

fn flag(fields: &Map<String, Value>, name: &str) -> Result<bool> {
    fields
        .get(name)
        .and_then(Value::as_bool)
        .ok_or_else(|| unexpected(name, "true or false"))
}

fn is_decimal(text: &str) -> bool {
    text == "0"
        || !text.is_empty()
            && !text.starts_with('0')
            && text.bytes().all(|byte| byte.is_ascii_digit())
}

pub fn decimal<T: FromStr>(fields: &Map<String, Value>, name: &str) -> Result<T> {
    fields
        .get(name)
        .and_then(Value::as_str)
        .filter(|text| is_decimal(text))
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| unexpected(name, "a decimal string"))
}

fn choice<T>(
    fields: &Map<String, Value>,
    name: &str,
    parse: impl FnOnce(&str) -> Option<T>,
) -> Result<T> {
    let word = text(fields, name)?;
    parse(&word).ok_or_else(|| refused(format!("The helper returned an unknown {name} '{word}'")))
}

fn list<T>(
    fields: &Map<String, Value>,
    name: &str,
    read: impl FnMut(&Value) -> Result<T>,
) -> Result<Vec<T>> {
    fields
        .get(name)
        .and_then(Value::as_array)
        .ok_or_else(|| unexpected(name, "a list"))?
        .iter()
        .map(read)
        .collect()
}

fn path_value(value: &Value) -> Result<RawPath> {
    value
        .as_str()
        .ok_or_else(|| refused("The helper returned a path that is not base64"))
        .and_then(RawPath::from_base64)
}

pub fn path(fields: &Map<String, Value>, name: &str) -> Result<RawPath> {
    fields
        .get(name)
        .ok_or_else(|| unexpected(name, "a byte path"))
        .and_then(path_value)
}

fn instant(fields: &Map<String, Value>, name: &str) -> Result<String> {
    Ok(Timestamp::from_millis(decimal(fields, name)?).to_iso())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn encoded(path: &str) -> String {
        RawPath::from_utf8(path).base64()
    }

    fn with(mut value: Value, changes: Value) -> Value {
        for (name, change) in changes.as_object().unwrap() {
            if change.is_null() {
                value.as_object_mut().unwrap().remove(name);
            } else {
                value[name] = change.clone();
            }
        }
        value
    }

    fn scan() -> Value {
        json!({
            "scanId": "scan-1790000000", "complete": true, "roots": [encoded("/h")],
            "accounting": "allocated", "scannedEntries": "3", "inaccessibleDirectories": "0",
            "allocatedBytes": "18446744073709551615", "apparentBytes": "5", "sharedBytes": "0",
            "excludedMounts": [], "warnings": [], "filesystems": ["2049"],
        })
    }

    #[test]
    fn a_scan_keeps_every_number_whole_and_refuses_what_it_cannot_trust() {
        let ScanEvent::Complete { roots, totals, .. } = parse_scan_result(&scan()).unwrap() else {
            panic!("a scan result is a completion");
        };
        assert_eq!(roots, [RawPath::from_utf8("/h")]);
        assert_eq!(totals.allocated_bytes, u64::MAX);
        let warning =
            json!([{ "code": "cancelled", "message": "Stopped.", "path": encoded("/h/a") }]);
        assert!(
            parse_scan_result(&with(
                scan(),
                json!({ "complete": false, "warnings": warning })
            ))
            .is_ok()
        );
        for changes in [
            json!({ "complete": false }),
            json!({ "accounting": "guessed" }),
            json!({ "scanId": null }),
            json!({ "allocatedBytes": 5 }),
            json!({ "allocatedBytes": "05" }),
            json!({ "allocatedBytes": "+5" }),
            json!({ "allocatedBytes": "18446744073709551616" }),
            json!({ "roots": ["/h"] }),
            json!({ "warnings": null }),
            json!({ "filesystems": ["8:1"] }),
        ] {
            assert!(
                parse_scan_result(&with(scan(), changes.clone())).is_err(),
                "{changes}"
            );
        }
        assert!(parse_scan_result(&Value::Null).is_err());
    }

    #[test]
    fn an_index_page_carries_every_optional_column_it_was_given() {
        let entry = json!({
            "id": "7", "path": encoded("/h/a"), "kind": "directory", "device": "1", "inode": "2",
            "mountId": "29", "linkCount": "2", "apparentBytes": "1", "allocatedBytes": "4096",
            "ownerId": "1000", "modifiedNanoseconds": "1759190400000000000", "shared": false,
        });
        let page = parse_index_page(&json!({ "scanId": "s", "entries": [
            entry,
            with(entry.clone(), json!({ "parentId": "1", "childEntries": "3", "notEntered": "snapshot", "broken": false })),
        ], "ownerTotals": [{ "ownerId": "1000", "entries": "1", "allocatedBytes": "2", "apparentBytes": "3" }] }))
        .unwrap();
        assert_eq!(page.entries[0].child_entries, None);
        assert_eq!(page.entries[0].not_entered, None);
        assert_eq!(page.entries[1].child_entries, Some(3));
        assert_eq!(page.entries[1].not_entered, Some(NotEntered::Snapshot));
        assert_eq!(page.owner_totals.unwrap()[0].allocated_bytes, 2);
        assert_eq!(page.type_totals, None);
        for changes in [
            json!({ "kind": "socket" }),
            json!({ "path": null }),
            json!({ "shared": null }),
            json!({ "mountId": 29 }),
        ] {
            let page = json!({ "scanId": "s", "entries": [with(entry.clone(), changes.clone())] });
            assert!(parse_index_page(&page).is_err(), "{changes}");
        }
    }

    #[test]
    fn a_duplicate_group_needs_two_files_and_a_digest() {
        let file = json!({
            "path": encoded("/h/a"), "device": "1", "inode": "2", "apparentBytes": "3",
            "modifiedNanoseconds": "4", "ownerId": "5", "groupId": "6", "permissions": 420,
        });
        let group =
            json!({ "apparentBytes": "3", "digest": "ab".repeat(32), "files": [file, file] });
        let result = |group: Value| json!({ "groups": [group], "complete": true, "warnings": [], "candidatesRead": "2", "filesHashed": "2" });
        let reading = parse_duplicate_result(&result(group.clone())).unwrap();
        assert_eq!(reading.groups[0].files[1].permissions, 0o644);
        for changes in [
            json!({ "files": [file] }),
            json!({ "digest": "AB".repeat(32) }),
            json!({ "digest": "ab" }),
            json!({ "files": [file, with(file.clone(), json!({ "permissions": 1.5 }))] }),
        ] {
            assert!(
                parse_duplicate_result(&result(with(group.clone(), changes.clone()))).is_err(),
                "{changes}"
            );
        }
        let partial = with(result(group), json!({ "complete": false }));
        assert!(parse_duplicate_result(&partial).is_err());
        let explained =
            parse_duplicate_result(&with(partial, json!({ "warnings": ["Stopped."] }))).unwrap();
        assert_eq!(
            explained.warnings,
            [Warning::new("incomplete-search", "Stopped.")]
        );
    }

    #[test]
    fn an_action_without_a_journal_record_is_never_a_success() {
        let result = json!({
            "journalId": "action-1", "state": "complete", "completed": "1", "skipped": "0",
            "failed": "0", "bytesMovedToTrash": "9", "undoAvailable": true,
        });
        let parsed = parse_action_result(&result).unwrap();
        assert_eq!(
            (parsed.bytes_moved_to_trash, parsed.selected_bytes),
            (9, None)
        );
        for changes in [
            json!({ "journalId": null }),
            json!({ "journalId": "" }),
            json!({ "state": "in-progress" }),
            json!({ "undoAvailable": null }),
        ] {
            assert!(
                parse_action_result(&with(result.clone(), changes.clone())).is_err(),
                "{changes}"
            );
        }
    }

    #[test]
    fn a_journal_record_agrees_with_its_operation() {
        let record = json!({
            "id": "action-1", "planId": "plan-1", "operation": "trash", "startedAtMilliseconds": "0",
            "state": "in-progress", "completed": "0", "skipped": "0", "failed": "1",
            "selectedBytes": "1", "bytesMovedToTrash": "0",
            "items": [{ "position": "0", "path": encoded("/h/a"), "outcome": "failed", "message": "no\u{1b}", "destination": encoded("/t/a"), "bytes": "1" }],
        });
        let manager = json!({
            "adapter": "docker", "action": "docker.prune", "privilege": "user",
            "commands": [{ "position": "0", "tool": "docker", "arguments": ["rm", "x"], "state": "uncertain", "exitCode": "-1", "output": "bad\u{1b}[2J" }],
        });
        let page =
            |record: Value| json!({ "reconciled": "1", "records": [record], "nextCursor": "c" });
        let parsed = parse_journal_page(&page(record.clone())).unwrap();
        assert_eq!(parsed.records[0].started_at, "1970-01-01T00:00:00.000Z");
        assert_eq!(
            parsed.records[0].items[0].message.as_deref(),
            Some("no\u{241b}")
        );
        assert_eq!(
            parsed.records[0].items[0].destination,
            Some(RawPath::from_utf8("/t/a"))
        );
        let managed = with(
            record.clone(),
            json!({ "operation": "manager", "manager": manager, "selectedBytes": null }),
        );
        let parsed = parse_journal_page(&page(managed)).unwrap();
        assert_eq!(parsed.records[0].selected_bytes, None);
        let command = &parsed.records[0].manager.as_ref().unwrap().commands[0];
        assert_eq!(command.exit_code, Some(-1));
        assert_eq!(command.state, JournalCommandState::Uncertain);
        assert_eq!(command.output.as_deref(), Some("bad\u{241b}[2J"));
        for changes in [
            json!({ "operation": "manager" }),
            json!({ "manager": manager }),
            json!({ "selectedBytes": null }),
            json!({ "state": "done" }),
        ] {
            assert!(
                parse_journal_page(&page(with(record.clone(), changes.clone()))).is_err(),
                "{changes}"
            );
        }
    }
}
