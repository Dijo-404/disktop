mod empty;
mod hardlink;
mod relocate;
mod removal;
mod restore;
mod staging;
mod trash;

#[cfg(test)]
mod tests;

pub use empty::run_empty_trash;
pub use hardlink::run_dedup_hardlink;
pub use relocate::{run_compress, run_copy_move};
pub use removal::run_erase;
pub use restore::run_restore;
pub use staging::release_abandoned_staging;
#[cfg(test)]
pub use trash::percent_encode;
pub use trash::run_trash;

use removal::*;
use staging::*;
use trash::*;

use crate::guard::{self, Fingerprint, Guard, GuardContext};
use crate::journal::{Counts, Identity, Journal, Outcome, State};
use crate::sys::{self, EntryKind};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
const PRIVATE_FILE_MODE: u32 = 0o600;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Checkpoint {
    NameChosen,
    Staged,
    Published,
    Comparing,
    Matched,
    Compared,
    Exchanged,
    Reserved,
    Restoring,
}

#[cfg(test)]
type CheckpointHook = Box<dyn FnMut(Checkpoint)>;

#[cfg(test)]
thread_local! {
    static CHECKPOINT: std::cell::RefCell<Option<CheckpointHook>> =
        const { std::cell::RefCell::new(None) };
}

fn checkpoint(at: Checkpoint) {
    #[cfg(test)]
    CHECKPOINT.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(at);
        }
    });
    #[cfg(not(test))]
    let _ = at;
}

#[cfg(test)]
pub(crate) fn at_checkpoint(hook: impl FnMut(Checkpoint) + 'static) {
    CHECKPOINT.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

pub struct Target {
    pub path: Vec<u8>,
    pub expected: Fingerprint,
    pub reviewed_bytes: u64,
    pub subtree: Option<crate::subtree::Subtree>,
}

pub struct EraseRequest {
    pub plan_id: String,
    pub journal_directory: PathBuf,
    pub targets: Vec<Target>,
}

pub struct EmptyTrashRequest {
    pub plan_id: String,
    pub journal_directory: PathBuf,
    pub home_trash_directory: Vec<u8>,
    pub trash_directories: Vec<(Vec<u8>, crate::subtree::Subtree)>,
}

pub struct RestoreRequest {
    pub journal_directory: PathBuf,
    pub journal_id: String,
}

pub struct DedupHardlinkRequest {
    pub plan_id: String,
    pub journal_directory: PathBuf,
    pub keep: Target,
    pub targets: Vec<Target>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SourceDisposition {
    Trash,
    Permanent,
}

impl SourceDisposition {
    pub fn parse(value: &str) -> Option<SourceDisposition> {
        match value {
            "trash" => Some(SourceDisposition::Trash),
            "permanent" => Some(SourceDisposition::Permanent),
            _ => None,
        }
    }
}

pub struct CopyMoveRequest {
    pub plan_id: String,
    pub journal_directory: PathBuf,
    pub home_trash_directory: Vec<u8>,
    pub destination_directory: Vec<u8>,
    pub source_disposition: SourceDisposition,
    pub targets: Vec<Target>,
}

pub struct CompressRequest {
    pub plan_id: String,
    pub journal_directory: PathBuf,
    pub home_trash_directory: Vec<u8>,
    pub destination_directory: Vec<u8>,
    pub source_disposition: SourceDisposition,
    pub targets: Vec<Target>,
}

pub struct TrashRequest {
    pub plan_id: String,
    pub journal_directory: PathBuf,
    pub home_trash_directory: Vec<u8>,
    pub targets: Vec<Target>,
}

pub struct ItemReport {
    pub path: Vec<u8>,
    pub outcome: Outcome,
    pub reason: Option<&'static str>,
    pub message: Option<String>,
    pub bytes: u64,
}

pub struct ActionSummary {
    pub journal_id: String,
    pub state: State,
    pub completed: u64,
    pub skipped: u64,
    pub failed: u64,
    pub selected_bytes: u64,
    pub bytes_moved_to_trash: u64,
    pub free_bytes_before: Option<u64>,
    pub free_bytes_after: Option<u64>,
    pub undo_available: bool,
}

pub struct ActionRefusal {
    pub code: &'static str,
    pub message: String,
}

impl ActionRefusal {
    fn new(code: &'static str, message: impl Into<String>) -> ActionRefusal {
        ActionRefusal {
            code,
            message: message.into(),
        }
    }
}

fn occupied(parent: libc::c_int, name: &[u8]) -> bool {
    sys::metadata_at(parent, name).is_ok()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Trash,
    Erase,
    EmptyTrash,
    Restore,
    DedupHardlink,
    CopyMove(SourceDisposition),
    Compress(SourceDisposition),
}

impl Operation {
    fn as_str(self) -> &'static str {
        match self {
            Operation::Trash => "trash",
            Operation::Erase => "erase",
            Operation::EmptyTrash => "empty-trash",
            Operation::Restore => "restore",
            Operation::DedupHardlink => "dedup-hardlink",
            Operation::CopyMove(_) => "copy-move",
            Operation::Compress(_) => "compress",
        }
    }

    fn reversible(self) -> bool {
        matches!(
            self,
            Operation::Trash
                | Operation::CopyMove(SourceDisposition::Trash)
                | Operation::Compress(SourceDisposition::Trash)
        )
    }
}

fn run_action(
    operation: Operation,
    plan_id: &str,
    journal_directory: &Path,
    targets: &[Target],
    report: &mut dyn FnMut(ItemReport),
    cancelled: &AtomicBool,
    mut act: impl FnMut(&Guard, &Journal, &str, u64, &Target, &AtomicBool) -> ItemReport,
) -> Result<ActionSummary, ActionRefusal> {
    let guard = Guard::new(&GuardContext {
        journal_directory: Some(journal_directory.as_os_str().as_encoded_bytes().to_vec()),
    })
    .map_err(|refusal| ActionRefusal::new(refusal.code, refusal.message))?;

    let journal = Journal::open(journal_directory).map_err(|error| {
        ActionRefusal::new(
            "journal-write-failed",
            format!("The action journal could not be opened: {error}"),
        )
    })?;

    let anchor = targets.first().map(|target| parent_path(&target.path));
    let free_before = anchor.as_deref().and_then(guard::free_bytes);

    let journal_id = journal
        .begin(plan_id, operation.as_str(), free_before)
        .map_err(|error| {
            ActionRefusal::new(
                "journal-write-failed",
                format!("The action's intent could not be recorded: {error}"),
            )
        })?;

    let mut counts = Counts::default();
    let mut undo_available = false;
    let mut cancelled_early = false;

    for (position, target) in targets.iter().enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            cancelled_early = true;
            let stopped: Vec<ItemReport> = targets[position..]
                .iter()
                .map(|target| {
                    refused(
                        target,
                        "cancelled",
                        "Stopped before this item; nothing was changed.".to_owned(),
                        Outcome::Skipped,
                    )
                })
                .collect();
            let _ = journal.transaction(|| {
                (position as u64..)
                    .zip(&stopped)
                    .try_for_each(|(position, item)| {
                        record_untouched(&journal, &journal_id, position, item)
                    })
            });
            for (target, item) in targets[position..].iter().zip(stopped) {
                counts.selected_bytes = counts.selected_bytes.saturating_add(target.reviewed_bytes);
                counts.skipped += 1;
                report(item);
            }
            break;
        }
        counts.selected_bytes = counts.selected_bytes.saturating_add(target.reviewed_bytes);

        let outcome = act(
            &guard,
            &journal,
            &journal_id,
            position as u64,
            target,
            cancelled,
        );
        match &outcome.outcome {
            Outcome::Completed => {
                counts.completed += 1;
                if operation.reversible() {
                    counts.trashed_bytes =
                        counts.trashed_bytes.saturating_add(target.reviewed_bytes);
                    undo_available = true;
                }
            }
            Outcome::Skipped => counts.skipped += 1,
            _ => counts.failed += 1,
        }
        let _ = record_untouched(&journal, &journal_id, position as u64, &outcome);
        report(outcome);
    }

    let free_after = anchor.as_deref().and_then(guard::free_bytes);
    let state = if counts.skipped == 0 && counts.failed == 0 && !cancelled_early {
        State::Complete
    } else {
        State::Partial
    };
    if let Err(error) = journal.finish(&journal_id, state, &counts, free_after) {
        return Err(ActionRefusal::new(
            "journal-write-failed",
            format!("The action's outcome could not be recorded: {error}"),
        ));
    }

    Ok(ActionSummary {
        journal_id,
        state,
        completed: counts.completed,
        skipped: counts.skipped,
        failed: counts.failed,
        selected_bytes: counts.selected_bytes,
        bytes_moved_to_trash: counts.trashed_bytes,
        free_bytes_before: free_before,
        free_bytes_after: free_after,
        undo_available,
    })
}

fn record_untouched(
    journal: &Journal,
    journal_id: &str,
    position: u64,
    item: &ItemReport,
) -> rusqlite::Result<()> {
    journal.record_untouched(
        journal_id,
        position,
        &item.path,
        item.outcome,
        item.message.as_deref(),
    )
}

const UNCHECKED: Fingerprint = Fingerprint {
    device: 0,
    inode: 0,
    mount_id: 0,
    kind: EntryKind::Directory,
    apparent_bytes: 0,
    modified_nanoseconds: 0,
};

fn settle(
    journal: &Journal,
    journal_id: &str,
    position: u64,
    target: &Target,
    report: ItemReport,
) -> ItemReport {
    match journal.record_outcome(
        journal_id,
        position,
        report.outcome,
        report.message.as_deref(),
        report.bytes,
        None,
    ) {
        Ok(()) => report,
        Err(error) => unrecorded(target, &error.to_string()),
    }
}

fn settle_move(
    journal: &Journal,
    journal_id: &str,
    position: u64,
    target: &Target,
    bytes: u64,
    identity: Option<Identity>,
    note: Option<String>,
) -> ItemReport {
    match journal.record_moved(journal_id, position, bytes, identity.as_ref()) {
        Ok(()) => {
            if note.is_some() {
                let _ = journal.record_outcome(
                    journal_id,
                    position,
                    Outcome::Completed,
                    note.as_deref(),
                    bytes,
                    None,
                );
            }
            ItemReport {
                path: target.path.clone(),
                outcome: Outcome::Completed,
                reason: None,
                message: note,
                bytes,
            }
        }
        Err(error) => unrecorded(target, &error.to_string()),
    }
}

fn unrecorded(target: &Target, error: &str) -> ItemReport {
    ItemReport {
        path: target.path.clone(),
        outcome: Outcome::Uncertain,
        reason: Some("journal-write-failed"),
        message: Some(format!(
            "This item's outcome could not be recorded, so Disktop cannot say what happened to \
             it: {error}"
        )),
        bytes: 0,
    }
}

fn refused(target: &Target, code: &'static str, message: String, outcome: Outcome) -> ItemReport {
    ItemReport {
        path: target.path.clone(),
        outcome,
        reason: Some(code),
        message: Some(message),
        bytes: 0,
    }
}

fn as_reviewed(
    guard: &Guard,
    target: &Target,
    cancelled: &AtomicBool,
) -> Result<(guard::ResolvedParent, sys::Metadata), ItemReport> {
    let stopped = |refusal: guard::Refusal| {
        let outcome = outcome_for(refusal.code);
        refused(target, refusal.code, refusal.message, outcome)
    };
    guard.classify(&target.path).map_err(stopped)?;
    let parent = guard::resolve_parent(&target.path).map_err(stopped)?;
    let live = guard::revalidate(&parent, &target.expected).map_err(stopped)?;
    subtree_unchanged(&parent, target, cancelled)
        .map_err(|(code, message)| refused(target, code, message, outcome_for(code)))?;
    Ok((parent, live))
}

static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);

fn subtree_unchanged(
    parent: &guard::ResolvedParent,
    target: &Target,
    cancelled: &AtomicBool,
) -> Result<(), (&'static str, String)> {
    let Some(reviewed) = &target.subtree else {
        return Ok(());
    };
    match crate::subtree::digest(parent.descriptor(), &parent.name, cancelled) {
        Ok(live) if live == *reviewed => Ok(()),
        Ok(_) => Err((
            "changed-target",
            "Something inside it changed since it was reviewed, so it was left alone.".to_owned(),
        )),
        Err(refusal) => Err((refusal.code, refusal.message)),
    }
}

fn outcome_for(code: &str) -> Outcome {
    match code {
        "changed-target" | "cancelled" => Outcome::Skipped,
        _ => Outcome::Failed,
    }
}

const NAME_MAX: usize = 255;

fn fitted(stem: &[u8], tail: &[u8], limit: usize) -> Vec<u8> {
    let mut cut = stem.len().min(limit.saturating_sub(tail.len()));
    if cut < stem.len() && std::str::from_utf8(stem).is_ok() {
        while cut > 0 && stem[cut] & 0xC0 == 0x80 {
            cut -= 1;
        }
    }
    let mut name = stem[..cut].to_vec();
    name.extend_from_slice(tail);
    name
}

fn uid_text() -> String {
    unsafe { libc::getuid() }.to_string()
}

fn parent_path(path: &[u8]) -> Vec<u8> {
    match path.iter().rposition(|byte| *byte == b'/') {
        Some(0) | None => b"/".to_vec(),
        Some(position) => path[..position].to_vec(),
    }
}
