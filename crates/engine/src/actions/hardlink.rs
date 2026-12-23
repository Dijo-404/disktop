use super::*;
use crate::{content, transfer};
use std::os::fd::{AsRawFd, FromRawFd};

pub fn run_dedup_hardlink(
    request: &DedupHardlinkRequest,
    report: &mut dyn FnMut(ItemReport),
    cancelled: &AtomicBool,
) -> Result<ActionSummary, ActionRefusal> {
    let keep_parent = guard::resolve_parent(&request.keep.path)
        .map_err(|refusal| ActionRefusal::new(refusal.code, refusal.message))?;
    let keep_live = guard::revalidate(&keep_parent, &request.keep.expected)
        .map_err(|refusal| ActionRefusal::new(refusal.code, refusal.message))?;
    if keep_live.kind != EntryKind::File {
        return Err(ActionRefusal::new(
            "invalid-arguments",
            "The file being kept is not a regular file, so nothing can be linked to it.",
        ));
    }
    if request
        .targets
        .iter()
        .any(|target| target.expected.device != keep_live.device)
    {
        return Err(ActionRefusal::new(
            "different-filesystem",
            "Not every file in this group is on the same filesystem as the one being kept, so a hardlink cannot join them.",
        ));
    }

    let keep_descriptor = sys::openat_read_no_symlinks(keep_parent.descriptor(), &keep_parent.name)
        .map_err(|error| {
            ActionRefusal::new(
                "permission-denied",
                format!("The file being kept could not be opened: {error}"),
            )
        })?;
    if let Err(error) = sys::fsync(keep_descriptor) {
        sys::close(keep_descriptor);
        return Err(ActionRefusal::new(
            "internal-error",
            format!(
                "The file being kept could not be made durable, so nothing was linked to it: {error}"
            ),
        ));
    }
    let keep = KeptFile {
        descriptor: keep_descriptor,
        path: request.keep.path.clone(),
        parent: keep_parent,
        metadata: keep_live,
    };

    let outcome = run_action(
        Operation::DedupHardlink,
        &request.plan_id,
        &request.journal_directory,
        &request.targets,
        report,
        cancelled,
        |guard, journal, journal_id, position, target, cancelled| {
            hardlink_one(
                guard, &keep, journal, journal_id, position, target, cancelled,
            )
        },
    );
    sys::close(keep.descriptor);
    outcome
}

struct KeptFile {
    descriptor: std::os::unix::io::RawFd,
    path: Vec<u8>,
    parent: guard::ResolvedParent,
    metadata: sys::Metadata,
}

fn hardlink_one(
    guard: &Guard,
    keep: &KeptFile,
    journal: &Journal,
    journal_id: &str,
    position: u64,
    target: &Target,
    cancelled: &AtomicBool,
) -> ItemReport {
    let refuse = |code, message, outcome| refused(target, code, message, outcome);

    let (parent, live) = match as_reviewed(guard, target, cancelled) {
        Ok(found) => found,
        Err(report) => return report,
    };

    if live.kind != EntryKind::File {
        return refuse(
            "invalid-arguments",
            "Only a regular file can be replaced by a hardlink.".to_owned(),
            Outcome::Failed,
        );
    }
    if live.device != keep.metadata.device {
        return refuse(
            "different-filesystem",
            "A hardlink cannot cross a filesystem, so this file cannot become a name for the one \
             being kept."
                .to_owned(),
            Outcome::Failed,
        );
    }
    if live.inode == keep.metadata.inode {
        return refuse(
            "already-linked",
            "This name already reaches the file being kept, so removing it would free nothing."
                .to_owned(),
            Outcome::Skipped,
        );
    }
    if live.owner_id != keep.metadata.owner_id
        || live.group_id != keep.metadata.group_id
        || live.permissions != keep.metadata.permissions
    {
        return refuse(
            "metadata-incompatible",
            "This file's owner, group, or permissions differ from the file being kept. One inode \
             has one set of them, so linking would silently change this file's."
                .to_owned(),
            Outcome::Failed,
        );
    }

    let compared = match sys::openat_read_no_symlinks(parent.descriptor(), &parent.name) {
        Ok(descriptor) => unsafe { std::os::fd::OwnedFd::from_raw_fd(descriptor) },
        Err(error) => {
            return refuse(
                "permission-denied",
                format!("This file could not be opened to compare it: {error}"),
                Outcome::Failed,
            );
        }
    };
    if !same_file(compared.as_raw_fd(), &live) {
        return refuse(
            "changed-target",
            CHANGED_AFTER_REVIEW.to_owned(),
            Outcome::Skipped,
        );
    }
    match sys::xattrs_equal(keep.descriptor, compared.as_raw_fd()) {
        Ok(true) => {}
        Ok(false) => return refuse("metadata-incompatible", "The files have different ACLs or extended attributes. Linking would discard this file's metadata, so neither file was changed.".to_owned(), Outcome::Failed),
        Err(error) => return refuse("metadata-incompatible", format!("ACLs and extended attributes could not be compared, so neither file was changed: {error}"), Outcome::Failed),
    }
    checkpoint(Checkpoint::Comparing);
    let identical =
        content::bytes_equal_cancellable(keep.descriptor, compared.as_raw_fd(), cancelled);
    match identical {
        Ok(true) => {}
        Ok(false) => {
            return refuse(
                "content-changed",
                "This file does not hold the same bytes as the file being kept, so it was left \
                 alone."
                    .to_owned(),
                Outcome::Failed,
            );
        }
        Err(error) if transfer::is_cancelled(&error) => {
            return refuse(
                "cancelled",
                "Stopped when the action was cancelled while the two files were being compared; \
                 neither was changed."
                    .to_owned(),
                outcome_for("cancelled"),
            );
        }
        Err(error) => {
            return refuse(
                "permission-denied",
                format!("The two files could not be compared, so neither was changed: {error}"),
                Outcome::Failed,
            );
        }
    }

    if let Err(error) =
        journal.record_intent(journal_id, position, &target.path, Some(&keep.path()))
    {
        return refuse(
            "journal-write-failed",
            format!("This item's intent could not be recorded, so it was not replaced: {error}"),
            Outcome::Failed,
        );
    }

    checkpoint(Checkpoint::Matched);
    let staging = match stage_link(&keep.parent, parent.descriptor()) {
        Ok(staging) => staging,
        Err((code, message)) => {
            return settle(
                journal,
                journal_id,
                position,
                target,
                refuse(code, message, Outcome::Failed),
            );
        }
    };
    let directory = parent_path(&target.path);
    let record = StagingRecord {
        journal,
        journal_id,
        position,
        directory: &directory,
    };
    let kept_at = |name: &[u8]| {
        sys::metadata_at(parent.descriptor(), name).is_ok_and(|held| {
            held.device == keep.metadata.device && held.inode == keep.metadata.inode
        })
    };
    let unlink_staging = |code: &'static str, message: String, outcome: Outcome| match sys::unlinkat(
        parent.descriptor(),
        &staging,
        false,
    ) {
        Ok(()) => {
            record.forget();
            refuse(code, message, outcome)
        }
        Err(error) => refuse(
            code,
            format!(
                "{message} The staging name '{}' could not be removed and is still in the \
                     directory: {error}",
                String::from_utf8_lossy(&staging),
            ),
            Outcome::Uncertain,
        ),
    };
    if !kept_at(&staging) {
        return settle(
            journal,
            journal_id,
            position,
            target,
            unlink_staging(
                "changed-target",
                "The file being kept was replaced after its bytes were compared, so this file was \
                 left alone."
                    .to_owned(),
                Outcome::Skipped,
            ),
        );
    }
    if let Err(error) = record.record_identity(&staging, &Identity::from_metadata(&keep.metadata)) {
        let _ = sys::unlinkat(parent.descriptor(), &staging, false);
        return settle(
            journal,
            journal_id,
            position,
            target,
            refuse("journal-write-failed", error.to_string(), Outcome::Failed),
        );
    }

    checkpoint(Checkpoint::Compared);

    if let Err(error) = sys::renameat_exchange(
        parent.descriptor(),
        &staging,
        parent.descriptor(),
        &parent.name,
    ) {
        let (code, message) = match error.raw_os_error() {
            Some(libc::EINVAL) | Some(libc::ENOSYS) => (
                "unsupported-filesystem",
                "This filesystem cannot exchange two names atomically, and Disktop will not \
                 replace a file through a sequence that leaves its name pointing at nothing."
                    .to_owned(),
            ),
            Some(libc::EACCES) | Some(libc::EPERM) => (
                "permission-denied",
                format!("This user may not replace the file: {error}"),
            ),
            _ => (
                "internal-error",
                format!("The replacement could not be completed: {error}"),
            ),
        };
        return settle(
            journal,
            journal_id,
            position,
            target,
            unlink_staging(code, message, Outcome::Failed),
        );
    }

    checkpoint(Checkpoint::Exchanged);
    let swapped_out = sys::metadata_at(parent.descriptor(), &staging);
    let unchanged = matches!(&swapped_out, Ok(held) if held.device == live.device && held.inode == live.inode)
        && kept_at(&parent.name)
        && same_file(compared.as_raw_fd(), &live)
        && same_file(keep.descriptor, &keep.metadata)
        && sys::xattrs_equal(keep.descriptor, compared.as_raw_fd()).unwrap_or(false);
    drop(compared);
    if !unchanged {
        let report = match sys::renameat_exchange(
            parent.descriptor(),
            &staging,
            parent.descriptor(),
            &parent.name,
        ) {
            Ok(()) if kept_at(&staging) => unlink_staging(
                "changed-target",
                "It changed after its bytes were compared, so it was put back under its name \
                 exactly as it now is and left alone."
                    .to_owned(),
                Outcome::Skipped,
            ),
            Ok(()) => {
                record.forget();
                refuse(
                    "changed-target",
                    format!(
                        "Something was saved under its name while it was being replaced. The \
                         reviewed file is back under that name, and what was saved is now '{}' in \
                         the same directory.",
                        String::from_utf8_lossy(&staging),
                    ),
                    Outcome::Uncertain,
                )
            }
            Err(error) => refuse(
                "changed-target",
                format!(
                    "It changed after its bytes were compared and could not be put back: \
                         what was under its name is now '{}' in the same directory, and the \
                         name holds a link to the kept file: {error}",
                    String::from_utf8_lossy(&staging),
                ),
                Outcome::Uncertain,
            ),
        };
        return settle(journal, journal_id, position, target, report);
    }

    if let Err(error) = sys::fsync(parent.descriptor()) {
        let report = refuse(
            "internal-error",
            format!(
                "It was replaced by a link to the kept file, but that could not be made durable, \
                 so the original is still in the same directory as '{}': {error}",
                String::from_utf8_lossy(&staging),
            ),
            Outcome::Uncertain,
        );
        return settle(journal, journal_id, position, target, report);
    }

    let leftover = sys::unlinkat(parent.descriptor(), &staging, false).is_err();
    record.forget();

    let freed = if live.link_count <= 1 {
        target.reviewed_bytes
    } else {
        0
    };

    let report = ItemReport {
        path: target.path.clone(),
        outcome: Outcome::Completed,
        reason: None,
        message: if leftover {
            Some(format!(
                "Replaced, but the staging name '{}' could not be removed and is still in the \
                 directory.",
                String::from_utf8_lossy(&staging),
            ))
        } else if freed == 0 {
            Some(
                "Replaced. This file had another name, so nothing was freed by removing this one."
                    .to_owned(),
            )
        } else {
            None
        },
        bytes: freed,
    };
    settle(journal, journal_id, position, target, report)
}

const CHANGED_AFTER_REVIEW: &str =
    "The live entry differs from the one the plan reviewed; nothing was changed.";

fn same_file(descriptor: libc::c_int, reviewed: &sys::Metadata) -> bool {
    sys::metadata_of(descriptor).is_ok_and(|now| {
        now.device == reviewed.device
            && now.inode == reviewed.inode
            && now.apparent_bytes == reviewed.apparent_bytes
            && now.modified_nanoseconds == reviewed.modified_nanoseconds
            && now.owner_id == reviewed.owner_id
            && now.group_id == reviewed.group_id
            && now.permissions == reviewed.permissions
    })
}

impl KeptFile {
    fn path(&self) -> Vec<u8> {
        self.path.clone()
    }
}

fn stage_link(
    keep_parent: &guard::ResolvedParent,
    target_parent: libc::c_int,
) -> Result<Vec<u8>, (&'static str, String)> {
    for attempt in 0..64u32 {
        let name = format!(".disktop-link-{}-{attempt}", std::process::id()).into_bytes();
        match sys::linkat(
            keep_parent.descriptor(),
            &keep_parent.name,
            target_parent,
            &name,
        ) {
            Ok(()) => return Ok(name),
            Err(error) if error.raw_os_error() == Some(libc::EEXIST) => continue,
            Err(error) => {
                let code = match error.raw_os_error() {
                    Some(libc::EXDEV) => "different-filesystem",
                    Some(libc::EACCES) | Some(libc::EPERM) => "permission-denied",
                    Some(libc::EMLINK) => "unsupported-filesystem",
                    _ => "internal-error",
                };
                return Err((
                    code,
                    format!("A link to the file being kept could not be made: {error}"),
                ));
            }
        }
    }
    Err((
        "internal-error",
        "No staging name was free in the target's directory.".to_owned(),
    ))
}
