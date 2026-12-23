use super::*;

pub fn run_empty_trash(
    request: &EmptyTrashRequest,
    report: &mut dyn FnMut(ItemReport),
    cancelled: &AtomicBool,
) -> Result<ActionSummary, ActionRefusal> {
    let targets: Vec<Target> = request
        .trash_directories
        .iter()
        .map(|(path, subtree)| Target {
            path: path.clone(),
            expected: UNCHECKED,
            reviewed_bytes: 0,
            subtree: Some(*subtree),
        })
        .collect();

    let home_trash = request.home_trash_directory.clone();
    run_action(
        Operation::EmptyTrash,
        &request.plan_id,
        &request.journal_directory,
        &targets,
        report,
        cancelled,
        |guard, journal, journal_id, position, target, cancelled| {
            empty_one(
                guard,
                &home_trash,
                journal,
                journal_id,
                position,
                target,
                cancelled,
            )
        },
    )
}

fn is_trash_location(guard: &Guard, home_trash: &[u8], path: &[u8]) -> bool {
    if path == home_trash {
        return true;
    }
    let Some(top) = guard.mount_point_for(path) else {
        return false;
    };
    let uid = uid_text();
    let mut below = top.clone();
    if below.last() != Some(&b'/') {
        below.push(b'/');
    }

    let mut owned = below.clone();
    owned.extend_from_slice(format!(".Trash-{uid}").as_bytes());
    let mut shared = below;
    shared.extend_from_slice(b".Trash/");
    shared.extend_from_slice(uid.as_bytes());

    path == owned.as_slice() || path == shared.as_slice()
}

fn empty_one(
    guard: &Guard,
    home_trash: &[u8],
    journal: &Journal,
    journal_id: &str,
    position: u64,
    target: &Target,
    cancelled: &AtomicBool,
) -> ItemReport {
    let refuse = |code: &'static str, message: String| ItemReport {
        path: target.path.clone(),
        outcome: Outcome::Failed,
        reason: Some(code),
        message: Some(message),
        bytes: 0,
    };

    if let Err(refusal) = guard.classify(&target.path) {
        return refuse(refusal.code, refusal.message);
    }
    if !is_trash_location(guard, home_trash, &target.path) {
        return refuse(
            "protected-path",
            "That is not one of this user's Trash directories. Only the home Trash and a \
             mount's own '.Trash/<uid>' or '.Trash-<uid>' can be emptied."
                .to_owned(),
        );
    }
    let parent = match guard::resolve_parent(&target.path) {
        Ok(parent) => parent,
        Err(refusal) => return refuse(refusal.code, refusal.message),
    };
    if let Err((code, message)) = subtree_unchanged(&parent, target, cancelled) {
        return ItemReport {
            path: target.path.clone(),
            outcome: outcome_for(code),
            reason: Some(code),
            message: Some(message),
            bytes: 0,
        };
    }
    let directory = match sys::open_directory_no_symlinks(parent.descriptor(), &parent.name) {
        Ok(descriptor) => descriptor,
        Err(error) => {
            return refuse(
                "no-safe-trash",
                format!("The Trash directory could not be opened: {error}"),
            );
        }
    };

    let shaped = ["files", "info"].iter().all(|name| {
        sys::metadata_at(directory, name.as_bytes())
            .map(|metadata| metadata.kind == EntryKind::Directory)
            .unwrap_or(false)
    });
    if !shaped {
        sys::close(directory);
        return refuse(
            "protected-path",
            "That directory holds no 'files' and 'info' pair, so it is not a Trash and nothing \
             in it was touched."
                .to_owned(),
        );
    }

    for half in [&b"files"[..], b"info"] {
        let found = match unremovable_inside(directory, half) {
            Ok(None) => continue,
            Ok(Some(found)) => cannot_remove_completely(&found),
            Err(error) => describe_removal(&error),
        };
        sys::close(directory);
        return refuse(found.0, found.1);
    }

    if let Err(error) = journal.record_intent(journal_id, position, &target.path, None) {
        sys::close(directory);
        return refuse(
            "journal-write-failed",
            format!("This item's intent could not be recorded, so it was not emptied: {error}"),
        );
    }

    let emptied = ["files", "info"]
        .iter()
        .try_for_each(|name| empty_directory(directory, name.as_bytes()));
    sys::close(directory);

    let report = match emptied {
        Ok(()) => ItemReport {
            path: target.path.clone(),
            outcome: Outcome::Completed,
            reason: None,
            message: None,
            bytes: 0,
        },
        Err(error) => {
            let (code, message) = describe_removal(&error);
            ItemReport {
                path: target.path.clone(),
                outcome: Outcome::Failed,
                reason: Some(code),
                message: Some(message),
                bytes: 0,
            }
        }
    };

    settle(journal, journal_id, position, target, report)
}
