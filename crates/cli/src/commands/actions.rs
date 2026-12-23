use disktop_app::apply_action::{ApplyOutcome, ApplyRequest};
use disktop_app::duplicates::{DecidedGroup, DuplicateOutcome};
use disktop_app::explore::parse_size;
use disktop_app::find::{FindKind, FindOutcome, FindRequest};
use disktop_app::plan_action::{PlanOutcome, PlanRequest};
use disktop_app::undo::UndoOutcome;
use disktop_core::domain::actions::{ActionOperation, ActionState, SourceDisposition};
use disktop_core::domain::duplicates::{KeepDecision, KeepRule};
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::models::{IndexedEntry, Warning};
use disktop_core::domain::staleness::{StalenessBasis, stale_before_nanoseconds};
use disktop_core::ports::scan::Accounting;
use disktop_core::ports::snapshots::SnapshotSummary;
use disktop_core::{Error, Result};
use serde_json::{Value, json};

use super::explore::{encode_entries, newest_covering, print_more, scan_warnings};
use super::{
    count_up_to, emit, exit_for, is_cursor, print_lines, print_warnings, refuse, refuse_after,
    refuse_input, refuse_unsupported,
};
use crate::context::CliContext;
use crate::interrupt::{Interruptible, exit_after, interruptible};
use crate::output::{
    EXIT, encode_action_plan, encode_action_result, encode_journal_record, encode_raw_path,
};
use crate::text::{duplicate_lines, entry_lines, history_lines, plan_lines, result_lines};

#[derive(Clone, Debug, Default)]
pub struct PlanOptions {
    pub as_json: bool,
    pub finding_id: Option<String>,
    pub path: Option<String>,
    pub operation: Option<String>,
    pub destination: Option<String>,
    pub source: Option<String>,
    pub keep_path: Option<String>,
    pub replace_path: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ApplyOptions {
    pub as_json: bool,
    pub plan_id: String,
    pub confirmed: bool,
    pub acknowledge_permanent: bool,
}

#[derive(Clone, Debug, Default)]
pub struct UndoOptions {
    pub as_json: bool,
    pub action_id: String,
    pub confirmed: bool,
}

#[derive(Clone, Debug, Default)]
pub struct HistoryOptions {
    pub as_json: bool,
    pub cursor: Option<String>,
    pub limit: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct FindOptions {
    pub as_json: bool,
    pub kind: String,
    pub path: Option<String>,
    pub limit: Option<String>,
    pub cursor: Option<String>,
    pub keep: Option<String>,
    pub keep_under: Option<String>,
    pub min_size: Option<String>,
    pub older_than: Option<String>,
}

pub fn run_plan(context: &CliContext, options: &PlanOptions) -> Result<i32> {
    const COMMAND: &str = "clean plan";
    let as_json = options.as_json;
    let input = |message: &str| Ok(refuse_input(context, COMMAND, as_json, message));

    let is_manager = |id: &String| id.starts_with("managers:");
    let named = match options.operation.as_deref() {
        Some("hardlink") => "dedup-hardlink",
        Some(operation) => operation,
        None if options.finding_id.as_ref().is_some_and(is_manager) => "manager",
        None => "trash",
    };
    if named != "empty-trash" && options.finding_id.is_none() && options.path.is_none() {
        return input("'clean plan' needs a FINDING_ID, or --path with a path to review.");
    }
    if options.finding_id.is_some() && options.path.is_some() {
        return input("'clean plan' takes a FINDING_ID or --path, not both.");
    }
    let Some(operation) = ActionOperation::parse(named) else {
        let known: Vec<_> = ActionOperation::ALL.iter().map(|o| o.as_str()).collect();
        let message = format!(
            "'--operation {named}' is declared but not implemented yet. {} work today.",
            known.join(", ")
        );
        let failure = OperationFailure::new(OperationFailureCode::NotImplemented, message);
        return Ok(refuse(
            context,
            COMMAND,
            as_json,
            failure,
            EXIT.operational_error,
        ));
    };
    let source_disposition = match options.source.as_deref() {
        None => None,
        Some(source) => match SourceDisposition::parse(source) {
            Some(disposition) => Some(disposition),
            None => {
                return input(&format!(
                    "'--source' takes 'trash' or 'permanent', not '{source}'."
                ));
            }
        },
    };

    let resolve = |path: &Option<String>| path.as_deref().map(|path| context.resolve_path(path));
    let request = PlanRequest {
        operation,
        finding_id: options.finding_id.clone(),
        path: resolve(&options.path),
        destination: resolve(&options.destination),
        source_disposition,
        keep_path: resolve(&options.keep_path),
        replace_path: resolve(&options.replace_path),
        duplicate: false,
    };
    let Interruptible { value, interrupted } =
        interruptible(context, |cancel| context.actions.plan(&request, cancel))?;
    let plan = match value {
        PlanOutcome::Planned(plan) => plan,
        PlanOutcome::Refused(failure) => {
            return Ok(refuse_after(
                context,
                COMMAND,
                as_json,
                interrupted,
                failure,
            ));
        }
    };

    if as_json {
        let data = json!({ "plan": encode_action_plan(&plan) });
        emit(context, COMMAND, true, EXIT.complete, &[], data);
    } else {
        print_lines(context, plan_lines(&plan, context.settings.units));
    }
    Ok(EXIT.complete)
}

pub fn run_apply(context: &CliContext, options: &ApplyOptions) -> Result<i32> {
    const COMMAND: &str = "clean apply";
    let as_json = options.as_json;
    let request = ApplyRequest {
        plan_id: options.plan_id.clone(),
        confirmed: options.confirmed,
        acknowledge_permanent: options.acknowledge_permanent,
        interactive: context.interactive && !as_json,
    };
    let Interruptible { value, interrupted } =
        interruptible(context, |cancel| context.actions.apply(&request, cancel))?;
    let (plan, result, observed, notes) = match value {
        ApplyOutcome::Applied {
            plan,
            result,
            observed_free_space_change,
            notes,
        } => (plan, result, observed_free_space_change, notes),
        ApplyOutcome::Refused(failure) => {
            return Ok(refuse_after(
                context,
                COMMAND,
                as_json,
                interrupted,
                failure,
            ));
        }
        ApplyOutcome::Unavailable(capability) => {
            let message = format!(
                "Disktop cannot carry this out on this machine: {}",
                capability.explanation
            );
            return Ok(refuse_unsupported(context, COMMAND, as_json, message));
        }
    };

    let complete = result.state == ActionState::Complete;
    let mut warnings = Vec::new();
    if !complete {
        warnings.push(Warning::new(
            "action-incomplete",
            format!(
                "{} item(s) were skipped and {} failed. Run 'disktop history' for the record.",
                result.skipped, result.failed
            ),
        ));
    }
    let exit_code = exit_after(interrupted, exit_for(complete));

    if as_json {
        let data = json!({
            "plan": encode_action_plan(&plan),
            "result": encode_action_result(&result, observed, &notes),
        });
        emit(context, COMMAND, complete, exit_code, &warnings, data);
        return Ok(exit_code);
    }
    print_lines(
        context,
        result_lines(&result, observed, &notes, context.settings.units),
    );
    print_warnings(context, &warnings);
    Ok(exit_code)
}

pub fn run_history(context: &CliContext, options: &HistoryOptions) -> Result<i32> {
    let refuse = |message: &str| Ok(refuse_input(context, "history", options.as_json, message));
    let limit = options
        .limit
        .as_deref()
        .map(|limit| count_up_to(limit, 200));
    if limit == Some(None) {
        return refuse("'--limit' accepts a whole number of records from 1 to 200.");
    }
    let page = match context
        .actions
        .history(options.cursor.as_deref(), limit.flatten())
    {
        Ok(page) => page,
        Err(Error::Invalid(message) | Error::StartupRefused(OperationFailure { message, .. }))
            if options.cursor.is_some() =>
        {
            return refuse(&message);
        }
        Err(error) => return Err(error),
    };

    if options.as_json {
        let mut data = json!({
            "records": page.records.iter().map(encode_journal_record).collect::<Vec<_>>(),
            "reconciled": page.reconciled.to_string(),
        });
        if let Some(cursor) = &page.next_cursor {
            data["nextCursor"] = json!(cursor);
        }
        emit(context, "history", true, EXIT.complete, &[], data);
        return Ok(EXIT.complete);
    }

    print_lines(
        context,
        history_lines(&page.records, context.settings.units),
    );
    if let Some(cursor) = &page.next_cursor {
        context
            .output
            .stdout(&format!("More: disktop history --cursor {cursor}\n"));
    }
    if page.reconciled > 0 {
        context.output.stderr(&format!(
            "{} interrupted action(s) were resolved while reading this history.\n",
            page.reconciled
        ));
    }
    Ok(EXIT.complete)
}

pub fn run_undo(context: &CliContext, options: &UndoOptions) -> Result<i32> {
    const COMMAND: &str = "undo";
    let as_json = options.as_json;
    if !options.confirmed {
        let message = format!(
            "Undoing {} needs --yes. Run 'disktop history' to see what it did.",
            options.action_id
        );
        return Ok(refuse_input(context, COMMAND, as_json, message));
    }
    let Interruptible { value, interrupted } = interruptible(context, |cancel| {
        context.actions.restore(&options.action_id, cancel)
    })?;
    let (record, result, notes) = match value {
        UndoOutcome::Restored {
            record,
            result,
            notes,
        } => (record, result, notes),
        UndoOutcome::Refused(failure) => {
            return Ok(refuse_after(
                context,
                COMMAND,
                as_json,
                interrupted,
                failure,
            ));
        }
        UndoOutcome::Unavailable(capability) => {
            let message = format!(
                "Disktop cannot change files on this machine: {}",
                capability.explanation
            );
            return Ok(refuse_unsupported(context, COMMAND, as_json, message));
        }
    };

    let complete = result.state == ActionState::Complete;
    let exit_code = exit_after(interrupted, exit_for(complete));
    let mut warnings = Vec::new();
    if !complete {
        warnings.push(Warning::new(
            "undo-incomplete",
            format!(
                "{} item(s) could not come back, usually because something else is at their original path now.",
                result.skipped
            ),
        ));
    }

    if as_json {
        let data = json!({
            "record": encode_journal_record(&record),
            "result": encode_action_result(&result, None, &notes),
        });
        emit(context, COMMAND, complete, exit_code, &warnings, data);
        return Ok(exit_code);
    }
    print_lines(
        context,
        result_lines(&result, None, &notes, context.settings.units),
    );
    print_warnings(context, &warnings);
    Ok(exit_code)
}

pub fn run_find(context: &CliContext, options: &FindOptions) -> Result<i32> {
    let as_json = options.as_json;
    let refuse = |message: String| Ok(refuse_input(context, "find", as_json, message));

    let Some(kind) = FindKind::parse(&options.kind) else {
        let known: Vec<_> = FindKind::ALL.iter().map(|kind| kind.as_str()).collect();
        return refuse(format!(
            "'find' takes one of {}, not '{}'.",
            known.join(", "),
            options.kind
        ));
    };
    let limit = options
        .limit
        .as_deref()
        .map(|limit| count_up_to(limit, 1000));
    if limit == Some(None) {
        return refuse("'--limit' accepts a whole number of entries from 1 to 1000.".to_owned());
    }
    if let Some(cursor) = options.cursor.as_deref() {
        if kind == FindKind::Duplicates {
            return refuse(
                "'find duplicates' lists groups in one answer and takes no --cursor; raise --limit to see more."
                    .to_owned(),
            );
        }
        if !is_cursor(cursor) {
            return refuse(
                "'--cursor' takes a cursor Disktop printed. Run the command without it to start again."
                    .to_owned(),
            );
        }
    }

    let wanted = context.resolve_path(options.path.as_deref().unwrap_or("."));
    let shown = wanted.display();
    let Some(scan) = newest_covering(context, &wanted)? else {
        return refuse(format!(
            "No stored scan covers {shown}. Run 'disktop scan {shown}' first."
        ));
    };
    let rule = match options.keep.as_deref() {
        None => KeepRule::Oldest,
        Some(keep) => match KeepRule::parse(keep) {
            Some(rule) => rule,
            None => {
                let known: Vec<_> = KeepRule::ALL.iter().map(|rule| rule.as_str()).collect();
                return refuse(format!(
                    "'--keep' takes one of {}, not '{keep}'.",
                    known.join(", ")
                ));
            }
        },
    };
    let minimum_bytes = options.min_size.as_deref().map(parse_size);
    if minimum_bytes == Some(None) {
        return refuse("'--min-size' accepts a size such as 1MiB or 4096.".to_owned());
    }
    let stale_before = if kind == FindKind::Stale {
        let days = match options.older_than.as_deref() {
            None => Some(context.storage.find.stale_after_days),
            Some(days) => count_up_to(days, 9999).and_then(|days| u32::try_from(days).ok()),
        };
        let Some(days) = days else {
            return refuse(
                "'--older-than' accepts a whole number of days from 1 to 9999.".to_owned(),
            );
        };
        Some(stale_before_nanoseconds(context.now(), days)?)
    } else {
        None
    };

    let request = FindRequest {
        kind,
        scan_id: scan.scan_id.clone(),
        path: wanted,
        limit: limit.flatten(),
        cursor: options.cursor.clone(),
        rule: Some(rule),
        keep_under: options
            .keep_under
            .as_deref()
            .map(|path| context.resolve_path(path)),
        minimum_bytes: minimum_bytes.flatten(),
        stale_before_nanoseconds: stale_before,
    };
    let found = interruptible(context, |cancel| context.actions.find(&request, cancel));
    let Interruptible { value, interrupted } = match found {
        Err(Error::Invalid(message)) if options.cursor.is_some() => return refuse(message),
        found => found?,
    };
    match value {
        FindOutcome::Refused(failure) => {
            Ok(refuse_after(context, "find", as_json, interrupted, failure))
        }
        FindOutcome::Unavailable(capability) => {
            let message = format!(
                "Disktop cannot read the index on this machine: {}",
                capability.explanation
            );
            Ok(refuse_unsupported(context, "find", as_json, message))
        }
        FindOutcome::Duplicates(result) => Ok(render_duplicates(
            context,
            as_json,
            &scan,
            result,
            interrupted,
        )),
        FindOutcome::Stale {
            entries,
            next_cursor,
            basis,
        } => {
            let page = FoundPage {
                kind,
                entries,
                next_cursor,
                basis: Some(basis),
            };
            Ok(render_entries(context, as_json, &scan, &page, interrupted))
        }
        FindOutcome::Found {
            entries,
            next_cursor,
        } => {
            let page = FoundPage {
                kind,
                entries,
                next_cursor,
                basis: None,
            };
            Ok(render_entries(context, as_json, &scan, &page, interrupted))
        }
    }
}

struct FoundPage {
    kind: FindKind,
    entries: Vec<IndexedEntry>,
    next_cursor: Option<String>,
    basis: Option<StalenessBasis>,
}

fn render_entries(
    context: &CliContext,
    as_json: bool,
    scan: &SnapshotSummary,
    page: &FoundPage,
    interrupted: bool,
) -> i32 {
    let complete = scan.completeness.complete;
    let exit_code = exit_after(interrupted, exit_for(complete));
    let warnings = scan_warnings(scan);

    if as_json {
        let mut data = json!({
            "kind": page.kind.as_str(),
            "scanId": scan.scan_id,
            "entries": encode_entries(&page.entries),
        });
        if let Some(cursor) = &page.next_cursor {
            data["nextCursor"] = json!(cursor);
        }
        if let Some(basis) = &page.basis {
            data["basis"] = json!({
                "field": basis.field,
                "confidence": basis.confidence.as_str(),
                "label": basis.label,
            });
        }
        emit(context, "find", complete, exit_code, &warnings, data);
        return exit_code;
    }

    if let Some(basis) = &page.basis {
        context
            .output
            .stdout(&format!("These files were {}\n", basis.label));
    }
    let units = context.settings.units;
    print_lines(
        context,
        entry_lines(&page.entries, units, Accounting::Allocated, None),
    );
    print_more(context, page.next_cursor.as_deref());
    print_warnings(context, &warnings);
    exit_code
}

fn render_duplicates(
    context: &CliContext,
    as_json: bool,
    scan: &SnapshotSummary,
    result: DuplicateOutcome,
    interrupted: bool,
) -> i32 {
    let (groups, reclaimable_bytes, searched, warnings, candidates_read, files_hashed) =
        match result {
            DuplicateOutcome::Found {
                groups,
                reclaimable_bytes,
                complete,
                warnings,
                candidates_read,
                files_hashed,
            } => (
                groups,
                reclaimable_bytes,
                complete,
                warnings,
                candidates_read,
                files_hashed,
            ),
            DuplicateOutcome::Refused(failure) => {
                return refuse_after(context, "find", as_json, interrupted, failure);
            }
            DuplicateOutcome::Unavailable(capability) => {
                let message = format!(
                    "Disktop cannot search for duplicates on this machine: {}",
                    capability.explanation
                );
                return refuse_unsupported(context, "find", as_json, message);
            }
        };
    let complete = scan.completeness.complete && searched;
    let exit_code = exit_after(interrupted, exit_for(complete));
    let mut all_warnings = scan_warnings(scan);
    all_warnings.extend(warnings);

    if as_json {
        let data = json!({
            "kind": "duplicates",
            "scanId": scan.scan_id,
            "groups": groups.iter().map(encode_group).collect::<Vec<_>>(),
            "reclaimableBytes": reclaimable_bytes.to_string(),
            "candidatesRead": candidates_read.to_string(),
            "filesHashed": files_hashed.to_string(),
        });
        emit(context, "find", complete, exit_code, &all_warnings, data);
        return exit_code;
    }
    print_lines(
        context,
        duplicate_lines(&groups, reclaimable_bytes, context.settings.units),
    );
    print_warnings(context, &all_warnings);
    exit_code
}

fn encode_group(decided: &DecidedGroup) -> Value {
    let group = &decided.group;
    let files: Vec<_> = group
        .files
        .iter()
        .map(|file| {
            json!({
                "path": encode_raw_path(&file.path),
                "device": file.device.to_string(),
                "inode": file.inode.to_string(),
                "apparentBytes": file.apparent_bytes.to_string(),
                "modifiedNanoseconds": file.modified_nanoseconds.to_string(),
                "ownerId": file.owner_id.to_string(),
                "groupId": file.group_id.to_string(),
                "permissions": file.permissions,
            })
        })
        .collect();
    let decision = match &decided.decision {
        KeepDecision::Decided {
            kept,
            basis,
            arbitrary,
            ..
        } => json!({
            "kind": "decided",
            "keep": encode_raw_path(&kept.path),
            "basis": basis,
            "arbitrary": arbitrary,
        }),
        KeepDecision::Undecidable { reason } => json!({ "kind": "undecidable", "reason": reason }),
    };
    json!({
        "apparentBytes": group.apparent_bytes.to_string(),
        "digest": group.digest,
        "reclaimableBytes": decided.reclaimable_bytes.to_string(),
        "files": files,
        "decision": decision,
    })
}

#[cfg(test)]
mod tests {
    use disktop_core::domain::actions::{
        ActionPermission, ActionPlan, ActionResult, EntryFingerprint, PlannedEntry, Reversibility,
        SubtreeManifest,
    };
    use disktop_core::domain::models::{CapabilityStatus, EntryKind};
    use disktop_core::domain::staleness::staleness_basis;
    use disktop_core::ports::actions::{
        ItemOutcome, JournalItem, JournalPage, JournalRecord, JournalState,
    };

    use super::*;
    use crate::commands::testing::{Fake, Ran, capability, entry, failure, path};

    const PLAN_ID: &str = "plan-20260929T081504117Z-0a1b2c3d";
    const ACTION_ID: &str = "act-1759305679004-9f2c1ab07d4e5610";
    const FINDING_ID: &str = "cache.language:cargo-registry";
    const BYTES: u64 = 7_314_112_512;

    fn plan() -> ActionPlan {
        ActionPlan {
            id: PLAN_ID.into(),
            operation: ActionOperation::Trash,
            created_at: "2026-09-29T08:15:04.117Z".into(),
            expires_at: "2026-09-29T09:15:04.117Z".into(),
            provider_id: "cache.language".into(),
            finding_id: Some(FINDING_ID.into()),
            scope_summary: "1 directory".into(),
            reversibility: Reversibility::UndoFromTrash,
            permission: ActionPermission::User,
            exact_item_count: Some(1),
            selected_bytes: Some(BYTES),
            entries: Some(vec![PlannedEntry {
                path: path("/home/example/.cargo/registry"),
                expected: EntryFingerprint {
                    device: 2049,
                    inode: 1_442_113,
                    mount_id: "29".into(),
                    kind: EntryKind::Directory,
                    apparent_bytes: 4096,
                    modified_nanoseconds: 1_759_190_400_123_456_789,
                },
                subtree: Some(SubtreeManifest {
                    entries: 1284,
                    digest: "5f2c".into(),
                }),
                reviewed_bytes: BYTES,
            }]),
            manager_scope: None,
            manager: None,
            regeneration_cost: None,
            destination: None,
            source_disposition: None,
            keep_path: None,
            rule_hash: None,
            warnings: Vec::new(),
        }
    }

    fn result(state: ActionState) -> ActionResult {
        let done = u64::from(state == ActionState::Complete);
        ActionResult {
            plan_id: PLAN_ID.into(),
            completed: done,
            skipped: 1 - done,
            failed: 0,
            selected_bytes: Some(BYTES),
            bytes_moved_to_trash: BYTES * done,
            free_bytes_before: Some(450_000_000_000),
            free_bytes_after: Some(450_000_000_000),
            state,
            journal_id: ACTION_ID.into(),
            undo_available: true,
            verification: Vec::new(),
        }
    }

    fn record() -> JournalRecord {
        JournalRecord {
            id: ACTION_ID.into(),
            plan_id: PLAN_ID.into(),
            operation: "trash".into(),
            started_at: "2026-09-29T08:15:04.117Z".into(),
            finished_at: Some("2026-09-29T08:15:04.331Z".into()),
            state: JournalState::Complete,
            completed: 1,
            skipped: 0,
            failed: 0,
            selected_bytes: Some(BYTES),
            bytes_moved_to_trash: BYTES,
            free_bytes_before: None,
            free_bytes_after: None,
            items: vec![JournalItem {
                path: path("/home/example/.cargo/registry"),
                destination: None,
                outcome: ItemOutcome::Completed,
                message: None,
                bytes: BYTES,
            }],
            items_omitted: None,
            manager: None,
        }
    }

    fn applied(state: ActionState) -> ApplyOutcome {
        ApplyOutcome::Applied {
            plan: plan(),
            result: result(state),
            observed_free_space_change: Some(0),
            notes: vec!["A Trash move usually frees nothing.".into()],
        }
    }

    fn restored(state: ActionState) -> UndoOutcome {
        UndoOutcome::Restored {
            record: record(),
            result: result(state),
            notes: Vec::new(),
        }
    }

    fn found(next_cursor: Option<&str>) -> FindOutcome {
        let mut empty = entry("41", "/home/example/projects/empty");
        empty.child_entries = Some(0);
        FindOutcome::Found {
            entries: vec![empty],
            next_cursor: next_cursor.map(str::to_owned),
        }
    }

    fn duplicates(complete: bool) -> FindOutcome {
        let missed = Warning::new("incomplete-search", "The search was cancelled.");
        FindOutcome::Duplicates(DuplicateOutcome::Found {
            groups: Vec::new(),
            reclaimable_bytes: 0,
            complete,
            warnings: if complete { Vec::new() } else { vec![missed] },
            candidates_read: 0,
            files_hashed: 0,
        })
    }

    fn fake() -> Fake {
        let fake = Fake::new();
        let actions = &fake.actions;
        *actions.plan.lock().unwrap() = Box::new(|()| Ok(PlanOutcome::Planned(plan())));
        *actions.apply.lock().unwrap() = Box::new(|()| Ok(applied(ActionState::Complete)));
        *actions.restore.lock().unwrap() = Box::new(|()| Ok(restored(ActionState::Complete)));
        *actions.find.lock().unwrap() = Box::new(|()| Ok(found(None)));
        history_page(&fake, None);
        fake
    }

    fn history_page(fake: &Fake, next_cursor: Option<&'static str>) {
        *fake.actions.history.lock().unwrap() = Box::new(move |()| {
            Ok(JournalPage {
                records: vec![record()],
                next_cursor: next_cursor.map(str::to_owned),
                reconciled: 0,
            })
        });
    }

    fn apply(fake: &Fake, extra: &[&str]) -> Ran {
        fake.run(&[&["clean", "apply", PLAN_ID, "--yes"], extra].concat())
    }

    #[test]
    fn planning_a_finding_writes_a_plan_envelope() {
        let fake = fake();
        let ran = fake.run(&[
            "clean",
            "plan",
            FINDING_ID,
            "--operation",
            "trash",
            "--json",
        ]);
        assert_eq!(ran.status, 0);
        let envelope = ran.envelope();
        assert_eq!(envelope["command"], "clean plan");
        let written = &envelope["data"]["plan"];
        assert_eq!(written["id"], PLAN_ID);
        assert_eq!(written["operation"], "trash");
        assert_eq!(written["reversibility"], "undo-from-trash");
        assert_eq!(written["selectedBytes"], "7314112512");
        assert_eq!(written["entries"][0]["reviewedBytes"], "7314112512");
        let asked = fake.actions.calls.lock().unwrap().plan.clone().unwrap();
        assert_eq!(asked.operation, ActionOperation::Trash);
        assert_eq!(asked.finding_id.as_deref(), Some(FINDING_ID));
        assert_eq!(asked.path, None);
    }

    #[test]
    fn the_operation_is_named_or_follows_from_the_finding() {
        for (args, expected) in [
            (&["managers:apt.clean"][..], ActionOperation::Manager),
            (&["--path", "/a"], ActionOperation::Trash),
            (&["--operation", "empty-trash"], ActionOperation::EmptyTrash),
            (
                &[
                    "--path",
                    "/a",
                    "--operation",
                    "hardlink",
                    "--keep-path",
                    "/b",
                ],
                ActionOperation::DedupHardlink,
            ),
        ] {
            let fake = fake();
            assert_eq!(fake.run(&[&["clean", "plan"], args].concat()).status, 0);
            let asked = fake.actions.calls.lock().unwrap().plan.clone().unwrap();
            assert_eq!(asked.operation, expected);
        }
    }

    #[test]
    fn a_plan_needs_exactly_one_subject_and_passes_refusals_on() {
        for args in [&[][..], &[FINDING_ID, "--path", "/a"]] {
            let fake = fake();
            let ran = fake.run(&[&["clean", "plan", "--json"], args].concat());
            assert_eq!((ran.status, ran.error().0.as_str()), (2, "invalid-input"));
            assert!(fake.actions.calls.lock().unwrap().plan.is_none());
        }
        let fake = fake();
        *fake.actions.plan.lock().unwrap() = Box::new(|()| {
            let refusal = failure(OperationFailureCode::ProtectedPath, "/etc is protected.");
            Ok(PlanOutcome::Refused(refusal))
        });
        let ran = fake.run(&["clean", "plan", "--path", "/etc/passwd", "--json"]);
        assert_eq!((ran.status, ran.error().0.as_str()), (2, "protected-path"));
    }

    #[test]
    fn confirmation_and_acknowledgement_reach_the_only_judge_of_them() {
        for (args, confirmed, acknowledged) in [
            (&[][..], false, false),
            (&["--yes"], true, false),
            (&["--yes", "--permanent"], true, true),
        ] {
            let fake = fake();
            *fake.actions.apply.lock().unwrap() = Box::new(|()| {
                let refusal = failure(OperationFailureCode::InvalidPlan, "Not like that.");
                Ok(ApplyOutcome::Refused(refusal))
            });
            let ran = fake.run(&[&["clean", "apply", PLAN_ID, "--json"], args].concat());
            assert_eq!((ran.status, ran.error().0.as_str()), (2, "invalid-plan"));
            let asked = fake.actions.calls.lock().unwrap().apply.clone().unwrap();
            assert_eq!(asked.plan_id, PLAN_ID);
            assert_eq!(asked.confirmed, confirmed);
            assert_eq!(asked.acknowledge_permanent, acknowledged);
        }
    }

    #[test]
    fn an_apply_reports_its_three_numbers_apart() {
        let ran = apply(&fake(), &["--json"]);
        assert_eq!(ran.status, 0);
        let envelope = ran.envelope();
        assert_eq!(envelope["command"], "clean apply");
        let done = &envelope["data"]["result"];
        assert_eq!(done["selectedBytes"], "7314112512");
        assert_eq!(done["bytesMovedToTrash"], "7314112512");
        assert_eq!(done["observedFreeSpaceChange"], "0");
        assert_eq!(done["journalId"], ACTION_ID);
    }

    #[test]
    fn a_partial_apply_exits_3_and_says_what_it_could_not_do() {
        let fake = fake();
        *fake.actions.apply.lock().unwrap() = Box::new(|()| Ok(applied(ActionState::Partial)));
        let ran = apply(&fake, &["--json"]);
        assert_eq!(ran.status, 3);
        assert_eq!(ran.envelope()["status"], "incomplete");
        assert_eq!(ran.warning_codes(), ["action-incomplete"]);
    }

    #[test]
    fn a_password_prompt_is_possible_only_on_a_terminal_without_json() {
        for (terminal, args, expected) in [
            (true, &[][..], true),
            (true, &["--json"], false),
            (false, &[], false),
        ] {
            let mut fake = fake();
            fake.context.interactive = terminal;
            apply(&fake, args);
            let asked = fake.actions.calls.lock().unwrap().apply.clone().unwrap();
            assert_eq!(asked.interactive, expected);
        }
    }

    #[test]
    fn an_action_this_machine_cannot_carry_out_says_why() {
        let fake = fake();
        *fake.actions.apply.lock().unwrap() = Box::new(|()| {
            Ok(ApplyOutcome::Unavailable(capability(
                CapabilityStatus::MissingTool,
                "Disktop has no apt adapter on this machine.",
            )))
        });
        let ran = apply(&fake, &["--json"]);
        let (code, message) = ran.error();
        assert_eq!((ran.status, code.as_str()), (2, "unsupported"));
        assert!(message.contains("no apt adapter") && !message.contains("change files"));
    }

    #[test]
    fn history_lists_records_and_reaches_the_page_a_cursor_names() {
        let fake = fake();
        history_page(&fake, Some("c0ffee"));
        let ran = fake.run(&["history", "--cursor", "abc123", "--limit", "5", "--json"]);
        assert_eq!(ran.status, 0);
        let data = &ran.envelope()["data"];
        assert_eq!(data["records"][0]["bytesMovedToTrash"], "7314112512");
        assert_eq!(data["records"][0]["items"][0]["outcome"], "completed");
        assert_eq!(data["reconciled"], "0");
        assert_eq!(data["nextCursor"], "c0ffee");
        assert_eq!(
            fake.actions.calls.lock().unwrap().history,
            Some((Some("abc123".into()), Some(5)))
        );
        let text = fake.run(&["history"]);
        assert!(text.out.contains("disktop history --cursor c0ffee"));
    }

    #[test]
    fn a_bad_history_limit_or_cursor_is_an_input_error() {
        let fake = fake();
        for limit in ["0", "201", "ten"] {
            let ran = fake.run(&["history", "--limit", limit, "--json"]);
            assert_eq!((ran.status, ran.error().0.as_str()), (2, "invalid-input"));
        }
        *fake.actions.history.lock().unwrap() =
            Box::new(|()| Err(Error::Invalid("That cursor was not issued here.".into())));
        let ran = fake.run(&["history", "--cursor", "zz", "--json"]);
        assert_eq!((ran.status, ran.error().0.as_str()), (2, "invalid-input"));
        assert_eq!(ran.envelope()["command"], "history");
        assert!(fake.try_run(&["history"]).is_err());
    }

    #[test]
    fn undo_needs_yes_and_reports_what_came_back() {
        let fake = fake();
        let ran = fake.run(&["undo", ACTION_ID, "--json"]);
        assert_eq!((ran.status, ran.error().0.as_str()), (2, "invalid-input"));
        assert!(fake.actions.calls.lock().unwrap().restore.is_none());

        let ran = fake.run(&["undo", ACTION_ID, "--yes", "--json"]);
        assert_eq!(ran.status, 0);
        assert_eq!(ran.envelope()["data"]["result"]["completed"], "1");
        let asked = fake.actions.calls.lock().unwrap().restore.clone();
        assert_eq!(asked.as_deref(), Some(ACTION_ID));
    }

    #[test]
    fn find_empty_answers_from_the_stored_scan() {
        let fake = fake();
        let ran = fake.run(&["find", "empty", "--json"]);
        assert_eq!(ran.status, 0);
        let envelope = ran.envelope();
        assert_eq!(envelope["command"], "find");
        assert_eq!(envelope["data"]["kind"], "empty");
        assert_eq!(envelope["data"]["entries"][0]["childEntries"], "0");
        let asked = fake.actions.calls.lock().unwrap().find.clone().unwrap();
        assert_eq!(asked.kind, FindKind::Empty);
        assert_eq!(asked.path, path("/home/example/projects"));
    }

    #[test]
    fn find_stale_carries_its_basis() {
        let fake = fake();
        *fake.actions.find.lock().unwrap() = Box::new(|()| {
            Ok(FindOutcome::Stale {
                entries: Vec::new(),
                next_cursor: None,
                basis: staleness_basis(None),
            })
        });
        let ran = fake.run(&["find", "stale", "--json"]);
        let basis = &ran.envelope()["data"]["basis"];
        assert_eq!(basis["field"], "modified");
        assert_eq!(basis["confidence"], "unknown");
        assert!(
            fake.run(&["find", "stale"])
                .out
                .starts_with("These files were not modified")
        );
    }

    #[test]
    fn a_search_the_service_refuses_or_cannot_run_is_an_error() {
        let fake = fake();
        *fake.actions.find.lock().unwrap() = Box::new(|()| {
            let refusal = failure(OperationFailureCode::InvalidInput, "Scan again.");
            Ok(FindOutcome::Refused(refusal))
        });
        let ran = fake.run(&["find", "empty", "--json"]);
        assert_eq!(ran.status, 2);
        assert_eq!(ran.error(), ("invalid-input".into(), "Scan again.".into()));

        *fake.actions.find.lock().unwrap() = Box::new(|()| {
            Ok(FindOutcome::Unavailable(capability(
                CapabilityStatus::UnsupportedKernel,
                "openat2 is unavailable.",
            )))
        });
        let ran = fake.run(&["find", "empty", "--json"]);
        let (code, message) = ran.error();
        assert_eq!((ran.status, code.as_str()), (2, "unsupported"));
        assert!(message.contains("openat2"));
    }

    #[test]
    fn a_cut_find_listing_says_so_and_its_cursor_continues_it() {
        let fake = fake();
        *fake.actions.find.lock().unwrap() = Box::new(|()| Ok(found(Some("c0ffee"))));
        let ran = fake.run(&["find", "empty"]);
        assert_eq!(ran.status, 0);
        assert!(
            ran.err
                .contains("More entries remain. Continue with --cursor c0ffee")
        );
        fake.run(&["find", "empty", "--cursor", "c0ffee"]);
        let asked = fake.actions.calls.lock().unwrap().find.clone().unwrap();
        assert_eq!(asked.cursor.as_deref(), Some("c0ffee"));
    }

    #[test]
    fn find_refuses_values_it_cannot_use() {
        for args in [
            &["enormous"][..],
            &["x\u{1b}]0;owned\u{7}"],
            &["empty", "--limit", "5000"],
            &["empty", "--cursor", "not a cursor!"],
            &["duplicates", "--cursor", "c0ffee"],
            &["duplicates", "--min-size", "big"],
            &["stale", "--older-than", "0"],
            &["stale", "--older-than", "10000"],
            &["empty", "--path", "/var/log"],
        ] {
            let fake = fake();
            let ran = fake.run(&[&["find"], args].concat());
            assert_eq!((ran.status, ran.out.as_str()), (2, ""), "{args:?}");
            assert!(!ran.err.contains(['\u{1b}', '\u{7}']));
            assert!(fake.actions.calls.lock().unwrap().find.is_none());
        }
    }

    #[test]
    fn ctrl_c_reports_a_partial_answer_in_full_and_exits_130() {
        let fake = fake();
        *fake.actions.interrupt_with.lock().unwrap() = Some(fake.signals.clone());
        assert_eq!(apply(&fake, &["--json"]).status, 0);
        assert_eq!(fake.run(&["undo", ACTION_ID, "--yes", "--json"]).status, 0);

        *fake.actions.apply.lock().unwrap() = Box::new(|()| Ok(applied(ActionState::Partial)));
        *fake.actions.restore.lock().unwrap() = Box::new(|()| Ok(restored(ActionState::Partial)));
        *fake.actions.find.lock().unwrap() = Box::new(|()| Ok(duplicates(false)));
        let ran = apply(&fake, &["--json"]);
        assert_eq!(ran.status, 130);
        assert_eq!(ran.envelope()["data"]["result"]["journalId"], ACTION_ID);
        for args in [
            &["undo", ACTION_ID, "--yes", "--json"][..],
            &["find", "duplicates", "--json"],
        ] {
            let ran = fake.run(args);
            assert_eq!(ran.status, 130);
            assert_eq!(ran.envelope()["status"], "incomplete");
        }
        *fake.actions.find.lock().unwrap() = Box::new(|()| Ok(duplicates(true)));
        assert_eq!(fake.run(&["find", "duplicates", "--json"]).status, 0);
    }

    #[test]
    fn a_refusal_or_failure_after_ctrl_c_is_a_cancellation() {
        let fake = fake();
        *fake.actions.interrupt_with.lock().unwrap() = Some(fake.signals.clone());
        *fake.actions.plan.lock().unwrap() = Box::new(|()| {
            let refusal = failure(
                OperationFailureCode::InvalidInput,
                "No finding with that ID.",
            );
            Ok(PlanOutcome::Refused(refusal))
        });
        let ran = fake.run(&["clean", "plan", FINDING_ID, "--json"]);
        let (code, message) = ran.error();
        assert_eq!((ran.status, code.as_str()), (130, "cancelled"));
        assert!(message.contains("No finding with that ID"));

        *fake.actions.apply.lock().unwrap() =
            Box::new(|()| Err(Error::Internal("The engine was terminated.".into())));
        let failed = fake.try_run(&["clean", "apply", PLAN_ID, "--yes"]).err();
        let Some(Error::StartupRefused(failure)) = failed else {
            panic!("{failed:?}");
        };
        assert_eq!(failure.code, OperationFailureCode::Cancelled);
    }
}
