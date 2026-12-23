use super::*;
use crate::{archive, transfer};

pub fn run_copy_move(
    request: &CopyMoveRequest,
    report: &mut dyn FnMut(ItemReport),
    cancelled: &AtomicBool,
) -> Result<ActionSummary, ActionRefusal> {
    let guard = Guard::new(&GuardContext {
        journal_directory: Some(
            request
                .journal_directory
                .as_os_str()
                .as_encoded_bytes()
                .to_vec(),
        ),
    })
    .map_err(|refusal| ActionRefusal::new(refusal.code, refusal.message))?;
    guard
        .classify_destination(&request.destination_directory)
        .map_err(|refusal| ActionRefusal::new(refusal.code, refusal.message))?;

    let destination_parent = guard::resolve_parent(&request.destination_directory)
        .map_err(|refusal| ActionRefusal::new(refusal.code, refusal.message))?;
    let destination =
        sys::open_directory_no_symlinks(destination_parent.descriptor(), &destination_parent.name)
            .map_err(|error| {
                ActionRefusal::new(
                    "invalid-arguments",
                    format!(
                        "{} is not a directory this user can open: {error}",
                        String::from_utf8_lossy(&request.destination_directory),
                    ),
                )
            })?;

    let home_trash = request.home_trash_directory.clone();
    let destination_path = request.destination_directory.clone();
    let disposition = request.source_disposition;

    let outcome = run_action(
        Operation::CopyMove(disposition),
        &request.plan_id,
        &request.journal_directory,
        &request.targets,
        report,
        cancelled,
        |guard, journal, journal_id, position, target, cancelled| {
            move_one(
                guard,
                &MoveContext {
                    destination,
                    destination_path: &destination_path,
                    home_trash: &home_trash,
                    disposition,
                },
                journal,
                journal_id,
                position,
                target,
                cancelled,
            )
        },
    );
    sys::close(destination);
    outcome
}

pub fn run_compress(
    request: &CompressRequest,
    report: &mut dyn FnMut(ItemReport),
    cancelled: &AtomicBool,
) -> Result<ActionSummary, ActionRefusal> {
    let named = if request.destination_directory.is_empty() {
        None
    } else {
        let guard = Guard::new(&GuardContext {
            journal_directory: Some(
                request
                    .journal_directory
                    .as_os_str()
                    .as_encoded_bytes()
                    .to_vec(),
            ),
        })
        .map_err(|refusal| ActionRefusal::new(refusal.code, refusal.message))?;
        guard
            .classify_destination(&request.destination_directory)
            .map_err(|refusal| ActionRefusal::new(refusal.code, refusal.message))?;

        let parent = guard::resolve_parent(&request.destination_directory)
            .map_err(|refusal| ActionRefusal::new(refusal.code, refusal.message))?;
        let descriptor = sys::open_directory_no_symlinks(parent.descriptor(), &parent.name)
            .map_err(|error| {
                ActionRefusal::new(
                    "invalid-arguments",
                    format!(
                        "{} is not a directory this user can open: {error}",
                        String::from_utf8_lossy(&request.destination_directory),
                    ),
                )
            })?;
        Some(descriptor)
    };

    let home_trash = request.home_trash_directory.clone();
    let destination_path = request.destination_directory.clone();
    let disposition = request.source_disposition;

    let outcome = run_action(
        Operation::Compress(disposition),
        &request.plan_id,
        &request.journal_directory,
        &request.targets,
        report,
        cancelled,
        |guard, journal, journal_id, position, target, cancelled| {
            compress_one(
                guard,
                named,
                &destination_path,
                &home_trash,
                disposition,
                journal,
                journal_id,
                position,
                target,
                cancelled,
            )
        },
    );
    if let Some(descriptor) = named {
        sys::close(descriptor);
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
fn compress_one(
    guard: &Guard,
    named_destination: Option<libc::c_int>,
    named_destination_path: &[u8],
    home_trash: &[u8],
    disposition: SourceDisposition,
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
    if named_destination.is_some() && guard::is_within(&target.path, named_destination_path) {
        return refuse(
            "invalid-arguments",
            "The destination is inside the source, so the archive would be written into what it \
             is archiving."
                .to_owned(),
            Outcome::Failed,
        );
    }
    if live.kind != EntryKind::File && live.kind != EntryKind::Directory {
        return refuse(
            "invalid-arguments",
            "Only a file or a directory can be compressed.".to_owned(),
            Outcome::Failed,
        );
    }
    let context = MoveContext {
        destination: named_destination.unwrap_or_else(|| parent.descriptor()),
        destination_path: &if named_destination.is_some() {
            named_destination_path.to_vec()
        } else {
            parent_path(&target.path)
        },
        home_trash,
        disposition,
    };
    if let Err((code, message)) = disposable(guard, &context, target, &parent, &live) {
        return refuse(code, message, Outcome::Failed);
    }

    let mut archive_name = parent.name.clone();
    archive_name.extend_from_slice(archive::suffix(live.kind));

    if archive_name.len() > NAME_MAX {
        return refuse(
            "invalid-arguments",
            format!(
                "Its archive would be called '{}', longer than the {NAME_MAX} bytes a filesystem \
                 allows in one name, so it was not compressed.",
                String::from_utf8_lossy(&archive_name),
            ),
            Outcome::Failed,
        );
    }

    if occupied(context.destination, &archive_name) {
        return refuse(
            "destination-exists",
            format!(
                "{} already holds something called '{}', and Disktop never publishes over \
                 anything.",
                String::from_utf8_lossy(context.destination_path),
                String::from_utf8_lossy(&archive_name),
            ),
            Outcome::Failed,
        );
    }

    let mut published = context.destination_path.to_vec();
    published.push(b'/');
    published.extend_from_slice(&archive_name);

    if let Err(error) = journal.record_intent(journal_id, position, &target.path, Some(&published))
    {
        return refuse(
            "journal-write-failed",
            format!("This item's intent could not be recorded, so it was not compressed: {error}"),
            Outcome::Failed,
        );
    }

    if let Err((code, message)) = room_for(context.destination_path, target.reviewed_bytes) {
        return settle(
            journal,
            journal_id,
            position,
            target,
            refuse(code, message, Outcome::Failed),
        );
    }

    let staging = StagingRecord {
        journal,
        journal_id,
        position,
        directory: context.destination_path,
    };
    let (staged, losses) = match stage_archive(
        &parent,
        context.destination,
        &live,
        &archive_name,
        &staging,
        cancelled,
    ) {
        Ok(staged) => staged,
        Err((code, message, outcome)) => {
            return settle(
                journal,
                journal_id,
                position,
                target,
                refuse(code, message, outcome),
            );
        }
    };

    publish_and_dispose(
        guard,
        &context,
        &staging,
        target,
        &live,
        &staged,
        &archive_name,
        Output::Archive(losses),
        cancelled,
    )
}

fn stage_archive(
    parent: &guard::ResolvedParent,
    destination: libc::c_int,
    live: &sys::Metadata,
    archive_name: &[u8],
    record: &StagingRecord<'_>,
    cancelled: &AtomicBool,
) -> Result<(Staged, transfer::Losses), Stopped> {
    for attempt in 0..64u32 {
        let staging = staging_name(archive_name, attempt);
        if occupied(destination, &staging) {
            continue;
        }
        checkpoint(Checkpoint::NameChosen);
        let mut created = None;
        let mut losses = transfer::Losses::default();
        let mut on_created = |descriptor| record.record(&staging, descriptor, &mut created);

        let outcome = if live.kind == EntryKind::Directory {
            let source = sys::open_directory_no_symlinks(parent.descriptor(), &parent.name)
                .map_err(describe_copy)?;
            let result = archive::compress_tree(
                source,
                &parent.name,
                destination,
                &staging,
                &mut on_created,
                &mut losses,
                cancelled,
            )
            .and_then(|written| {
                let recovered = archive::verify_tree(destination, &staging, cancelled)?;
                if recovered != written {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "the archive did not read back as the bytes that went into it",
                    ));
                }
                archive::readable_as_tar(destination, &staging, cancelled)?;
                Ok(())
            });
            sys::close(source);
            result
        } else {
            let source = sys::openat_read_no_symlinks(parent.descriptor(), &parent.name)
                .map_err(describe_copy)?;
            let result = archive::compress_file(
                source,
                destination,
                &staging,
                &mut on_created,
                &mut losses,
                cancelled,
            )
            .and_then(|written| {
                let recovered = archive::verify_file(destination, &staging, cancelled)?;
                if recovered != written {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "the archive did not read back as the bytes that went into it",
                    ));
                }
                Ok(())
            });
            sys::close(source);
            result
        };

        return match settle_staging(
            destination,
            &staging,
            EntryKind::File,
            created,
            outcome,
            record,
        ) {
            Settled::Ready(staged) => Ok((staged, losses)),
            Settled::Taken => continue,
            Settled::Failed(stopped) => Err(stopped),
        };
    }
    Err((
        "internal-error",
        "No staging name was free in the destination directory.".to_owned(),
        Outcome::Failed,
    ))
}

struct MoveContext<'a> {
    destination: libc::c_int,
    destination_path: &'a [u8],
    home_trash: &'a [u8],
    disposition: SourceDisposition,
}

fn move_one(
    guard: &Guard,
    context: &MoveContext<'_>,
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
    if guard::is_within(&target.path, context.destination_path) {
        return refuse(
            "invalid-arguments",
            "The destination is inside the source, so copying there would write the copy into \
             what it is copying."
                .to_owned(),
            Outcome::Failed,
        );
    }

    if live.kind != EntryKind::File && live.kind != EntryKind::Directory {
        return refuse(
            "invalid-arguments",
            "Only a file or a directory can be moved to another disk.".to_owned(),
            Outcome::Failed,
        );
    }
    if let Err((code, message)) = disposable(guard, context, target, &parent, &live) {
        return refuse(code, message, Outcome::Failed);
    }

    if occupied(context.destination, &parent.name) {
        return refuse(
            "destination-exists",
            format!(
                "{} already holds something called '{}', and Disktop never publishes over \
                 anything.",
                String::from_utf8_lossy(context.destination_path),
                String::from_utf8_lossy(&parent.name),
            ),
            Outcome::Failed,
        );
    }

    let mut published = context.destination_path.to_vec();
    published.push(b'/');
    published.extend_from_slice(&parent.name);

    if let Err(error) = journal.record_intent(journal_id, position, &target.path, Some(&published))
    {
        return refuse(
            "journal-write-failed",
            format!("This item's intent could not be recorded, so it was not copied: {error}"),
            Outcome::Failed,
        );
    }

    if let Err((code, message)) = room_for(context.destination_path, target.reviewed_bytes) {
        return settle(
            journal,
            journal_id,
            position,
            target,
            refuse(code, message, Outcome::Failed),
        );
    }

    let staging = StagingRecord {
        journal,
        journal_id,
        position,
        directory: context.destination_path,
    };
    let (staged, losses) =
        match stage_copy(&parent, context.destination, &live, &staging, cancelled) {
            Ok(staged) => staged,
            Err((code, message, outcome)) => {
                return settle(
                    journal,
                    journal_id,
                    position,
                    target,
                    refuse(code, message, outcome),
                );
            }
        };

    publish_and_dispose(
        guard,
        context,
        &staging,
        target,
        &live,
        &staged,
        &parent.name,
        Output::Copy(losses),
        cancelled,
    )
}

fn disposable(
    guard: &Guard,
    context: &MoveContext<'_>,
    target: &Target,
    parent: &guard::ResolvedParent,
    live: &sys::Metadata,
) -> Result<(), (&'static str, String)> {
    match context.disposition {
        SourceDisposition::Permanent => removable_completely(parent),
        SourceDisposition::Trash => {
            trashable(guard, context.home_trash, &target.path, parent, live)
        }
    }
}

pub(super) enum Output {
    Copy(transfer::Losses),
    Archive(transfer::Losses),
}

pub(super) fn refused_loss(output: &Output, disposition: SourceDisposition) -> Option<Stopped> {
    if disposition == SourceDisposition::Trash {
        return None;
    }
    let (losses, holder, noun, action) = match output {
        Output::Copy(losses) => (losses, "destination", "copy", "move"),
        Output::Archive(losses) => (losses, "archive", "archive", "compression"),
    };
    let attributes = losses.attributes()?;
    Some((
        "metadata-incompatible",
        format!(
            "The {holder} cannot hold this source's {attributes}, so the {noun} was discarded \
             and the original was left alone rather than removed for good. A {action} that sends \
             the original to Trash keeps them there."
        ),
        Outcome::Failed,
    ))
}

#[allow(clippy::too_many_arguments)]
fn publish_and_dispose(
    guard: &Guard,
    context: &MoveContext<'_>,
    staging: &StagingRecord<'_>,
    target: &Target,
    live: &sys::Metadata,
    staged: &Staged,
    name: &[u8],
    output: Output,
    cancelled: &AtomicBool,
) -> ItemReport {
    let settled = |(code, message, outcome): Stopped| {
        settle(
            staging.journal,
            staging.journal_id,
            staging.position,
            target,
            ItemReport {
                path: target.path.clone(),
                outcome,
                reason: Some(code),
                message: Some(message),
                bytes: 0,
            },
        )
    };
    let abandoned = |stopped| settled(abandon(context.destination, staged, staging, stopped));

    checkpoint(Checkpoint::Staged);
    let (losses, noun, done, while_writing) = match &output {
        Output::Copy(losses) => (losses, "copy", "copied", "the copy was running"),
        Output::Archive(losses) => (
            losses,
            "archive",
            "compressed",
            "the archive was being written",
        ),
    };
    if let Err((code, message)) = still_as_reviewed(target, cancelled) {
        return abandoned((
            code,
            changed_while_staged(code, done, message),
            outcome_for(code),
        ));
    }
    if let Some(stopped) = refused_loss(&output, context.disposition) {
        return abandoned(stopped);
    }

    if let Err(error) =
        sys::renameat_no_replace(context.destination, &staged.name, context.destination, name)
    {
        let (code, message) = match error.raw_os_error() {
            Some(libc::EEXIST) | Some(libc::ENOTEMPTY) => (
                "destination-exists",
                format!(
                    "Something was created at the destination while {while_writing}, so the {noun} \
                     was discarded and the source left alone."
                ),
            ),
            Some(libc::EACCES) | Some(libc::EPERM) => (
                "permission-denied",
                format!("This user may not publish into the destination: {error}"),
            ),
            _ => (
                "internal-error",
                format!("The {noun} could not be published: {error}"),
            ),
        };
        return abandoned((code, message, Outcome::Failed));
    }
    staging.forget();
    if !sys::metadata_at(context.destination, name).is_ok_and(|published| staged.is(&published)) {
        return settled((
            "source-not-disposed",
            format!(
                "What is at the destination under '{}' is not the {noun} Disktop verified, so it \
                 was left there and the original was kept.",
                String::from_utf8_lossy(name),
            ),
            Outcome::Uncertain,
        ));
    }

    dispose_of_source(
        guard,
        context,
        staging.journal,
        staging.journal_id,
        staging.position,
        target,
        live,
        losses.describe(match output {
            Output::Copy(_) => "It was moved, but the copy",
            Output::Archive(_) => "It was compressed, but the archive",
        }),
    )
}

fn still_as_reviewed(
    target: &Target,
    cancelled: &AtomicBool,
) -> Result<(), (&'static str, String)> {
    let parent =
        guard::resolve_parent(&target.path).map_err(|refusal| (refusal.code, refusal.message))?;
    guard::revalidate(&parent, &target.expected)
        .map_err(|refusal| (refusal.code, refusal.message))?;
    subtree_unchanged(&parent, target, cancelled)
}

fn changed_while_staged(code: &str, what: &str, reason: String) -> String {
    if code == "cancelled" {
        return format!(
            "Stopped when the action was cancelled, after it was {what} and before anything was \
             published. What had been written was removed and the original was not touched."
        );
    }
    format!(
        "It changed while it was being {what}, so the output was discarded and nothing was published: {reason}"
    )
}

fn room_for(destination_path: &[u8], needed: u64) -> Result<(), (&'static str, String)> {
    let Some(available) = guard::free_bytes(destination_path) else {
        return Ok(());
    };
    if available >= needed {
        return Ok(());
    }
    Err((
        "no-space",
        format!(
            "{} has {available} bytes free and this needs about {needed}. Nothing was copied.",
            String::from_utf8_lossy(destination_path),
        ),
    ))
}

fn stage_copy(
    parent: &guard::ResolvedParent,
    destination: libc::c_int,
    live: &sys::Metadata,
    staging: &StagingRecord<'_>,
    cancelled: &AtomicBool,
) -> Result<(Staged, transfer::Losses), Stopped> {
    for attempt in 0..64u32 {
        let name = staging_name(&parent.name, attempt);
        if occupied(destination, &name) {
            continue;
        }
        checkpoint(Checkpoint::NameChosen);
        let mut created = None;
        let mut losses = transfer::Losses::default();
        let mut on_created = |descriptor| staging.record(&name, descriptor, &mut created);

        let outcome = if live.kind == EntryKind::Directory {
            let source = sys::open_directory_no_symlinks(parent.descriptor(), &parent.name)
                .map_err(describe_copy)?;
            let result = transfer::copy_tree(
                source,
                destination,
                &name,
                &mut on_created,
                &mut losses,
                cancelled,
            )
            .map(|_| ());
            sys::close(source);
            result
        } else {
            let source = sys::openat_read_no_symlinks(parent.descriptor(), &parent.name)
                .map_err(describe_copy)?;
            let result = transfer::copy_file(
                source,
                destination,
                &name,
                &mut on_created,
                &mut losses,
                cancelled,
            )
            .map(|_| ());
            sys::close(source);
            result
        };

        return match settle_staging(destination, &name, live.kind, created, outcome, staging) {
            Settled::Ready(staged) => Ok((staged, losses)),
            Settled::Taken => continue,
            Settled::Failed(stopped) => Err(stopped),
        };
    }
    Err((
        "internal-error",
        "No staging name was free in the destination directory.".to_owned(),
        Outcome::Failed,
    ))
}

pub(super) fn describe_copy(error: std::io::Error) -> Stopped {
    if transfer::is_cancelled(&error) {
        return (
            "cancelled",
            "Stopped when the action was cancelled. What had been written was removed, nothing \
             was published, and the original was not touched."
                .to_owned(),
            Outcome::Skipped,
        );
    }
    if crate::subtree::is_too_deep(&error) {
        return (
            "invalid-arguments",
            crate::subtree::TOO_DEEP.to_owned(),
            Outcome::Failed,
        );
    }
    let code = match error.raw_os_error() {
        Some(libc::ENOSPC) | Some(libc::EDQUOT) => "no-space",
        Some(libc::EACCES) | Some(libc::EPERM) => "permission-denied",
        Some(libc::EXDEV) => "different-filesystem",
        _ if error.kind() == std::io::ErrorKind::InvalidData => "content-changed",
        _ => "internal-error",
    };
    (
        code,
        format!("The copy did not complete, so nothing was published: {error}"),
        Outcome::Failed,
    )
}

#[allow(clippy::too_many_arguments)]
fn dispose_of_source(
    guard: &Guard,
    context: &MoveContext<'_>,
    journal: &Journal,
    journal_id: &str,
    position: u64,
    target: &Target,
    live: &sys::Metadata,
    note: Option<String>,
) -> ItemReport {
    let kept = |message: String| {
        settle(
            journal,
            journal_id,
            position,
            target,
            published_but_kept(target, message),
        )
    };
    let still_there = |reason: &str| {
        format!("{PUBLISHED} the original could not be dealt with, so it is still there: {reason}")
    };

    if let Err(error) = sys::fsync(context.destination) {
        return kept(format!(
            "{PUBLISHED} its name could not be made durable on the destination, so the original \
             was kept: {error}"
        ));
    }

    checkpoint(Checkpoint::Published);
    let parent = match guard::resolve_parent(&target.path) {
        Ok(parent) => parent,
        Err(refusal) => return kept(still_there(&refusal.message)),
    };

    if let Err(refusal) = guard::revalidate(&parent, &target.expected) {
        return kept(still_there(&refusal.message));
    }
    if let Err((_, message)) = subtree_unchanged(&parent, target, &NEVER_CANCELLED) {
        return kept(still_there(&message));
    }

    let removed = match context.disposition {
        SourceDisposition::Trash => {
            let destination =
                match choose_trash(guard, context.home_trash, &target.path, live.device) {
                    Ok(destination) => destination,
                    Err(refusal) => return kept(still_there(&refusal.message)),
                };
            let reserved = match reserve(&destination, &parent.name, &target.path) {
                Ok(reserved) => reserved,
                Err(refusal) => return kept(still_there(&refusal.message)),
            };

            let mut trashed = destination.files_path.clone();
            trashed.push(b'/');
            trashed.extend_from_slice(&reserved.name);
            if let Err(error) =
                journal.record_intent(journal_id, position, &target.path, Some(&trashed))
            {
                reserved.discard(&destination);
                return kept(still_there(&error.to_string()));
            }

            match move_into_trash(&parent, &destination, &reserved, live) {
                IntoTrash::Moved => Ok(()),
                IntoTrash::Refused(_, message, _) => Err(format!(
                    "{PUBLISHED} the original did not go to Trash as reviewed. {message}"
                )),
                IntoTrash::Failed(error) => Err(still_there(&error.to_string())),
            }
        }
        SourceDisposition::Permanent => {
            if let Err((_, message)) = removable_completely(&parent) {
                return kept(still_there(&message));
            }
            if let Err(error) = journal.record_intent(journal_id, position, &target.path, None) {
                return kept(still_there(&error.to_string()));
            }
            remove_entry(parent.descriptor(), &parent.name, live.kind).map_err(|error| {
                format!(
                    "{PUBLISHED} the original could not be removed completely, so part of it may \
                     still be there: {error}"
                )
            })
        }
    };

    match removed {
        Ok(()) => settle_move(
            journal,
            journal_id,
            position,
            target,
            target.reviewed_bytes,
            Some(Identity::from_metadata(live)),
            note,
        ),
        Err(message) => kept(message),
    }
}

const PUBLISHED: &str = "The output arrived and was verified, but";

fn published_but_kept(target: &Target, message: String) -> ItemReport {
    ItemReport {
        path: target.path.clone(),
        outcome: Outcome::Uncertain,
        reason: Some("source-not-disposed"),
        message: Some(message),
        bytes: 0,
    }
}
