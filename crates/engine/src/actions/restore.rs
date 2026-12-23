use super::*;

pub fn run_restore(
    request: &RestoreRequest,
    report: &mut dyn FnMut(ItemReport),
    cancelled: &AtomicBool,
) -> Result<ActionSummary, ActionRefusal> {
    let journal = Journal::open(&request.journal_directory).map_err(|error| {
        ActionRefusal::new(
            "journal-write-failed",
            format!("The action journal could not be opened: {error}"),
        )
    })?;

    let record = journal
        .get(&request.journal_id)
        .map_err(|error| {
            ActionRefusal::new(
                "journal-write-failed",
                format!("The action journal could not be read: {error}"),
            )
        })?
        .ok_or_else(|| {
            ActionRefusal::new(
                "unknown-request",
                "No action with that ID is in the journal.",
            )
        })?;

    if !matches!(
        record.operation.as_str(),
        "trash" | "copy-move" | "compress"
    ) {
        return Err(ActionRefusal::new(
            "invalid-arguments",
            format!(
                "A '{}' action moved nothing to Trash, so there is nothing to put back.",
                record.operation
            ),
        ));
    }
    if record.state == State::InProgress || record.state == State::Uncertain {
        return Err(ActionRefusal::new(
            "invalid-arguments",
            "That action has not been resolved yet. Reconcile the journal before undoing it.",
        ));
    }

    let restorable: Vec<&crate::journal::ItemRecord> = record
        .items
        .iter()
        .filter(|item| item.outcome == Outcome::Completed && item.destination.is_some())
        .collect();
    let targets: Vec<Target> = restorable
        .iter()
        .map(|item| Target {
            path: item.path.clone(),
            expected: UNCHECKED,
            reviewed_bytes: item.bytes,
            subtree: None,
        })
        .collect();
    let destinations: Vec<(Vec<u8>, Option<Identity>)> = restorable
        .iter()
        .map(|item| (item.destination.clone().unwrap_or_default(), item.identity))
        .collect();

    run_action(
        Operation::Restore,
        &record.plan_id,
        &request.journal_directory,
        &targets,
        report,
        cancelled,
        |guard, journal, journal_id, position, target, _cancelled| {
            let (from, identity) = destinations
                .get(position as usize)
                .cloned()
                .unwrap_or_default();
            restore_one(
                guard, journal, journal_id, position, target, &from, identity,
            )
        },
    )
}

fn restore_one(
    guard: &Guard,
    journal: &Journal,
    journal_id: &str,
    position: u64,
    target: &Target,
    from: &[u8],
    identity: Option<Identity>,
) -> ItemReport {
    let refuse = |code, message, outcome| refused(target, code, message, outcome);

    if let Err(refusal) = guard.classify(&target.path) {
        return refuse(refusal.code, refusal.message, Outcome::Failed);
    }
    let source = match guard::resolve_parent(from) {
        Ok(source) => source,
        Err(refusal) => {
            let outcome = outcome_for(refusal.code);
            return refuse(
                refusal.code,
                format!(
                    "What Trash was holding could not be reached: {}",
                    refusal.message
                ),
                outcome,
            );
        }
    };
    let Ok(held) = sys::metadata_at(source.descriptor(), &source.name) else {
        return refuse(
            "changed-target",
            "Trash no longer holds this item, so there is nothing to put back.".to_owned(),
            Outcome::Skipped,
        );
    };
    match identity {
        Some(recorded) if recorded.unchanged(&held) => {}
        Some(_) => {
            return refuse(
                "changed-target",
                "Something else is under that name in Trash now, so it was left alone.".to_owned(),
                Outcome::Skipped,
            );
        }
        None => {
            return refuse(
                "changed-target",
                "This action predates Disktop recording a complete fingerprint, so what is in Trash \
                 cannot be identified and was left alone."
                    .to_owned(),
                Outcome::Skipped,
            );
        }
    }

    let parent_metadata = match sys::metadata_of(source.descriptor()) {
        Ok(metadata) => metadata,
        Err(error) => {
            return refuse(
                "permission-denied",
                format!("Trash could not be read: {error}"),
                Outcome::Failed,
            );
        }
    };
    if parent_metadata.writable_by_anyone_without_sticky {
        return refuse(
            "unsafe-parent",
            "The Trash holding this item can be written by any user and is not sticky, so it \
             was left alone."
                .to_owned(),
            Outcome::Failed,
        );
    }
    let destination = match guard::resolve_parent(&target.path) {
        Ok(destination) => destination,
        Err(refusal) => {
            let outcome = outcome_for(refusal.code);
            return refuse(
                refusal.code,
                format!(
                    "The original location could not be reached: {}",
                    refusal.message
                ),
                outcome,
            );
        }
    };

    if let Err(error) = journal.record_intent(journal_id, position, &target.path, Some(from)) {
        return refuse(
            "journal-write-failed",
            format!("This item's intent could not be recorded, so it was not moved: {error}"),
            Outcome::Failed,
        );
    }

    checkpoint(Checkpoint::Restoring);
    let moved = sys::renameat_no_replace(
        source.descriptor(),
        &source.name,
        destination.descriptor(),
        &destination.name,
    );

    let report = match moved {
        Ok(())
            if !sys::metadata_at(destination.descriptor(), &destination.name).is_ok_and(
                |arrived| identity.is_some_and(|recorded| recorded.unchanged(&arrived)),
            ) =>
        {
            let rolled_back = sys::renameat_no_replace(
                destination.descriptor(),
                &destination.name,
                source.descriptor(),
                &source.name,
            )
            .and_then(|()| make_rename_durable(source.descriptor(), destination.descriptor()));
            match rolled_back {
                Ok(()) => refuse("changed-target", "The item in Trash was replaced just before restoration, so its replacement was put back in Trash and the original location was left empty.".to_owned(), Outcome::Skipped),
                Err(error) => refuse("changed-target", format!("The item in Trash changed just before restoration and could not be put back. Check the original location and Trash before retrying: {error}"), Outcome::Uncertain),
            }
        }
        Ok(()) => match make_rename_durable(destination.descriptor(), source.descriptor()) {
            Ok(()) => {
                remove_trash_metadata(from);
                ItemReport {
                    path: target.path.clone(),
                    outcome: Outcome::Completed,
                    reason: None,
                    message: None,
                    bytes: target.reviewed_bytes,
                }
            }
            Err(error) => ItemReport {
                path: target.path.clone(),
                outcome: Outcome::Uncertain,
                reason: Some("internal-error"),
                message: Some(format!(
                    "It was put back, but the move could not be made durable, so a power cut \
                     could still leave it in Trash: {error}"
                )),
                bytes: 0,
            },
        },
        Err(error) => {
            let (code, message, outcome) = match error.raw_os_error() {
                Some(libc::EEXIST) | Some(libc::ENOTEMPTY) => (
                    "changed-target",
                    "Something else is at the original path now, so it was left alone.".to_owned(),
                    Outcome::Skipped,
                ),
                Some(libc::ENOENT) => (
                    "changed-target",
                    "Trash no longer holds this item, so there is nothing to put back.".to_owned(),
                    Outcome::Skipped,
                ),
                Some(libc::EXDEV) => (
                    "unsupported-filesystem",
                    "Trash and the original location are on different filesystems now.".to_owned(),
                    Outcome::Failed,
                ),
                _ => (
                    "internal-error",
                    format!("The move out of Trash failed: {error}"),
                    Outcome::Failed,
                ),
            };
            ItemReport {
                path: target.path.clone(),
                outcome,
                reason: Some(code),
                message: Some(message),
                bytes: 0,
            }
        }
    };

    settle(journal, journal_id, position, target, report)
}

fn remove_trash_metadata(trashed: &[u8]) {
    let Some(name) = trashed.rsplit(|byte| *byte == b'/').next() else {
        return;
    };
    let files = parent_path(trashed);
    if !files.ends_with(b"/files") {
        return;
    }
    let mut info = files[..files.len() - b"files".len()].to_vec();
    info.extend_from_slice(b"info/");
    info.extend_from_slice(name);
    info.extend_from_slice(b".trashinfo");

    if let Ok(parent) = guard::resolve_parent(&info) {
        let _ = sys::unlinkat(parent.descriptor(), &parent.name, false);
    }
}
