use disktop_app::duplicates::DecidedGroup;
use disktop_app::explore::{OwnerShare, unentered_reason};
use disktop_app::footprint::{FootprintSummary, ProviderReport};
use disktop_app::scan::ScanSummary;
use disktop_app::snapshots::SnapshotDiff;
use disktop_core::domain::actions::{
    ActionOperation, ActionPlan, ActionResult, Reversibility, SourceDisposition,
    VerificationOutcome,
};
use disktop_core::domain::duplicates::KeepDecision;
use disktop_core::domain::findings::FindingConfidence;
use disktop_core::domain::managers::{
    ManagerCount, ManagerPrivilege, ManagerScope, describe_command,
};
use disktop_core::domain::models::{
    Alert, Bytes, EntryKind, Filesystem, IndexedEntry, RawPath, StorageDevice, StorageVolume,
    VolumeState, Warning,
};
use disktop_core::domain::paths::sanitize_text;
pub use disktop_core::domain::sizes::Units;
use disktop_core::domain::sizes::{format_bytes, used_percent_of_inodes, used_percent_of_space};
use disktop_core::ports::actions::{ItemOutcome, JournalRecord};
use disktop_core::ports::scan::{Accounting, TypeTotal};
use disktop_core::ports::snapshots::SnapshotSummary;
use std::cmp::Ordering;

fn width<'a>(minimum: usize, cells: impl Iterator<Item = &'a String>) -> usize {
    cells
        .map(|cell| cell.chars().count())
        .fold(minimum, usize::max)
}

fn join_paths(paths: &[RawPath]) -> String {
    paths
        .iter()
        .map(RawPath::display)
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn filesystem_lines(filesystems: &[Filesystem], units: Units) -> Vec<String> {
    if filesystems.is_empty() {
        return vec!["No filesystems could be inspected.".into()];
    }
    let mounts: Vec<_> = filesystems
        .iter()
        .map(|filesystem| join_paths(&filesystem.mounts))
        .collect();
    let mount_width = width(11, mounts.iter());
    let type_width = width(4, filesystems.iter().map(|filesystem| &filesystem.r#type));
    let row = |mount: &str, kind: &str, size: &str, available: &str, used: &str, inodes: &str| {
        format!(
            "{mount:<mount_width$}  {kind:<type_width$}  {size:>10}  {available:>10}  {used:>5}  {inodes:>6}"
        )
    };
    let mut lines = vec![row("Mount", "Type", "Size", "Available", "Used", "Inodes")];
    lines.extend(filesystems.iter().zip(&mounts).map(|(filesystem, mount)| {
        let used = used_percent_of_space(
            filesystem.total_bytes,
            filesystem.free_bytes,
            filesystem.available_bytes,
        );
        let inodes = match (filesystem.total_inodes, filesystem.free_inodes) {
            (Some(total), Some(free)) => format!("{}%", used_percent_of_inodes(total, free)),
            _ => "-".into(),
        };
        row(
            mount,
            &filesystem.r#type,
            &format_bytes(filesystem.total_bytes, units),
            &format_bytes(filesystem.available_bytes, units),
            &format!("{used}%"),
            &inodes,
        )
    }));
    lines
}

pub fn device_lines(devices: &[StorageDevice], units: Units) -> Vec<String> {
    if devices.is_empty() {
        return vec!["No block devices could be inspected.".into()];
    }
    let name_width = width(6, devices.iter().map(|device| &device.name));
    let row = |name: &str, kind: &str, size: &str, parts: &str, detail: &str| {
        format!("{name:<name_width$}  {kind:<7}  {size:>10}  {parts:>5}  {detail}")
    };
    let mut lines = vec![row("Device", "Kind", "Size", "Parts", "Detail")];
    lines.extend(devices.iter().map(|device| {
        let detail: Vec<_> = [
            device.transport.as_deref(),
            device.model.as_deref(),
            device.removable.then_some("removable"),
        ]
        .into_iter()
        .flatten()
        .collect();
        row(
            &device.name,
            device.kind.as_str(),
            &format_bytes(device.size_bytes, units),
            &device.partitions.len().to_string(),
            &detail.join(" "),
        )
    }));
    lines
}

pub fn volume_lines(volumes: &[StorageVolume], units: Units) -> Vec<String> {
    let name_width = width(6, volumes.iter().map(|volume| &volume.device_path));
    let type_width = volumes
        .iter()
        .map(|volume| volume.filesystem_type.as_deref().unwrap_or("unknown"))
        .map(|kind| kind.chars().count())
        .fold(4, usize::max);
    let row = |name: &str, kind: &str, size: &str, state: &str, detail: &str| {
        format!("{name:<name_width$}  {kind:<type_width$}  {size:>10}  {state:<11}  {detail}")
            .trim_end()
            .to_owned()
    };
    let mut lines = vec![row("Volume", "Type", "Size", "State", "Mounts / label")];
    lines.extend(volumes.iter().map(|volume| {
        let mut detail: Vec<_> = volume.mounts.iter().map(RawPath::display).collect();
        detail.extend(volume.label.clone());
        row(
            &volume.device_path,
            volume.filesystem_type.as_deref().unwrap_or("unknown"),
            &format_bytes(volume.size_bytes, units),
            match volume.state {
                VolumeState::Unmounted => "not mounted",
                state => state.as_str(),
            },
            &detail.join(" "),
        )
    }));
    lines.push("Usage is unknown without a readable mount. An unknown signature does not mean the volume is empty.".into());
    lines
}

pub fn alert_lines(alerts: &[Alert]) -> Vec<String> {
    alerts
        .iter()
        .map(|alert| format!("[{}] {}", alert.kind.as_str(), alert.message))
        .collect()
}

const WARNINGS_LISTED_PER_CODE: usize = 3;

pub fn warning_lines(warnings: &[Warning]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for warning in warnings {
        let position = counts
            .iter()
            .position(|(code, _)| *code == warning.code)
            .unwrap_or_else(|| {
                counts.push((&warning.code, 0));
                counts.len() - 1
            });
        let count = &mut counts[position].1;
        *count += 1;
        if *count <= WARNINGS_LISTED_PER_CODE {
            let place = warning
                .path
                .as_ref()
                .map(|path| format!("{}: ", path.display()))
                .unwrap_or_default();
            lines.push(format!(
                "warning: {}: {place}{}",
                warning.code,
                sanitize_text(&warning.message)
            ));
        }
    }
    for (code, count) in counts {
        if count > WARNINGS_LISTED_PER_CODE {
            lines.push(format!(
                "warning: {code}: {} more like this (--json lists every one)",
                count - WARNINGS_LISTED_PER_CODE
            ));
        }
    }
    lines
}

pub fn scan_lines(summary: &ScanSummary, snapshot_id: &str, units: Units) -> Vec<String> {
    let totals = &summary.totals;
    let completeness = &summary.completeness;
    let mut lines = vec![
        format!("Scanned {}", join_paths(&summary.roots)),
        format!("  entries          {}", completeness.scanned_entries),
        format!(
            "  allocated        {}",
            format_bytes(totals.allocated_bytes, units)
        ),
        format!(
            "  apparent         {}",
            format_bytes(totals.apparent_bytes, units)
        ),
    ];
    if totals.shared_bytes > 0 {
        lines.push(format!(
            "  shared hardlinks {} (counted once, under the first path seen)",
            format_bytes(totals.shared_bytes, units)
        ));
    }
    if completeness.inaccessible_directories > 0 {
        lines.push(format!(
            "  unreadable dirs  {}",
            completeness.inaccessible_directories
        ));
    }
    lines.extend([
        format!("  accounting       {}", summary.accounting.as_str()),
        if completeness.complete {
            "  result           complete".into()
        } else {
            "  result           incomplete, see the warnings below".into()
        },
        format!("  snapshot         {snapshot_id}"),
    ]);
    lines
}

pub struct UnenteredContext {
    pub excluded_mounts: Vec<RawPath>,
}

pub fn entry_lines(
    entries: &[IndexedEntry],
    units: Units,
    accounting: Accounting,
    unentered: Option<&UnenteredContext>,
) -> Vec<String> {
    if entries.is_empty() {
        return vec!["No entries matched.".into()];
    }
    let rows: Vec<_> = entries
        .iter()
        .map(|entry| {
            let unknown =
                unentered.and_then(|context| unentered_reason(entry, &context.excluded_mounts));
            if let Some(reason) = unknown {
                return ("?".to_owned(), entry, format!(" ({reason})"));
            }
            let bytes = match accounting {
                Accounting::Apparent => entry.apparent_bytes,
                Accounting::Allocated => entry.allocated_bytes,
            };
            let note = if entry.shared {
                " (shared hardlink)".to_owned()
            } else {
                String::new()
            };
            (format_bytes(bytes, units), entry, note)
        })
        .collect();
    let size_width = width(9, rows.iter().map(|(size, ..)| size));

    let mut lines = vec![format!(
        "{:>size_width$}  Kind  Path",
        format!("Size ({})", accounting.as_str())
    )];
    lines.extend(rows.iter().map(|(size, entry, note)| {
        let kind = match entry.kind {
            EntryKind::Directory => "dir",
            EntryKind::Symlink => "link",
            EntryKind::File => "file",
            EntryKind::Other => "other",
        };
        format!(
            "{size:>size_width$}  {kind:<4}  {}{note}",
            entry.path.display()
        )
    }));
    lines
}

pub fn duplicate_lines(
    groups: &[DecidedGroup],
    reclaimable_bytes: Bytes,
    units: Units,
) -> Vec<String> {
    if groups.is_empty() {
        return vec!["No duplicate files matched.".into()];
    }
    let mut lines = vec![format!(
        "{} {} of identical files; removing the copies below would free {}.",
        groups.len(),
        if groups.len() == 1 { "group" } else { "groups" },
        format_bytes(reclaimable_bytes, units)
    )];
    for (position, decided) in groups.iter().enumerate() {
        lines.push(format!(
            "{}. {} each, {} copies",
            position + 1,
            format_bytes(decided.group.apparent_bytes, units),
            decided.group.files.len()
        ));
        let (marker, files) = match &decided.decision {
            KeepDecision::Undecidable { reason } => {
                lines.push(format!("     undecided: {reason}"));
                ('?', &decided.group.files)
            }
            KeepDecision::Decided {
                kept,
                others,
                basis,
                ..
            } => {
                lines.push(format!("     keep: {}", kept.path.display()));
                lines.push(format!("     because {basis}"));
                ('-', others)
            }
        };
        lines.extend(
            files
                .iter()
                .map(|file| format!("       {marker}  {}", file.path.display())),
        );
    }
    lines
}

pub fn owner_lines(owners: &[OwnerShare], units: Units) -> Vec<String> {
    owners
        .iter()
        .map(|owner| {
            let name = match &owner.name {
                Some(name) => format!("{} ({})", sanitize_text(name), owner.owner_id),
                None => format!("user {}", owner.owner_id),
            };
            format!(
                "{:>12}  {:>10} files  {name}",
                format_bytes(owner.allocated_bytes, units),
                owner.entries
            )
        })
        .collect()
}

pub fn type_total_lines(totals: &[TypeTotal], units: Units) -> Vec<String> {
    if totals.is_empty() {
        return vec!["No file types to total.".into()];
    }
    let names: Vec<_> = totals
        .iter()
        .map(|total| {
            if total.extension.is_empty() {
                "(none)".into()
            } else {
                format!(".{}", total.extension)
            }
        })
        .collect();
    let name_width = width(9, names.iter());
    let mut lines = vec![format!(
        "{:<name_width$}  {:>9}  {:>10}",
        "Extension", "Files", "Allocated"
    )];
    lines.extend(totals.iter().zip(&names).map(|(total, name)| {
        format!(
            "{name:<name_width$}  {:>9}  {:>10}",
            total.entries,
            format_bytes(total.allocated_bytes, units)
        )
    }));
    lines
}

pub fn snapshot_lines(snapshots: &[SnapshotSummary], units: Units) -> Vec<String> {
    if snapshots.is_empty() {
        return vec!["No snapshots are stored yet. Run 'disktop scan PATH' to record one.".into()];
    }
    let id_width = width(2, snapshots.iter().map(|snapshot| &snapshot.id));
    let mut lines = vec![format!(
        "{:<id_width$}  {:<24}  {:>10}  Scope",
        "ID", "Scanned at", "Allocated"
    )];
    lines.extend(snapshots.iter().map(|snapshot| {
        format!(
            "{:<id_width$}  {:<24}  {:>10}  {}, {}{}",
            snapshot.id,
            snapshot.scanned_at,
            format_bytes(snapshot.totals.allocated_bytes, units),
            snapshot.scope.accounting.as_str(),
            join_paths(&snapshot.scope.roots),
            if snapshot.completeness.complete {
                ""
            } else {
                "  (incomplete)"
            }
        )
    }));
    lines
}

fn signed_bytes(value: i128, units: Units) -> String {
    let sign = match value.cmp(&0) {
        Ordering::Greater => "+",
        Ordering::Less => "",
        Ordering::Equal => " ",
    };
    format!("{sign}{}", format_bytes(value, units))
}

pub fn diff_lines(diff: &SnapshotDiff, units: Units) -> Vec<String> {
    let mut lines = vec![
        format!("{} -> {}", diff.earlier.id, diff.later.id),
        format!("Total {}", signed_bytes(diff.total_delta_bytes, units)),
        String::new(),
    ];
    if diff.directories.is_empty() {
        lines.push("No directory in either snapshot changed.".into());
        return lines;
    }
    let deltas: Vec<_> = diff
        .directories
        .iter()
        .map(|change| signed_bytes(change.delta_bytes, units))
        .collect();
    let delta_width = width(6, deltas.iter());
    let kind_width = diff
        .directories
        .iter()
        .map(|change| change.kind.as_str().len())
        .fold(7, usize::max);
    lines.push(format!(
        "{:>delta_width$}  {:<kind_width$}  Path",
        "Change", "State"
    ));
    lines.extend(diff.directories.iter().zip(&deltas).map(|(change, delta)| {
        format!(
            "{delta:>delta_width$}  {:<kind_width$}  {}",
            change.kind.as_str(),
            change.path.display()
        )
    }));
    lines
}

pub fn finding_lines(summary: &FootprintSummary, units: Units) -> Vec<String> {
    if summary.findings.is_empty() {
        return vec!["No detector found anything. Run 'disktop scan ~' first if no scan covers your home directory.".into()];
    }
    let sizes: Vec<_> = summary
        .findings
        .iter()
        .map(|finding| match finding.size.bytes {
            Some(bytes) => format_bytes(bytes, units),
            None => "unknown".into(),
        })
        .collect();
    let size_width = width(7, sizes.iter());
    let category_width = summary
        .findings
        .iter()
        .map(|finding| finding.category.as_str().len())
        .fold(8, usize::max);
    let mut lines = vec![format!(
        "{:>size_width$}  {:<category_width$}  What",
        "Size", "Category"
    )];
    for (finding, size) in summary.findings.iter().zip(&sizes) {
        let mut notes = Vec::new();
        if finding.active {
            notes.push("in use".to_owned());
        }
        if finding.confidence != FindingConfidence::Observed {
            notes.push(finding.confidence.as_str().into());
        }
        let actions: Vec<_> = finding
            .available_action_ids
            .iter()
            .map(|action| action.as_str())
            .collect();
        notes.push(if actions.is_empty() {
            "no action".into()
        } else {
            actions.join("/")
        });
        lines.push(format!(
            "{size:>size_width$}  {:<category_width$}  {} ({})",
            finding.category.as_str(),
            sanitize_text(&finding.title),
            notes.join(", ")
        ));
    }
    lines.push(String::new());

    for total in &summary.category_totals {
        let mut line = format!(
            "{}: {} across {} findings",
            total.category.as_str(),
            format_bytes(total.bytes, units),
            total.findings
        );
        if total.unmeasured > 0 {
            line += &format!(", {} unmeasured", total.unmeasured);
        }
        if total.nested > 0 {
            line += &format!(", {} inside another, counted once", total.nested);
        }
        lines.push(line);
    }
    if !summary.measured {
        lines.push("Directory footprints were not measured. Any size above comes from a package manager or one stat call; everything else is unknown.".into());
    }
    lines
}

pub fn provider_lines(reports: &[ProviderReport]) -> Vec<String> {
    reports
        .iter()
        .filter(|report| !report.ran)
        .map(|report| {
            format!(
                "{}: {}: {}",
                report.provider_id,
                report.capability.status.as_str(),
                sanitize_text(&report.capability.explanation)
            )
        })
        .collect()
}

fn operation_verb(operation: ActionOperation) -> &'static str {
    match operation {
        ActionOperation::Trash => "Move to Trash",
        ActionOperation::EmptyTrash => "Empty Trash",
        ActionOperation::Move => "Copy to another disk",
        ActionOperation::Compress => "Compress",
        ActionOperation::DedupHardlink => "Replace with a hardlink",
        ActionOperation::Manager => "Ask the package manager to clean up",
        ActionOperation::Permanent => "Remove permanently",
    }
}

const SHOWN_COMMANDS: usize = 5;

fn manager_lines(scope: &ManagerScope, units: Units) -> Vec<String> {
    let count = match scope.count {
        ManagerCount::Unknown => "unknown: the manager decides what goes".into(),
        ManagerCount::Exact(value) => format!("exactly {value} item(s)"),
        ManagerCount::Estimated(value) => format!("about {value} item(s)"),
    };
    let estimated = scope
        .estimated_bytes
        .map_or("unknown".into(), |bytes| format_bytes(bytes, units));
    let mut lines = vec![
        format!("  Items: {count}"),
        format!("  Estimated: {estimated}"),
        match scope.privilege {
            ManagerPrivilege::Root => {
                "  Needs: administrator rights, asked for through sudo or pkexec for these commands only"
            }
            ManagerPrivilege::User => "  Needs: nothing beyond your own account",
        }
        .into(),
    ];
    lines.extend(
        scope
            .commands
            .iter()
            .take(SHOWN_COMMANDS)
            .map(|command| format!("  Runs: {}", describe_command(command, scope.privilege))),
    );
    if scope.commands.len() > SHOWN_COMMANDS {
        lines.push(format!(
            "  Runs: and {} more of the same, one per item",
            scope.commands.len() - SHOWN_COMMANDS
        ));
    }
    lines
}

pub fn plan_lines(plan: &ActionPlan, units: Units) -> Vec<String> {
    let mut selected = plan
        .selected_bytes
        .map_or("unknown until the manager runs".into(), |bytes| {
            format_bytes(bytes, units)
        });
    if let Some(count) = plan.exact_item_count {
        selected += &format!(" across {count} reviewed item(s)");
    }
    let mut lines = vec![
        format!("Plan {}", plan.id),
        format!(
            "  {}: {}",
            operation_verb(plan.operation),
            plan.scope_summary
        ),
        format!("  Selected: {selected}"),
        format!(
            "  Reversible: {}",
            match plan.reversibility {
                Reversibility::UndoFromTrash => "yes, with 'disktop undo'",
                Reversibility::Irreversible => "no",
            }
        ),
        format!("  Expires: {}", plan.expires_at),
    ];
    if let Some(manager) = &plan.manager {
        lines.extend(manager_lines(manager, units));
    }
    if let Some(kept) = &plan.keep_path {
        lines.push(format!("  Keeps: {}", kept.display()));
        lines.push("  Every other file listed becomes a second name for that one.".into());
    }
    if let Some(destination) = &plan.destination {
        lines.push(format!("  Publishes into: {}", destination.display()));
    }
    if let Some(disposition) = plan.source_disposition {
        lines.push(format!(
            "  Then the source: {}",
            match disposition {
                SourceDisposition::Trash => "goes to Trash, so it can be put back",
                SourceDisposition::Permanent => "is removed permanently, so it cannot",
            }
        ));
    }
    if let Some(cost) = &plan.regeneration_cost {
        lines.push(format!("  If you need it back: {cost}"));
    }
    lines.extend(
        plan.warnings
            .iter()
            .map(|warning| format!("  ! {}", sanitize_text(warning))),
    );
    lines.push(String::new());
    lines.push(format!(
        "Apply it with: disktop clean apply {} --yes{}",
        plan.id,
        match plan.reversibility {
            Reversibility::Irreversible => " --permanent",
            Reversibility::UndoFromTrash => "",
        }
    ));
    lines
}

pub fn result_lines(
    result: &ActionResult,
    observed_free_space_change: Option<i128>,
    notes: &[String],
    units: Units,
) -> Vec<String> {
    let mut lines = vec![
        format!(
            "{} completed, {} skipped, {} failed ({})",
            result.completed,
            result.skipped,
            result.failed,
            result.state.as_str()
        ),
        format!(
            "  Selected:            {}",
            result
                .selected_bytes
                .map_or("unknown".into(), |bytes| format_bytes(bytes, units))
        ),
        format!(
            "  Moved to Trash:      {}",
            format_bytes(result.bytes_moved_to_trash, units)
        ),
        format!(
            "  Free space changed:  {}",
            observed_free_space_change
                .map_or("not readable".into(), |change| format_bytes(change, units))
        ),
        format!("  Journal record:      {}", result.journal_id),
    ];
    if result.undo_available {
        lines.push(format!(
            "  Undo it with: disktop undo {} --yes",
            result.journal_id
        ));
    }
    for check in &result.verification {
        match check.outcome {
            VerificationOutcome::Passed => {}
            VerificationOutcome::Failed => lines.push(format!("  ! {}", check.detail)),
            VerificationOutcome::Unavailable => lines.push(format!("  ? {}", check.detail)),
        }
    }
    lines.extend(notes.iter().map(|note| format!("  note: {note}")));
    lines
}

const REASONS_LISTED: usize = 3;

fn unfinished_lines(record: &JournalRecord) -> Vec<String> {
    let unfinished: Vec<_> = record
        .items
        .iter()
        .filter(|item| item.outcome != ItemOutcome::Completed)
        .collect();
    let mut lines: Vec<String> = unfinished
        .iter()
        .take(REASONS_LISTED)
        .map(|item| {
            format!(
                "  {} {}: {}",
                item.outcome.as_str(),
                item.path.display(),
                item.message
                    .as_deref()
                    .map_or("no reason was recorded".into(), sanitize_text)
            )
        })
        .collect();
    let counted = usize::try_from(record.skipped + record.failed).unwrap_or(usize::MAX);
    let more = unfinished.len().max(counted) - lines.len();
    if more > 0 {
        lines.push(format!(
            "  {more} more not completed (--json gives the reasons)"
        ));
    }
    lines
}

pub fn history_lines(records: &[JournalRecord], units: Units) -> Vec<String> {
    if records.is_empty() {
        return vec!["Disktop has not changed anything on this machine.".into()];
    }
    records
        .iter()
        .flat_map(|record| {
            let mut lines = vec![format!(
                "{}  {:<12} {:<10} {:>12} to Trash  {}{}",
                record.started_at,
                record.operation,
                record.state.as_str(),
                format_bytes(record.bytes_moved_to_trash, units),
                record.id,
                if record.can_undo(records) {
                    "  undo available"
                } else {
                    ""
                }
            )];
            lines.extend(unfinished_lines(record));
            lines
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::actions::{PlanInput, build_plan};
    use disktop_core::domain::findings::{Finding, FindingCategory, FindingSize, SizeBasis};
    use disktop_core::domain::managers::{
        ManagerActionId, ManagerPreview, ManagerScopeInput, manager_scope,
    };
    use disktop_core::domain::models::NotEntered;
    use disktop_core::domain::models::{Capability, CapabilityStatus};
    use disktop_core::domain::time::Timestamp;
    use disktop_core::ports::actions::{JournalItem, JournalState};

    const HOSTILE: &str = "report\u{1b}[2J\u{1b}[3J\u{1b}[H\u{7} and \u{202e}evil\u{9b}2K";

    fn assert_safe(lines: &[String]) {
        for line in lines {
            assert!(
                !line.chars().any(|character| character.is_control()
                    || matches!(character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')),
                "{line:?}"
            );
        }
    }

    fn capability(status: CapabilityStatus, explanation: &str) -> Capability {
        Capability {
            status,
            explanation: explanation.into(),
        }
    }

    fn entry(path: &str, child_entries: Option<u64>, reason: Option<NotEntered>) -> IndexedEntry {
        IndexedEntry {
            id: path.into(),
            parent_id: None,
            path: RawPath::from_utf8(path),
            kind: EntryKind::Directory,
            device: 1,
            inode: 1,
            mount_id: "1".into(),
            link_count: 1,
            apparent_bytes: 0,
            allocated_bytes: 4096,
            owner_id: 0,
            modified_nanoseconds: 0,
            shared: false,
            child_entries,
            not_entered: reason,
            broken: None,
        }
    }

    fn record() -> JournalRecord {
        JournalRecord {
            id: "journal-1".into(),
            plan_id: "plan-1".into(),
            operation: "trash".into(),
            started_at: "2026-10-03T09:00:00.000Z".into(),
            finished_at: None,
            state: JournalState::Partial,
            completed: 1,
            skipped: 0,
            failed: 1,
            selected_bytes: None,
            bytes_moved_to_trash: 2048,
            free_bytes_before: None,
            free_bytes_after: None,
            items: vec![JournalItem {
                path: RawPath::from_utf8("/a"),
                destination: None,
                outcome: ItemOutcome::Failed,
                message: None,
                bytes: 1,
            }],
            items_omitted: None,
            manager: None,
        }
    }

    #[test]
    fn repeated_warnings_are_counted_and_the_rest_name_their_path() {
        let warning = |code: &str, message: &str, path: String| Warning {
            path: Some(RawPath::from_utf8(&path)),
            ..Warning::new(code, message)
        };
        let mut warnings = vec![warning(
            "crossed-filesystem-skipped",
            "Another filesystem (vfat) is mounted here.",
            "/boot".into(),
        )];
        warnings.extend((0..40).map(|index| {
            warning(
                "inaccessible-directory",
                "Permission denied",
                format!("/var/lib/private-{index}"),
            )
        }));
        assert_eq!(
            warning_lines(&warnings),
            [
                "warning: crossed-filesystem-skipped: /boot: Another filesystem (vfat) is mounted here.",
                "warning: inaccessible-directory: /var/lib/private-0: Permission denied",
                "warning: inaccessible-directory: /var/lib/private-1: Permission denied",
                "warning: inaccessible-directory: /var/lib/private-2: Permission denied",
                "warning: inaccessible-directory: 37 more like this (--json lists every one)",
            ]
        );
    }

    #[test]
    fn text_disktop_did_not_write_cannot_command_the_terminal() {
        assert_safe(&warning_lines(&[Warning::new(
            "incomplete-search",
            HOSTILE,
        )]));
        assert_safe(&finding_lines(
            &FootprintSummary {
                findings: vec![Finding {
                    id: "rules:x".into(),
                    provider_id: "rules".into(),
                    provider_version: 1,
                    category: FindingCategory::Temporary,
                    title: format!("Cleanup rule: {HOSTILE}"),
                    evidence: vec![],
                    paths: vec![],
                    part_of: None,
                    manager_scope: None,
                    manager_action: None,
                    size: FindingSize {
                        bytes: None,
                        basis: SizeBasis::Unknown,
                        explanation: "nothing measured it".into(),
                    },
                    confidence: FindingConfidence::Observed,
                    capability: capability(CapabilityStatus::Available, "read"),
                    available_action_ids: vec![],
                    regeneration_cost: None,
                    active: false,
                }],
                providers: vec![],
                warnings: vec![],
                complete: true,
                category_totals: vec![],
                measured: false,
                capability: capability(CapabilityStatus::Available, "read"),
            },
            Units::Iec,
        ));
        assert_safe(&provider_lines(&[ProviderReport {
            provider_id: "diagnostic.smart".into(),
            version: 1,
            capability: capability(CapabilityStatus::MissingTool, HOSTILE),
            findings: 0,
            complete: true,
            ran: false,
        }]));
    }

    #[test]
    fn a_directory_nobody_entered_shows_why_and_never_its_own_bytes() {
        let context = UnenteredContext {
            excluded_mounts: vec![RawPath::from_utf8("/boot")],
        };
        for (path, children, reason, line) in [
            ("/a", Some(0), None, "      4.0 KiB  dir   /a"),
            (
                "/a",
                None,
                None,
                "            ?  dir   /a (unreadable, size unknown)",
            ),
            (
                "/boot",
                None,
                None,
                "            ?  dir   /boot (another mount, not scanned)",
            ),
            (
                "/a",
                None,
                Some(NotEntered::Snapshot),
                "            ?  dir   /a (snapshot, not counted)",
            ),
            (
                "/a",
                None,
                Some(NotEntered::Depth),
                "            ?  dir   /a (below the depth limit, size unknown)",
            ),
        ] {
            let entries = [entry(path, children, reason)];
            let lines = entry_lines(&entries, Units::Iec, Accounting::Allocated, Some(&context));
            assert_eq!(lines[1].trim_start(), line.trim_start());
        }
        let plain = entry_lines(
            &[entry("/a", None, None)],
            Units::Iec,
            Accounting::Allocated,
            None,
        );
        assert_eq!(plain[1].trim_start(), "4.0 KiB  dir   /a");
    }

    #[test]
    fn a_shortened_item_list_is_not_proof_that_nothing_went_to_trash() {
        let mut record = record();
        assert_eq!(
            history_lines(std::slice::from_ref(&record), Units::Iec),
            [
                "2026-10-03T09:00:00.000Z  trash        partial         2.0 KiB to Trash  journal-1",
                "  failed /a: no reason was recorded",
            ]
        );
        record.items_omitted = Some(499_999);
        assert!(
            history_lines(std::slice::from_ref(&record), Units::Iec)[0]
                .ends_with("  undo available")
        );
        record.state = JournalState::Uncertain;
        assert!(!history_lines(&[record], Units::Iec)[0].contains("undo available"));
    }

    #[test]
    fn history_does_not_offer_to_undo_what_was_already_put_back() {
        let mut trashed = record();
        trashed.items = vec![JournalItem {
            path: RawPath::from_utf8("/a"),
            destination: Some(RawPath::from_utf8("/trash/files/a")),
            outcome: ItemOutcome::Completed,
            message: None,
            bytes: 1,
        }];
        let restored = JournalRecord {
            id: "journal-2".into(),
            operation: "restore".into(),
            ..trashed.clone()
        };
        let offered = |records: &[JournalRecord]| {
            let lines = history_lines(records, Units::Iec);
            lines.iter().any(|line| line.ends_with("undo available"))
        };
        assert!(offered(std::slice::from_ref(&trashed)));
        assert!(!offered(&[restored, trashed]));
    }

    #[test]
    fn history_says_why_items_were_not_completed_without_flooding_the_terminal() {
        let item = |outcome, message: &str| JournalItem {
            path: RawPath::from_utf8("/a"),
            destination: None,
            outcome,
            message: Some(message.into()),
            bytes: 1,
        };
        let mut record = record();
        record.completed = 1;
        record.skipped = 1200;
        record.failed = 1;
        record.items = vec![
            item(ItemOutcome::Completed, "fine"),
            item(ItemOutcome::Failed, HOSTILE),
            item(ItemOutcome::Skipped, "It changed after it was reviewed."),
            item(ItemOutcome::Uncertain, "Interrupted."),
            item(ItemOutcome::Skipped, "beyond the bound"),
        ];
        let lines = history_lines(std::slice::from_ref(&record), Units::Iec);
        assert_safe(&lines);
        assert!(lines[1].starts_with("  failed /a: report"));
        assert_eq!(
            lines[2..],
            [
                "  skipped /a: It changed after it was reviewed.",
                "  uncertain /a: Interrupted.",
                "  1198 more not completed (--json gives the reasons)",
            ]
        );
        record.items.truncate(1);
        (record.skipped, record.failed) = (0, 0);
        assert_eq!(history_lines(&[record], Units::Iec).len(), 1);
    }

    #[test]
    fn a_manager_plan_shows_every_command_and_what_it_needs() {
        let manager = manager_scope(ManagerScopeInput {
            action: ManagerActionId::JournaldVacuum,
            items: vec![],
            parameters: [("keepBytes".to_owned(), "536870912".to_owned())].into(),
            count: ManagerCount::Unknown,
            estimated_bytes: None,
            preview: ManagerPreview::None,
        })
        .unwrap();
        let plan = build_plan(PlanInput {
            operation: ActionOperation::Manager,
            provider_id: "managers".into(),
            finding_id: None,
            scope_summary: "Archived systemd journal files".into(),
            created_at: Timestamp::from_millis(0),
            expiry_minutes: 60,
            entries: vec![],
            manager: Some(manager),
            regeneration_cost: None,
            destination: None,
            source_disposition: None,
            keep_path: None,
            rule_hash: None,
            warnings: vec![],
            id: None,
        })
        .unwrap();
        let text = plan_lines(&plan, Units::Iec).join("\n");
        for expected in [
            "Runs: sudo journalctl --vacuum-size=536870912",
            "Estimated: unknown",
            "Selected: unknown",
            "administrator rights",
            "--permanent",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
    }

    #[test]
    fn deltas_carry_one_sign() {
        assert_eq!(signed_bytes(2048, Units::Iec), "+2.0 KiB");
        assert_eq!(signed_bytes(-2048, Units::Iec), "-2.0 KiB");
        assert_eq!(signed_bytes(0, Units::Iec), " 0 B");
    }
}
