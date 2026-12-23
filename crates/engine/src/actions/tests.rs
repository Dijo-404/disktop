use super::relocate::{Output, refused_loss};
use super::*;
use crate::testing::Sandbox;
use crate::transfer;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

fn joined(sandbox: &Sandbox, relative: &[u8]) -> Vec<u8> {
    let mut path = sandbox.bytes();
    path.push(b'/');
    path.extend_from_slice(relative);
    path
}

fn reviewed(path: &[u8], reviewed_bytes: u64) -> Target {
    let parent = guard::resolve_parent(path).expect("the path resolves");
    let live = sys::metadata_at(parent.descriptor(), &parent.name).expect("it is there");
    let subtree = (live.kind == EntryKind::Directory).then(|| {
        crate::subtree::digest(parent.descriptor(), &parent.name, &NEVER_CANCELLED).unwrap_or(
            crate::subtree::Subtree {
                entries: 0,
                digest: [0; 32],
            },
        )
    });
    Target {
        path: path.to_vec(),
        expected: Fingerprint {
            device: live.device,
            inode: live.inode,
            mount_id: live.mount_id,
            kind: live.kind,
            apparent_bytes: live.apparent_bytes,
            modified_nanoseconds: live.modified_nanoseconds,
        },
        reviewed_bytes,
        subtree,
    }
}

fn on_a_worker<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .spawn(work)
        .unwrap()
        .join()
        .expect("the action returned rather than crashing")
}

fn collect(
    run: impl FnOnce(&mut dyn FnMut(ItemReport)) -> Result<ActionSummary, ActionRefusal>,
) -> (Result<ActionSummary, ActionRefusal>, Vec<ItemReport>) {
    let mut items = Vec::new();
    let summary = run(&mut |item| items.push(item));
    (summary, items)
}

fn bottom_exists(sandbox: &Sandbox, relative: &[u8], levels: usize) -> bool {
    let mut path = joined(sandbox, relative);
    let mut descriptor = sys::open_root(&path).expect("the top of the chain");
    for _ in 0..levels {
        let Ok(next) = sys::open_child_directory(descriptor, b"d", false) else {
            sys::close(descriptor);
            return false;
        };
        sys::close(descriptor);
        descriptor = next;
    }
    let found = sys::metadata_at(descriptor, b"bottom").is_ok();
    sys::close(descriptor);
    path.clear();
    found
}

#[test]
fn erasing_a_tree_ten_thousand_levels_deep_refuses_and_leaves_it_whole() {
    crate::testing::raise_descriptor_limit();
    let sandbox = Sandbox::new("erase-very-deep");
    sandbox.directory(b"state");
    sandbox.deep_directory(b"tree", 10_000);
    let request = EraseRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        targets: vec![reviewed(&joined(&sandbox, b"tree"), 0)],
    };

    let (summary, items) =
        on_a_worker(move || collect(|report| run_erase(&request, report, &AtomicBool::new(false))));

    let summary = summary.ok().expect("the action ran");
    assert_eq!(summary.completed, 0);
    assert_eq!(items[0].outcome, Outcome::Failed);
    assert_eq!(items[0].reason, Some("invalid-arguments"));
    assert!(
        bottom_exists(&sandbox, b"tree", 10_000),
        "nothing was removed"
    );
}

#[test]
fn a_tree_as_deep_as_the_limit_is_erased_completely() {
    crate::testing::raise_descriptor_limit();
    let sandbox = Sandbox::new("erase-at-limit");
    sandbox.directory(b"state");
    sandbox.deep_directory(b"tree", crate::subtree::MAX_DEPTH);
    let request = EraseRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        targets: vec![reviewed(&joined(&sandbox, b"tree"), 0)],
    };

    let (summary, items) =
        on_a_worker(move || collect(|report| run_erase(&request, report, &AtomicBool::new(false))));

    assert_eq!(
        summary.ok().expect("the action ran").completed,
        1,
        "{:?}",
        items[0].message
    );
    assert!(!sandbox.path().join("tree").exists());
}

#[test]
fn a_removal_that_meets_a_tree_deeper_than_the_limit_stops_without_crashing() {
    crate::testing::raise_descriptor_limit();
    let sandbox = Sandbox::new("remove-past-limit");
    sandbox.deep_directory(b"tree", crate::subtree::MAX_DEPTH + 5);
    let root = sandbox.bytes();
    let outcome = on_a_worker(move || {
        let parent = sys::open_root(&root).unwrap();
        let outcome = remove_entry(parent, b"tree", EntryKind::Directory);
        sys::close(parent);
        outcome
    });
    let error = outcome.expect_err("too deep to remove");
    assert!(crate::subtree::is_too_deep(&error), "{error}");
    assert_eq!(describe_removal(&error).0, "invalid-arguments");
}

#[test]
fn a_tree_as_deep_as_the_limit_is_moved_and_compressed_whole() {
    crate::testing::raise_descriptor_limit();
    let sandbox = Sandbox::new("move-at-limit");
    sandbox.directory(b"state");
    sandbox.directory(b"elsewhere");
    sandbox.deep_directory(b"moved", crate::subtree::MAX_DEPTH);
    sandbox.deep_directory(b"packed", crate::subtree::MAX_DEPTH);
    let state = sandbox.path().join("state");
    let moving = CopyMoveRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: state.clone(),
        home_trash_directory: joined(&sandbox, b"trash-home"),
        destination_directory: joined(&sandbox, b"elsewhere"),
        source_disposition: SourceDisposition::Permanent,
        targets: vec![reviewed(&joined(&sandbox, b"moved/d"), 0)],
    };
    let packing = CompressRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: state,
        home_trash_directory: joined(&sandbox, b"trash-home"),
        destination_directory: Vec::new(),
        source_disposition: SourceDisposition::Permanent,
        targets: vec![reviewed(&joined(&sandbox, b"packed/d"), 0)],
    };

    let ((moved, move_items), (packed, pack_items)) = on_a_worker(move || {
        (
            collect(|report| run_copy_move(&moving, report, &AtomicBool::new(false))),
            collect(|report| run_compress(&packing, report, &AtomicBool::new(false))),
        )
    });

    assert_eq!(
        moved.ok().expect("the move ran").completed,
        1,
        "{:?}",
        move_items[0].message
    );
    assert!(
        bottom_exists(&sandbox, b"elsewhere", crate::subtree::MAX_DEPTH),
        "the bottom of the tree arrived"
    );
    assert!(!sandbox.path().join("moved/d").exists());
    assert_eq!(
        packed.ok().expect("the compress ran").completed,
        1,
        "{:?}",
        pack_items[0].message
    );
    assert!(sandbox.path().join("packed/d.tar.zst").exists());
}

#[test]
fn a_removal_never_descends_into_another_filesystem() {
    let root = sys::open_root(b"/").unwrap();
    let crossing = open_for_removal(root, b"proc");
    sys::close(root);
    assert_eq!(
        crossing.err().and_then(|error| error.raw_os_error()),
        Some(libc::EXDEV),
        "/proc is its own mount, so a removal walk must refuse to enter it"
    );

    let sandbox = Sandbox::new("removal-same-filesystem");
    sandbox.directory(b"inner");
    let parent = sys::open_root(&sandbox.bytes()).unwrap();
    let inner =
        open_for_removal(parent, b"inner").expect("a directory on the same filesystem opens");
    sys::close(inner);
    sys::close(parent);
}

fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o7777
}

fn moving(sandbox: &Sandbox, relative: &[u8], disposition: SourceDisposition) -> CopyMoveRequest {
    CopyMoveRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        home_trash_directory: joined(sandbox, b"trash-home"),
        destination_directory: joined(sandbox, b"elsewhere"),
        source_disposition: disposition,
        targets: vec![reviewed(&joined(sandbox, relative), 0)],
    }
}

#[test]
fn a_tree_holding_a_read_only_directory_is_moved_with_its_modes() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let sandbox = Sandbox::new("move-read-only");
    sandbox.directory(b"state");
    sandbox.directory(b"elsewhere");
    sandbox.directory(b"work/tree/ro/inner");
    sandbox.file(b"work/tree/ro/file", 300);
    sandbox.file(b"work/tree/ro/inner/deeper", 200);
    sandbox.chmod(b"work/tree/ro", 0o555);
    sandbox.chmod(b"work/tree", 0o750);
    let request = moving(&sandbox, b"work/tree", SourceDisposition::Trash);

    let (summary, items) =
        collect(|report| run_copy_move(&request, report, &AtomicBool::new(false)));

    assert_eq!(
        summary.ok().expect("the move ran").completed,
        1,
        "{:?}",
        items[0].message
    );
    let arrived = sandbox.path().join("elsewhere/tree");
    assert_eq!(mode(&arrived), 0o750, "the top keeps its mode");
    assert_eq!(mode(&arrived.join("ro")), 0o555, "so does the one inside");
    assert_eq!(std::fs::read(arrived.join("ro/file")).unwrap().len(), 300);
    assert_eq!(
        std::fs::read(arrived.join("ro/inner/deeper"))
            .unwrap()
            .len(),
        200
    );
}

fn staged_as(name: &str, attempt: u32) -> String {
    format!("{name}.disktop-partial-{}-{attempt}", std::process::id())
}

#[test]
fn a_directory_somebody_puts_at_the_staging_name_is_neither_used_nor_removed() {
    let sandbox = Sandbox::new("staging-taken-directory");
    sandbox.directory(b"state");
    sandbox.directory(b"elsewhere");
    sandbox.directory(b"work/tree");
    sandbox.file(b"work/tree/mine", 100);
    let request = moving(&sandbox, b"work/tree", SourceDisposition::Trash);

    let theirs = sandbox.path().join("elsewhere").join(staged_as("tree", 0));
    let planted = theirs.clone();
    at_checkpoint(move |at| {
        if at == Checkpoint::NameChosen && !planted.exists() {
            std::fs::create_dir(&planted).unwrap();
            std::fs::write(planted.join("theirs"), b"not Disktop's").unwrap();
        }
    });
    let (summary, items) =
        collect(|report| run_copy_move(&request, report, &AtomicBool::new(false)));

    assert_eq!(
        summary.ok().expect("the move ran").completed,
        1,
        "{:?}",
        items[0].message
    );
    assert_eq!(
        std::fs::read(theirs.join("theirs")).unwrap(),
        b"not Disktop's",
        "what somebody else made is still there, untouched",
    );
    let published = sandbox.path().join("elsewhere/tree");
    assert!(published.join("mine").exists());
    assert!(
        !published.join("theirs").exists(),
        "their file was not published as part of the copy"
    );
}

#[test]
fn a_file_somebody_puts_at_the_staging_name_is_not_removed() {
    let sandbox = Sandbox::new("staging-taken-file");
    sandbox.directory(b"state");
    sandbox.directory(b"elsewhere");
    sandbox.directory(b"work");
    sandbox.file(b"work/data.bin", 4096);
    let request = moving(&sandbox, b"work/data.bin", SourceDisposition::Trash);

    let theirs = sandbox
        .path()
        .join("elsewhere")
        .join(staged_as("data.bin", 0));
    let planted = theirs.clone();
    at_checkpoint(move |at| {
        if at == Checkpoint::NameChosen && !planted.exists() {
            std::fs::write(&planted, b"not Disktop's").unwrap();
        }
    });
    let (summary, items) =
        collect(|report| run_copy_move(&request, report, &AtomicBool::new(false)));

    assert_eq!(
        summary.ok().expect("the move ran").completed,
        1,
        "{:?}",
        items[0].message
    );
    assert_eq!(std::fs::read(&theirs).unwrap(), b"not Disktop's");
    assert_eq!(
        std::fs::read(sandbox.path().join("elsewhere/data.bin"))
            .unwrap()
            .len(),
        4096
    );
}

fn published_durably_before_the_source_was_touched(
    events: &[sys::trace::Event],
    destination: &std::path::Path,
    name: &[u8],
) -> bool {
    use std::os::unix::fs::MetadataExt;
    use sys::trace::Event;
    let directory = std::fs::metadata(destination).unwrap().ino();
    let Some(published) = events
        .iter()
        .position(|event| *event == Event::Rename { to: name.to_vec() })
    else {
        panic!("nothing was published as {name:?}: {events:?}");
    };
    let after = &events[published + 1..];
    let synced = after
        .iter()
        .position(|event| *event == Event::Fsync { inode: directory });
    let touched = after
        .iter()
        .position(|event| matches!(event, Event::Unlink { .. } | Event::Rename { .. }));
    matches!((synced, touched), (Some(synced), Some(touched)) if synced < touched)
}

#[test]
fn a_published_output_is_durable_before_its_source_is_touched() {
    for (disposition, label) in [
        (SourceDisposition::Permanent, "permanent"),
        (SourceDisposition::Trash, "trash"),
    ] {
        let sandbox = Sandbox::new(&format!("durable-move-{label}"));
        sandbox.directory(b"state");
        sandbox.directory(b"elsewhere");
        sandbox.directory(b"work/tree/inner");
        sandbox.file(b"work/data.bin", 4096);
        sandbox.file(b"work/tree/inner/file", 512);
        let mut request = moving(&sandbox, b"work/data.bin", disposition);
        request
            .targets
            .push(reviewed(&joined(&sandbox, b"work/tree"), 0));

        sys::trace::start();
        let (summary, items) =
            collect(|report| run_copy_move(&request, report, &AtomicBool::new(false)));
        let events = sys::trace::take();
        assert_eq!(
            summary.ok().expect("the move ran").completed,
            2,
            "{:?}",
            items.iter().map(|item| &item.message).collect::<Vec<_>>()
        );

        let destination = sandbox.path().join("elsewhere");
        for name in [&b"data.bin"[..], b"tree"] {
            assert!(
                published_durably_before_the_source_was_touched(&events, &destination, name),
                "{label}: {:?} was published and its source touched with no fsync of the \
                     destination in between: {events:?}",
                String::from_utf8_lossy(name),
            );
        }
    }
}

#[test]
fn a_published_archive_is_durable_before_its_source_is_touched() {
    let sandbox = Sandbox::new("durable-compress");
    sandbox.directory(b"state");
    sandbox.directory(b"elsewhere");
    sandbox.directory(b"work");
    sandbox.file(b"work/data.bin", 4096);
    let request = CompressRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        home_trash_directory: joined(&sandbox, b"trash-home"),
        destination_directory: joined(&sandbox, b"elsewhere"),
        source_disposition: SourceDisposition::Permanent,
        targets: vec![reviewed(&joined(&sandbox, b"work/data.bin"), 0)],
    };

    sys::trace::start();
    let (summary, items) =
        collect(|report| run_compress(&request, report, &AtomicBool::new(false)));
    let events = sys::trace::take();
    assert_eq!(
        summary.ok().expect("the compress ran").completed,
        1,
        "{:?}",
        items[0].message
    );
    assert!(published_durably_before_the_source_was_touched(
        &events,
        &sandbox.path().join("elsewhere"),
        b"data.bin.zst",
    ));
}

fn append_to(path: &std::path::Path, bytes: &[u8]) {
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

#[test]
fn a_source_that_changed_while_it_was_copied_is_never_published() {
    let sandbox = Sandbox::new("changed-before-publish");
    sandbox.directory(b"state");
    sandbox.directory(b"elsewhere");
    sandbox.directory(b"work/tree");
    sandbox.file(b"work/data.bin", 4096);
    sandbox.file(b"work/tree/inner.bin", 4096);
    let mut request = moving(&sandbox, b"work/data.bin", SourceDisposition::Permanent);
    request
        .targets
        .push(reviewed(&joined(&sandbox, b"work/tree"), 0));

    let file = sandbox.path().join("work/data.bin");
    let inner = sandbox.path().join("work/tree/inner.bin");
    let mut changes = vec![inner, file];
    at_checkpoint(move |at| {
        if at == Checkpoint::Staged
            && let Some(path) = changes.pop()
        {
            append_to(&path, b"written during the copy");
        }
    });
    let (summary, items) =
        collect(|report| run_copy_move(&request, report, &AtomicBool::new(false)));
    summary.ok().expect("the move ran");

    for item in &items {
        assert_eq!(item.outcome, Outcome::Skipped, "{:?}", item.message);
        assert_eq!(item.reason, Some("changed-target"));
    }
    let arrived: Vec<_> = std::fs::read_dir(sandbox.path().join("elsewhere"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert!(arrived.is_empty(), "nothing was published: {arrived:?}");
    assert_eq!(
        std::fs::read(sandbox.path().join("work/data.bin"))
            .unwrap()
            .len(),
        4096 + 23
    );
}

#[test]
fn a_source_that_changed_while_it_was_compressed_is_never_published() {
    let sandbox = Sandbox::new("changed-before-archive");
    sandbox.directory(b"state");
    sandbox.directory(b"work");
    sandbox.file(b"work/data.bin", 4096);
    let request = CompressRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        home_trash_directory: joined(&sandbox, b"trash-home"),
        destination_directory: Vec::new(),
        source_disposition: SourceDisposition::Permanent,
        targets: vec![reviewed(&joined(&sandbox, b"work/data.bin"), 0)],
    };

    let file = sandbox.path().join("work/data.bin");
    at_checkpoint(move |at| {
        if at == Checkpoint::Staged {
            append_to(&file, b"written during the compression");
        }
    });
    let (summary, items) =
        collect(|report| run_compress(&request, report, &AtomicBool::new(false)));
    summary.ok().expect("the compress ran");

    assert_eq!(items[0].outcome, Outcome::Skipped, "{:?}", items[0].message);
    let left: Vec<_> = std::fs::read_dir(sandbox.path().join("work"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert_eq!(
        left,
        vec![std::ffi::OsString::from("data.bin")],
        "no archive, staged or published"
    );
}

#[test]
fn a_file_saved_over_just_before_its_move_to_trash_stays_where_it_was() {
    let sandbox = Sandbox::new("trash-saved-over");
    sandbox.directory(b"state");
    sandbox.directory(b"work");
    std::fs::write(sandbox.path().join("work/notes.txt"), b"reviewed").unwrap();
    let request = TrashRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        home_trash_directory: joined(&sandbox, b"trash-home"),
        targets: vec![reviewed(&joined(&sandbox, b"work/notes.txt"), 8)],
    };

    let work = sandbox.path().join("work");
    at_checkpoint(move |at| {
        if at == Checkpoint::Reserved {
            std::fs::write(work.join("notes.txt.new"), b"saved since").unwrap();
            std::fs::rename(work.join("notes.txt.new"), work.join("notes.txt")).unwrap();
        }
    });
    let (summary, items) = collect(|report| run_trash(&request, report, &AtomicBool::new(false)));
    let summary = summary.ok().expect("the action ran");

    assert_eq!(items[0].outcome, Outcome::Skipped, "{:?}", items[0].message);
    assert_eq!(items[0].reason, Some("changed-target"));
    assert_eq!(summary.bytes_moved_to_trash, 0);
    assert_eq!(
        std::fs::read(sandbox.path().join("work/notes.txt")).unwrap(),
        b"saved since",
        "the saved file is back under its own name",
    );
    for half in ["files", "info"] {
        let held: Vec<_> = std::fs::read_dir(sandbox.path().join("trash-home").join(half))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert!(held.is_empty(), "Trash {half} holds {held:?}");
    }
}

fn renamed_durably(
    events: &[sys::trace::Event],
    name: &[u8],
    directories: [&std::path::Path; 2],
) -> bool {
    use std::os::unix::fs::MetadataExt;
    use sys::trace::Event;
    let Some(renamed) = events
        .iter()
        .position(|event| *event == Event::Rename { to: name.to_vec() })
    else {
        panic!("nothing was renamed to {name:?}: {events:?}");
    };
    let after = &events[renamed + 1..];
    let next = after
        .iter()
        .position(|event| matches!(event, Event::Unlink { .. } | Event::Rename { .. }))
        .unwrap_or(after.len());
    directories.iter().all(|directory| {
        let inode = std::fs::metadata(directory).unwrap().ino();
        after[..next].contains(&Event::Fsync { inode })
    })
}

#[test]
fn a_move_into_trash_and_back_is_durable_before_it_is_recorded() {
    let sandbox = Sandbox::new("trash-durable");
    sandbox.directory(b"state");
    sandbox.directory(b"work");
    sandbox.file(b"work/notes.txt", 64);
    let request = TrashRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        home_trash_directory: joined(&sandbox, b"trash-home"),
        targets: vec![reviewed(&joined(&sandbox, b"work/notes.txt"), 64)],
    };

    sys::trace::start();
    let (summary, items) = collect(|report| run_trash(&request, report, &AtomicBool::new(false)));
    let events = sys::trace::take();
    let summary = summary.ok().expect("the action ran");
    assert_eq!(
        items[0].outcome,
        Outcome::Completed,
        "{:?}",
        items[0].message
    );
    let work = sandbox.path().join("work");
    let files = sandbox.path().join("trash-home/files");
    assert!(
        renamed_durably(&events, b"notes.txt", [&files, &work]),
        "the move into Trash was journalled with neither directory fsynced: {events:?}",
    );

    let restore = RestoreRequest {
        journal_directory: sandbox.path().join("state"),
        journal_id: summary.journal_id,
    };
    sys::trace::start();
    let (restored, items) =
        collect(|report| run_restore(&restore, report, &AtomicBool::new(false)));
    let events = sys::trace::take();
    assert_eq!(
        restored.ok().expect("the undo ran").completed,
        1,
        "{:?}",
        items[0].message
    );
    assert!(
        renamed_durably(&events, b"notes.txt", [&work, &files]),
        "the move out of Trash was journalled with neither directory fsynced: {events:?}",
    );
}

fn longest_name(extension: &str) -> Vec<u8> {
    let mut name = String::new();
    while name.len() + "é".len() + extension.len() <= 255 {
        name.push('é');
    }
    name.push_str(extension);
    name.into_bytes()
}

fn under_work(name: &[u8]) -> Vec<u8> {
    let mut relative = b"work/".to_vec();
    relative.extend_from_slice(name);
    relative
}

#[test]
fn a_file_whose_name_is_as_long_as_allowed_goes_to_trash_and_comes_back() {
    let sandbox = Sandbox::new("trash-long-name");
    sandbox.directory(b"state");
    sandbox.directory(b"work");
    let name = longest_name(".txt");
    assert!(name.len() > 250);
    sandbox.file(&under_work(&name), 64);
    let request = TrashRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        home_trash_directory: joined(&sandbox, b"trash-home"),
        targets: vec![reviewed(&joined(&sandbox, &under_work(&name)), 64)],
    };

    let (summary, items) = collect(|report| run_trash(&request, report, &AtomicBool::new(false)));
    let summary = summary.ok().expect("the action ran");
    assert_eq!(
        items[0].outcome,
        Outcome::Completed,
        "{:?}",
        items[0].message
    );

    let held: Vec<_> = std::fs::read_dir(sandbox.path().join("trash-home/files"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().into_vec())
        .collect();
    assert_eq!(held.len(), 1);
    assert!(
        std::str::from_utf8(&held[0]).is_ok(),
        "a shortened name is not cut through a character"
    );
    let mut info = held[0].clone();
    info.extend_from_slice(b".trashinfo");
    assert!(
        sandbox
            .path()
            .join("trash-home/info")
            .join(std::ffi::OsStr::from_bytes(&info))
            .exists()
    );

    let restore = RestoreRequest {
        journal_directory: sandbox.path().join("state"),
        journal_id: summary.journal_id,
    };
    let (restored, items) =
        collect(|report| run_restore(&restore, report, &AtomicBool::new(false)));
    assert_eq!(
        restored.ok().expect("the undo ran").completed,
        1,
        "{:?}",
        items[0].message
    );
    assert!(
        sandbox
            .path()
            .join("work")
            .join(std::ffi::OsStr::from_bytes(&name))
            .exists(),
        "it is back under its whole name"
    );
}

#[test]
fn a_file_whose_name_is_as_long_as_allowed_can_be_moved() {
    let sandbox = Sandbox::new("move-long-name");
    sandbox.directory(b"state");
    sandbox.directory(b"elsewhere");
    sandbox.directory(b"work");
    let name = longest_name(".bin");
    sandbox.file(&under_work(&name), 4096);
    let request = moving(&sandbox, &under_work(&name), SourceDisposition::Permanent);

    let (summary, items) =
        collect(|report| run_copy_move(&request, report, &AtomicBool::new(false)));
    assert_eq!(
        summary.ok().expect("the move ran").completed,
        1,
        "{:?}",
        items[0].message
    );
    let arrived = sandbox
        .path()
        .join("elsewhere")
        .join(std::ffi::OsStr::from_bytes(&name));
    assert_eq!(std::fs::read(arrived).unwrap().len(), 4096);
}

#[test]
fn a_long_name_is_compressed_when_its_archive_name_fits_and_refused_when_not() {
    let sandbox = Sandbox::new("compress-long-name");
    sandbox.directory(b"state");
    sandbox.directory(b"work");
    let fits = vec![b'f'; 250];
    let too_long = vec![b'g'; 253];
    sandbox.file(&under_work(&fits), 4096);
    sandbox.file(&under_work(&too_long), 4096);
    let request = CompressRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        home_trash_directory: joined(&sandbox, b"trash-home"),
        destination_directory: Vec::new(),
        source_disposition: SourceDisposition::Permanent,
        targets: vec![
            reviewed(&joined(&sandbox, &under_work(&fits)), 4096),
            reviewed(&joined(&sandbox, &under_work(&too_long)), 4096),
        ],
    };

    let (summary, items) =
        collect(|report| run_compress(&request, report, &AtomicBool::new(false)));
    summary.ok().expect("the compress ran");

    assert_eq!(
        items[0].outcome,
        Outcome::Completed,
        "{:?}",
        items[0].message
    );
    let mut archive = fits.clone();
    archive.extend_from_slice(b".zst");
    assert!(
        sandbox
            .path()
            .join("work")
            .join(std::ffi::OsStr::from_bytes(&archive))
            .exists()
    );
    assert_eq!(items[1].outcome, Outcome::Failed);
    assert_eq!(items[1].reason, Some("invalid-arguments"));
    assert!(
        items[1].message.as_deref().unwrap().contains("name"),
        "{:?}",
        items[1].message
    );
    assert!(
        sandbox
            .path()
            .join("work")
            .join(std::ffi::OsStr::from_bytes(&too_long))
            .exists(),
        "the source was left alone"
    );
    let staged: Vec<_> = std::fs::read_dir(sandbox.path().join("work"))
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .contains(".disktop-partial")
        })
        .collect();
    assert!(staged.is_empty());
}

#[test]
fn an_archive_destination_inside_the_source_is_refused_before_anything_is_written() {
    let sandbox = Sandbox::new("compress-into-itself");
    sandbox.directory(b"state");
    sandbox.directory(b"work/tree/inner");
    sandbox.file(b"work/tree/inner/file", 4096);
    let request = CompressRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        home_trash_directory: joined(&sandbox, b"trash-home"),
        destination_directory: joined(&sandbox, b"work/tree/inner"),
        source_disposition: SourceDisposition::Permanent,
        targets: vec![reviewed(&joined(&sandbox, b"work/tree"), 4096)],
    };

    let (summary, items) =
        collect(|report| run_compress(&request, report, &AtomicBool::new(false)));
    summary.ok().expect("the compress ran");

    assert_eq!(items[0].outcome, Outcome::Failed, "{:?}", items[0].message);
    assert_eq!(items[0].reason, Some("invalid-arguments"));
    let inside: Vec<_> = std::fs::read_dir(sandbox.path().join("work/tree/inner"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert_eq!(inside, vec![std::ffi::OsString::from("file")]);
}

#[test]
fn a_dangling_symlink_at_the_destination_refuses_before_anything_is_copied() {
    let sandbox = Sandbox::new("move-onto-dangling-link");
    sandbox.directory(b"state");
    sandbox.directory(b"elsewhere");
    sandbox.directory(b"work");
    sandbox.file(b"work/data.bin", 4096);
    sandbox.symlink(b"/nonexistent/disktop-target", b"elsewhere/data.bin");
    let request = moving(&sandbox, b"work/data.bin", SourceDisposition::Permanent);

    let staged = std::rc::Rc::new(std::cell::Cell::new(0));
    let counted = std::rc::Rc::clone(&staged);
    at_checkpoint(move |at| {
        if at == Checkpoint::NameChosen {
            counted.set(counted.get() + 1);
        }
    });
    let (summary, items) =
        collect(|report| run_copy_move(&request, report, &AtomicBool::new(false)));
    summary.ok().expect("the move ran");

    assert_eq!(items[0].outcome, Outcome::Failed);
    assert_eq!(items[0].reason, Some("destination-exists"));
    assert_eq!(staged.get(), 0, "nothing was staged");
    assert!(
        std::fs::symlink_metadata(sandbox.path().join("elsewhere/data.bin"))
            .unwrap()
            .file_type()
            .is_symlink(),
        "the link is still there"
    );
    assert!(sandbox.path().join("work/data.bin").exists());
}

#[test]
fn a_cancel_during_a_copy_or_a_compression_stops_that_item_and_touches_nothing() {
    for operation in ["copy", "compress"] {
        let sandbox = Sandbox::new(&format!("cancel-during-{operation}"));
        sandbox.directory(b"state");
        sandbox.directory(b"elsewhere");
        sandbox.directory(b"work");
        sandbox.file(b"work/big.bin", 8 * 1024 * 1024);
        sandbox.file(b"work/next.bin", 4096);

        let cancelled = std::sync::Arc::new(AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&cancelled);
        at_checkpoint(move |at| {
            if at == Checkpoint::NameChosen {
                flag.store(true, Ordering::Relaxed);
            }
        });
        let targets = vec![
            reviewed(&joined(&sandbox, b"work/big.bin"), 0),
            reviewed(&joined(&sandbox, b"work/next.bin"), 0),
        ];
        let (summary, items) = if operation == "copy" {
            let mut request = moving(&sandbox, b"work/big.bin", SourceDisposition::Permanent);
            request.targets = targets;
            collect(|report| run_copy_move(&request, report, &cancelled))
        } else {
            let request = CompressRequest {
                plan_id: "plan-0123456789abcd".to_owned(),
                journal_directory: sandbox.path().join("state"),
                home_trash_directory: joined(&sandbox, b"trash-home"),
                destination_directory: joined(&sandbox, b"elsewhere"),
                source_disposition: SourceDisposition::Permanent,
                targets,
            };
            collect(|report| run_compress(&request, report, &cancelled))
        };
        let summary = summary.ok().expect("the action ran");

        assert_eq!(summary.completed, 0, "{operation}");
        assert_eq!(summary.state, State::Partial);
        for item in &items {
            assert_eq!(
                item.outcome,
                Outcome::Skipped,
                "{operation}: {:?}",
                item.message
            );
            assert_eq!(item.reason, Some("cancelled"));
        }
        let arrived: Vec<_> = std::fs::read_dir(sandbox.path().join("elsewhere"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert!(arrived.is_empty(), "{operation}: {arrived:?}");
        assert_eq!(
            std::fs::metadata(sandbox.path().join("work/big.bin"))
                .unwrap()
                .len(),
            8 * 1024 * 1024
        );
        let record = Journal::open(&sandbox.path().join("state"))
            .unwrap()
            .get(&summary.journal_id)
            .unwrap()
            .unwrap();
        assert_eq!(record.items[0].outcome, Outcome::Skipped, "{operation}");
    }
}

#[test]
fn a_tree_that_cannot_be_removed_completely_is_not_removed_at_all() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let sandbox = Sandbox::new("erase-read-only-inside");
    sandbox.directory(b"state");
    sandbox.directory(b"work/tree/a-first");
    sandbox.directory(b"work/tree/z-locked");
    sandbox.file(b"work/tree/a-first/file", 100);
    sandbox.file(b"work/tree/top-file", 100);
    sandbox.file(b"work/tree/z-locked/file", 100);
    sandbox.chmod(b"work/tree/z-locked", 0o555);
    let request = EraseRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        targets: vec![reviewed(&joined(&sandbox, b"work/tree"), 300)],
    };

    let (summary, items) = collect(|report| run_erase(&request, report, &AtomicBool::new(false)));
    summary.ok().expect("the action ran");

    assert_eq!(items[0].outcome, Outcome::Failed, "{:?}", items[0].message);
    assert_eq!(items[0].reason, Some("permission-denied"));
    assert!(
        items[0].message.as_deref().unwrap().contains("z-locked"),
        "{:?}",
        items[0].message
    );
    for file in ["a-first/file", "top-file", "z-locked/file"] {
        assert!(
            sandbox.path().join("work/tree").join(file).exists(),
            "{file} was removed although the tree could not be"
        );
    }
}

fn linking(sandbox: &Sandbox, keep: &[u8], targets: &[&[u8]]) -> DedupHardlinkRequest {
    DedupHardlinkRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        keep: reviewed(&joined(sandbox, keep), 0),
        targets: targets
            .iter()
            .map(|target| reviewed(&joined(sandbox, target), 0))
            .collect(),
    }
}

fn duplicates(label: &str) -> Sandbox {
    let sandbox = Sandbox::new(label);
    sandbox.directory(b"state");
    sandbox.directory(b"work");
    std::fs::write(sandbox.path().join("work/keep.txt"), b"the same words").unwrap();
    std::fs::write(sandbox.path().join("work/copy.txt"), b"the same words").unwrap();
    sandbox
}

fn leftovers(sandbox: &Sandbox) -> Vec<String> {
    std::fs::read_dir(sandbox.path().join("work"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".disktop-link"))
        .collect()
}

#[test]
fn a_duplicate_saved_over_after_the_compare_keeps_what_was_saved() {
    let sandbox = duplicates("link-saved-over");
    let request = linking(&sandbox, b"work/keep.txt", &[b"work/copy.txt"]);

    let work = sandbox.path().join("work");
    at_checkpoint(move |at| {
        if at == Checkpoint::Compared {
            std::fs::write(work.join("copy.txt.new"), b"an edit nobody reviewed").unwrap();
            std::fs::rename(work.join("copy.txt.new"), work.join("copy.txt")).unwrap();
        }
    });
    let (summary, items) =
        collect(|report| run_dedup_hardlink(&request, report, &AtomicBool::new(false)));
    summary.ok().expect("the replacement ran");

    assert_eq!(items[0].outcome, Outcome::Skipped, "{:?}", items[0].message);
    assert_eq!(items[0].reason, Some("changed-target"));
    assert_eq!(
        std::fs::read(sandbox.path().join("work/copy.txt")).unwrap(),
        b"an edit nobody reviewed",
        "the saved version is still under its name",
    );
    assert_eq!(
        std::fs::read(sandbox.path().join("work/keep.txt")).unwrap(),
        b"the same words"
    );
    assert!(leftovers(&sandbox).is_empty(), "{:?}", leftovers(&sandbox));
}

fn set_attribute(path: &std::path::Path, value: &[u8]) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let name = c"user.disktop-test";
    let status = unsafe {
        libc::setxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    if status == 0 {
        return true;
    }
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EOPNOTSUPP)
    );
    false
}

#[test]
fn hardlink_replacement_preserves_a_duplicates_different_extended_attributes() {
    use std::os::unix::fs::MetadataExt;
    let sandbox = duplicates("link-xattrs");
    let path = sandbox.path().join("work/copy.txt");
    if !set_attribute(&path, b"metadata that must survive") {
        return;
    }
    let inode = std::fs::metadata(&path).unwrap().ino();
    let request = linking(&sandbox, b"work/keep.txt", &[b"work/copy.txt"]);
    let (summary, items) =
        collect(|report| run_dedup_hardlink(&request, report, &AtomicBool::new(false)));
    assert_eq!(summary.ok().expect("the action ran").completed, 0);
    assert_eq!(items[0].reason, Some("metadata-incompatible"));
    assert_eq!(std::fs::metadata(path).unwrap().ino(), inode);
}

#[test]
fn metadata_changed_after_the_compare_is_exchanged_back_without_releasing_it() {
    use std::os::unix::fs::MetadataExt;
    let sandbox = duplicates("link-xattrs-race");
    let path = sandbox.path().join("work/copy.txt");
    if !set_attribute(&path, b"same")
        || !set_attribute(&sandbox.path().join("work/keep.txt"), b"same")
    {
        return;
    }
    let inode = std::fs::metadata(&path).unwrap().ino();
    let request = linking(&sandbox, b"work/keep.txt", &[b"work/copy.txt"]);
    let changing = path.clone();
    at_checkpoint(move |at| {
        if at == Checkpoint::Compared {
            assert!(set_attribute(&changing, b"an edit after comparison"));
        }
    });
    let (summary, items) =
        collect(|report| run_dedup_hardlink(&request, report, &AtomicBool::new(false)));
    assert_eq!(summary.ok().expect("the action ran").completed, 0);
    assert_eq!(items[0].reason, Some("changed-target"));
    assert_eq!(std::fs::metadata(path).unwrap().ino(), inode);
    assert!(leftovers(&sandbox).is_empty());
}

#[test]
fn a_trash_entry_replaced_just_before_restore_is_put_back_without_claiming_undo() {
    let sandbox = Sandbox::new("restore-race");
    sandbox.directory(b"state");
    sandbox.directory(b"work");
    sandbox.file(b"work/notes.txt", 64);
    let request = TrashRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        home_trash_directory: joined(&sandbox, b"trash-home"),
        targets: vec![reviewed(&joined(&sandbox, b"work/notes.txt"), 64)],
    };
    let (summary, _) = collect(|report| run_trash(&request, report, &AtomicBool::new(false)));
    let summary = summary.ok().expect("the action ran");
    let held = sandbox.path().join("trash-home/files/notes.txt");
    let changing = held.clone();
    at_checkpoint(move |at| {
        if at == Checkpoint::Restoring {
            std::fs::rename(&changing, changing.with_extension("saved")).unwrap();
            std::fs::write(&changing, b"somebody else's Trash entry").unwrap();
        }
    });
    let restore = RestoreRequest {
        journal_directory: request.journal_directory,
        journal_id: summary.journal_id,
    };
    let (summary, items) = collect(|report| run_restore(&restore, report, &AtomicBool::new(false)));
    assert_eq!(summary.ok().expect("the action ran").completed, 0);
    assert_eq!(items[0].reason, Some("changed-target"));
    assert!(!sandbox.path().join("work/notes.txt").exists());
    assert_eq!(
        std::fs::read(&held).unwrap(),
        b"somebody else's Trash entry"
    );
    assert!(
        sandbox
            .path()
            .join("trash-home/info/notes.txt.trashinfo")
            .exists()
    );
}

#[test]
fn a_duplicate_written_to_after_the_compare_keeps_what_was_written() {
    let sandbox = duplicates("link-written-to");
    let request = linking(&sandbox, b"work/keep.txt", &[b"work/copy.txt"]);

    let copy = sandbox.path().join("work/copy.txt");
    at_checkpoint(move |at| {
        if at == Checkpoint::Compared {
            append_to(&copy, b", and then some");
        }
    });
    let (summary, items) =
        collect(|report| run_dedup_hardlink(&request, report, &AtomicBool::new(false)));
    summary.ok().expect("the replacement ran");

    assert_eq!(items[0].outcome, Outcome::Skipped, "{:?}", items[0].message);
    assert_eq!(
        std::fs::read(sandbox.path().join("work/copy.txt")).unwrap(),
        b"the same words, and then some",
    );
    assert_eq!(
        std::fs::read(sandbox.path().join("work/keep.txt")).unwrap(),
        b"the same words",
        "the kept file did not take on the write",
    );
    assert!(leftovers(&sandbox).is_empty(), "{:?}", leftovers(&sandbox));
}

#[test]
fn a_source_that_could_not_be_disposed_of_is_journalled_as_uncertain() {
    let sandbox = Sandbox::new("dispose-journalled");
    sandbox.directory(b"state");
    sandbox.directory(b"elsewhere");
    sandbox.directory(b"work");
    sandbox.file(b"work/data.bin", 4096);
    let request = moving(&sandbox, b"work/data.bin", SourceDisposition::Permanent);

    let source = sandbox.path().join("work/data.bin");
    at_checkpoint(move |at| {
        if at == Checkpoint::Published {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&source)
                .unwrap();
            file.write_all(b"written after the copy").unwrap();
        }
    });
    let (summary, items) =
        collect(|report| run_copy_move(&request, report, &AtomicBool::new(false)));
    let summary = summary.ok().expect("the move ran");

    assert_eq!(items[0].outcome, Outcome::Uncertain);
    assert!(sandbox.path().join("work/data.bin").exists());
    let record = Journal::open(&sandbox.path().join("state"))
        .unwrap()
        .get(&summary.journal_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        record.items[0].outcome,
        Outcome::Uncertain,
        "the journal says what happened to the item, not that it is still running",
    );
    assert!(record.items[0].reason.is_some());
}

#[test]
fn a_staged_copy_holding_a_read_only_directory_is_released_after_a_crash() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let sandbox = Sandbox::new("release-read-only");
    sandbox.directory(b"elsewhere/staged/ro");
    sandbox.file(b"elsewhere/staged/ro/file", 100);
    sandbox.chmod(b"elsewhere/staged/ro", 0o555);
    sandbox.chmod(b"elsewhere/staged", 0o555);
    let staged = joined(&sandbox, b"elsewhere/staged");
    let live = sys::metadata_at(libc::AT_FDCWD, &staged).unwrap();

    let journal = Journal::open(&sandbox.path().join("state")).unwrap();
    let id = journal
        .begin("plan-0123456789abcd", "copy-move", None)
        .unwrap();
    journal
        .record_intent(&id, 0, b"/work/tree", Some(b"/elsewhere/tree"))
        .unwrap();
    journal
        .record_staging(&id, 0, &staged, &Identity::from_metadata(&live))
        .unwrap();
    crate::journal::tests_support::abandon(&journal, &id);
    journal.reconcile().unwrap();

    assert_eq!(release_abandoned_staging(&journal, 1000).unwrap(), 1);
    assert!(!sandbox.path().join("elsewhere/staged").exists());
}

#[test]
fn a_kept_file_replaced_after_the_compare_is_never_what_a_duplicate_becomes() {
    let sandbox = duplicates("link-kept-replaced");
    std::fs::write(sandbox.path().join("work/other.txt"), b"the same words").unwrap();
    let request = linking(
        &sandbox,
        b"work/keep.txt",
        &[b"work/copy.txt", b"work/other.txt"],
    );
    let work = sandbox.path().join("work");
    at_checkpoint(move |at| {
        if at == Checkpoint::Matched && !work.join("saved").exists() {
            std::fs::write(work.join("keep.new"), b"an edit nobody compared").unwrap();
            std::fs::rename(work.join("keep.new"), work.join("keep.txt")).unwrap();
            std::fs::write(work.join("saved"), b"").unwrap();
        }
    });
    let (summary, items) =
        collect(|report| run_dedup_hardlink(&request, report, &AtomicBool::new(false)));
    assert_eq!(summary.ok().expect("the action ran").skipped, 2);

    for (item, name) in items.iter().zip(["copy.txt", "other.txt"]) {
        assert_eq!(item.reason, Some("changed-target"), "{:?}", item.message);
        assert_eq!(
            std::fs::read(sandbox.path().join("work").join(name)).unwrap(),
            b"the same words",
            "the reviewed bytes still exist under {name}"
        );
    }
    assert!(leftovers(&sandbox).is_empty());
}

#[test]
fn a_link_swapped_at_the_staging_name_is_exchanged_back() {
    let sandbox = duplicates("link-staging-swapped");
    let request = linking(&sandbox, b"work/keep.txt", &[b"work/copy.txt"]);
    let work = sandbox.path().join("work");
    at_checkpoint(move |at| {
        if at == Checkpoint::Compared {
            let staging = std::fs::read_dir(&work)
                .unwrap()
                .flatten()
                .find(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".disktop-link")
                })
                .unwrap()
                .path();
            std::fs::write(work.join("foreign"), b"never compared").unwrap();
            std::fs::rename(work.join("foreign"), staging).unwrap();
        }
    });
    let (_, items) =
        collect(|report| run_dedup_hardlink(&request, report, &AtomicBool::new(false)));
    assert_eq!(
        items[0].reason,
        Some("changed-target"),
        "{:?}",
        items[0].message
    );
    assert_eq!(
        std::fs::read(sandbox.path().join("work/copy.txt")).unwrap(),
        b"the same words"
    );
}

#[test]
fn the_kept_file_and_the_exchange_are_durable_before_the_old_inode_is_released() {
    use std::os::unix::fs::MetadataExt;
    use sys::trace::Event;
    let sandbox = duplicates("link-durable");
    let request = linking(&sandbox, b"work/keep.txt", &[b"work/copy.txt"]);
    let inode = |path: &str| std::fs::metadata(sandbox.path().join(path)).unwrap().ino();
    let (keep, directory) = (inode("work/keep.txt"), inode("work"));

    sys::trace::start();
    let (summary, _) =
        collect(|report| run_dedup_hardlink(&request, report, &AtomicBool::new(false)));
    let events = sys::trace::take();
    assert_eq!(summary.ok().expect("the action ran").completed, 1);

    let at = |wanted: &dyn Fn(&Event) -> bool| events.iter().position(wanted).expect("it happened");
    let kept = at(&|event| *event == Event::Fsync { inode: keep });
    let exchanged = at(&|event| *event == Event::Fsync { inode: directory });
    let released =
        at(&|event| matches!(event, Event::Unlink { name } if name.starts_with(b".disktop-link")));
    assert!(kept < exchanged && exchanged < released, "{events:?}");
}

#[test]
fn a_cancel_during_the_hardlink_compare_is_a_skip() {
    let sandbox = duplicates("link-cancelled");
    let request = linking(&sandbox, b"work/keep.txt", &[b"work/copy.txt"]);
    let cancelled = std::sync::Arc::new(AtomicBool::new(false));
    let hook = cancelled.clone();
    at_checkpoint(move |at| {
        if at == Checkpoint::Comparing {
            hook.store(true, Ordering::Relaxed);
        }
    });
    let (summary, items) = collect(|report| run_dedup_hardlink(&request, report, &cancelled));
    let summary = summary.ok().expect("the action ran");
    assert_eq!((summary.skipped, summary.failed), (1, 0));
    assert_eq!(items[0].reason, Some("cancelled"));
}

fn compressing(
    sandbox: &Sandbox,
    relative: &[u8],
    disposition: SourceDisposition,
) -> CompressRequest {
    CompressRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        home_trash_directory: joined(sandbox, b"trash-home"),
        destination_directory: joined(sandbox, b"elsewhere"),
        source_disposition: disposition,
        targets: vec![reviewed(&joined(sandbox, relative), 0)],
    }
}

fn workplace(label: &str) -> Sandbox {
    let sandbox = Sandbox::new(label);
    sandbox.directory(b"state");
    sandbox.directory(b"elsewhere");
    sandbox.directory(b"work");
    sandbox
}

fn elsewhere(sandbox: &Sandbox) -> Vec<String> {
    std::fs::read_dir(sandbox.path().join("elsewhere"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn a_foreign_file_published_in_place_of_the_output_never_costs_the_original() {
    for (archived, published) in [(false, "data.bin"), (true, "data.bin.zst")] {
        let sandbox = workplace("publish-swapped");
        sandbox.file(b"work/data.bin", 4096);
        let swapped = sandbox
            .path()
            .join("elsewhere")
            .join(staged_as(published, 0));
        at_checkpoint(move |at| {
            if at == Checkpoint::Staged {
                std::fs::remove_file(&swapped).unwrap();
                std::fs::write(&swapped, b"somebody else's").unwrap();
            }
        });
        let not_cancelled = AtomicBool::new(false);
        let (_, items) = if archived {
            let request = compressing(&sandbox, b"work/data.bin", SourceDisposition::Permanent);
            collect(|report| run_compress(&request, report, &not_cancelled))
        } else {
            let request = moving(&sandbox, b"work/data.bin", SourceDisposition::Permanent);
            collect(|report| run_copy_move(&request, report, &not_cancelled))
        };
        assert_eq!(items[0].outcome, Outcome::Uncertain);
        assert_eq!(items[0].reason, Some("source-not-disposed"));
        assert_eq!(
            std::fs::metadata(sandbox.path().join("work/data.bin"))
                .unwrap()
                .len(),
            4096
        );
        assert_eq!(
            std::fs::read(sandbox.path().join("elsewhere").join(published)).unwrap(),
            b"somebody else's"
        );
    }
}

#[test]
fn a_loss_of_attributes_stops_a_permanent_move_and_is_named_by_a_trash_one() {
    for (output, holder) in [
        (Output::Copy as fn(_) -> _, "destination"),
        (Output::Archive as fn(_) -> _, "archive"),
    ] {
        let lossy = output(transfer::Losses::for_tests("user.note"));
        let refused = refused_loss(&lossy, SourceDisposition::Permanent).expect("it is refused");
        assert_eq!(refused.0, "metadata-incompatible");
        assert!(refused.1.contains("user.note") && refused.1.contains(holder));
        assert!(refused_loss(&lossy, SourceDisposition::Trash).is_none());
        let whole = output(transfer::Losses::default());
        assert!(refused_loss(&whole, SourceDisposition::Permanent).is_none());
    }
    let losses = transfer::Losses::for_tests("user.note");
    assert_eq!(
        losses.describe("The copy").as_deref(),
        Some("The copy could not keep: user.note.")
    );
    assert!(transfer::Losses::default().describe("The copy").is_none());
}

#[test]
fn a_name_an_orphan_holds_in_trash_is_passed_over() {
    let sandbox = workplace("trash-orphan");
    sandbox.directory(b"trash-home/files");
    sandbox.directory(b"trash-home/info");
    std::fs::write(sandbox.path().join("trash-home/files/notes.txt"), b"orphan").unwrap();
    sandbox.file(b"work/notes.txt", 100);
    let request = TrashRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        home_trash_directory: joined(&sandbox, b"trash-home"),
        targets: vec![reviewed(&joined(&sandbox, b"work/notes.txt"), 0)],
    };
    let (summary, items) = collect(|report| run_trash(&request, report, &AtomicBool::new(false)));
    assert_eq!(
        summary.ok().expect("it ran").completed,
        1,
        "{:?}",
        items[0].message
    );
    let trash = sandbox.path().join("trash-home");
    assert_eq!(
        std::fs::read(trash.join("files/notes.txt")).unwrap(),
        b"orphan"
    );
    assert!(trash.join("files/notes.1.txt").exists());
    assert!(trash.join("info/notes.1.txt.trashinfo").exists());
    assert!(!trash.join("info/notes.txt.trashinfo").exists());
}

#[test]
fn a_source_that_cannot_go_to_trash_is_refused_before_anything_is_written() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let sandbox = workplace("untrashable");
    sandbox.directory(b"work/module");
    sandbox.file(b"work/module/file", 100);
    sandbox.chmod(b"work/module", 0o555);
    sandbox.directory(b"locked");
    sandbox.file(b"locked/file", 100);
    sandbox.chmod(b"locked", 0o555);
    let not_cancelled = AtomicBool::new(false);
    for source in [&b"work/module"[..], b"locked/file"] {
        let moved = moving(&sandbox, source, SourceDisposition::Trash);
        let packed = compressing(&sandbox, source, SourceDisposition::Trash);
        for (_, items) in [
            collect(|report| run_copy_move(&moved, report, &not_cancelled)),
            collect(|report| run_compress(&packed, report, &not_cancelled)),
        ] {
            assert_eq!(items[0].outcome, Outcome::Failed);
            assert_eq!(items[0].reason, Some("permission-denied"));
        }
    }
    assert!(elsewhere(&sandbox).is_empty(), "{:?}", elsewhere(&sandbox));
}

#[test]
fn a_staged_output_that_could_not_be_removed_is_named_and_released_later() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let sandbox = workplace("staging-stuck");
    sandbox.file(b"work/data.bin", 4096);
    let request = moving(&sandbox, b"work/data.bin", SourceDisposition::Permanent);
    let root = sandbox.path().to_path_buf();
    at_checkpoint(move |at| {
        if at == Checkpoint::Staged {
            use std::os::unix::fs::PermissionsExt;
            append_to(&root.join("work/data.bin"), b"more");
            std::fs::set_permissions(
                root.join("elsewhere"),
                std::fs::Permissions::from_mode(0o555),
            )
            .unwrap();
        }
    });
    let (_, items) = collect(|report| run_copy_move(&request, report, &AtomicBool::new(false)));
    let left = staged_as("data.bin", 0);
    assert_eq!(items[0].outcome, Outcome::Uncertain);
    assert_eq!(items[0].reason, Some("changed-target"));
    assert!(
        items[0].message.as_deref().unwrap().contains(&left),
        "{:?}",
        items[0].message
    );

    let journal = Journal::open(&sandbox.path().join("state")).unwrap();
    assert_eq!(release_abandoned_staging(&journal, 1000).unwrap(), 0);
    assert_eq!(
        journal.abandoned_staging().unwrap().len(),
        1,
        "a removal that failed again is not forgotten"
    );
    let away = sandbox.path().join("away");
    std::fs::rename(sandbox.path().join("elsewhere"), &away).unwrap();
    assert_eq!(release_abandoned_staging(&journal, 1000).unwrap(), 0);
    assert_eq!(
        journal.abandoned_staging().unwrap().len(),
        1,
        "nor is one on a disk that is not there"
    );
    std::fs::rename(&away, sandbox.path().join("elsewhere")).unwrap();
    sandbox.chmod(b"elsewhere", 0o755);
    assert_eq!(release_abandoned_staging(&journal, 1000).unwrap(), 1);
    assert!(elsewhere(&sandbox).is_empty());
}

#[test]
fn an_entry_another_user_holds_in_a_sticky_directory_cannot_be_unlinked() {
    let sandbox = Sandbox::new("sticky");
    let read = || sys::metadata_at(libc::AT_FDCWD, &sandbox.bytes()).unwrap();
    let as_user = |user| Credentials {
        user,
        groups: Vec::new(),
    };
    for (mode, directory_owner, entry_owner, user, expected) in [
        (0o1777, 0, 0, 1000, false),
        (0o1777, 0, 1000, 1000, true),
        (0o1777, 1000, 0, 1000, true),
        (0o777, 0, 0, 1000, true),
        (0o1777, 5, 5, 0, true),
    ] {
        let (mut directory, mut entry) = (read(), read());
        directory.permissions = mode;
        directory.owner_id = directory_owner;
        entry.owner_id = entry_owner;
        assert_eq!(
            as_user(user).may_unlink(&directory, &entry),
            expected,
            "{mode:o} {directory_owner} {entry_owner} {user}"
        );
    }
}

#[test]
fn a_mount_trash_somebody_else_can_write_to_is_not_used() {
    let sandbox = Sandbox::new("mount-trash");
    for (loose, usable) in [(None, true), (Some("files"), false), (Some("info"), false)] {
        let name = format!(".Trash-{}", loose.unwrap_or("private"));
        for half in ["files", "info"] {
            sandbox.directory(format!("{name}/{half}").as_bytes());
            sandbox.chmod(format!("{name}/{half}").as_bytes(), 0o700);
        }
        sandbox.chmod(name.as_bytes(), 0o700);
        if let Some(half) = loose {
            sandbox.chmod(format!("{name}/{half}").as_bytes(), 0o777);
        }
        let opened = open_mount_trash(&joined(&sandbox, name.as_bytes()), &sandbox.bytes());
        assert_eq!(opened.is_some(), usable, "{name}");
    }
    sandbox.directory(b".Trash-open");
    sandbox.chmod(b".Trash-open", 0o777);
    assert!(open_mount_trash(&joined(&sandbox, b".Trash-open"), &sandbox.bytes()).is_none());
    assert!(open_mount_trash(&joined(&sandbox, b".Trash-new"), &sandbox.bytes()).is_some());
}

#[test]
fn an_ancestor_that_can_be_traversed_but_not_listed_does_not_hide_the_home_trash() {
    let sandbox = Sandbox::new("trash-unlistable");
    sandbox.directory(b"home/user");
    sandbox.chmod(b"home", 0o311);
    let device = sys::metadata_at(libc::AT_FDCWD, &sandbox.bytes())
        .unwrap()
        .device;
    let trash = joined(&sandbox, b"home/user/.local/share/Trash");
    assert!(open_home_trash(&trash, device).is_some());
    assert!(
        sandbox
            .path()
            .join("home/user/.local/share/Trash/info")
            .is_dir()
    );
}

fn journalled(sandbox: &Sandbox, summary: &ActionSummary) -> Vec<crate::journal::ItemRecord> {
    Journal::open(&sandbox.path().join("state"))
        .unwrap()
        .get(&summary.journal_id)
        .unwrap()
        .unwrap()
        .items
}

#[test]
fn an_item_refused_or_never_reached_is_in_the_journal_with_its_reason() {
    let sandbox = workplace("refused-journalled");
    for name in [&b"work/a"[..], b"work/b", b"work/c", b"work/d"] {
        sandbox.file(name, 10);
    }
    let request = |names: &[&[u8]]| EraseRequest {
        plan_id: "plan-0123456789abcd".to_owned(),
        journal_directory: sandbox.path().join("state"),
        targets: names
            .iter()
            .map(|name| reviewed(&joined(&sandbox, name), 10))
            .collect(),
    };
    let changed = request(&[b"work/a", b"work/b"]);
    append_to(&sandbox.path().join("work/a"), b"more");
    let (summary, _) = collect(|report| run_erase(&changed, report, &AtomicBool::new(false)));
    let items = journalled(&sandbox, &summary.ok().unwrap());
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].outcome, Outcome::Skipped);
    assert_eq!(items[0].path, changed.targets[0].path);
    assert!(items[0].reason.as_deref().unwrap().contains("differs"));
    assert_eq!(items[1].outcome, Outcome::Completed);

    let stopped = request(&[b"work/c", b"work/d"]);
    let cancelled = AtomicBool::new(false);
    let mut seen = 0;
    let summary = run_erase(
        &stopped,
        &mut |_| {
            seen += 1;
            cancelled.store(true, Ordering::Relaxed);
        },
        &cancelled,
    )
    .ok()
    .unwrap();
    assert_eq!((seen, summary.completed, summary.skipped), (2, 1, 1));
    assert_eq!(summary.selected_bytes, 20);
    let items = journalled(&sandbox, &summary);
    assert_eq!(items[1].outcome, Outcome::Skipped);
    assert!(items[1].reason.as_deref().unwrap().contains("Stopped"));
    assert!(sandbox.path().join("work/d").exists());
}

fn set_note(path: &std::path::Path) -> bool {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: both names are NUL-terminated and the value is four bytes long.
    unsafe {
        libc::setxattr(
            path.as_ptr(),
            c"user.note".as_ptr(),
            c"mine".as_ptr().cast(),
            4,
            0,
        ) == 0
    }
}

#[test]
fn a_compressed_file_keeps_its_mode_time_and_attributes() {
    use std::os::unix::fs::MetadataExt;
    let sandbox = workplace("compress-metadata");
    let source = sandbox.file(b"work/data.bin", 4096);
    sandbox.chmod(b"work/data.bin", 0o640);
    let noted = set_note(&source);
    let file = std::fs::File::open(&source).unwrap();
    use std::os::fd::AsRawFd;
    sys::set_modified(file.as_raw_fd(), 1_000_000_000_000_000_000).unwrap();
    let request = compressing(&sandbox, b"work/data.bin", SourceDisposition::Permanent);
    let (_, items) = collect(|report| run_compress(&request, report, &AtomicBool::new(false)));
    assert_eq!(
        items[0].outcome,
        Outcome::Completed,
        "{:?}",
        items[0].message
    );
    assert_eq!(items[0].message, None);
    let archive = std::fs::File::open(sandbox.path().join("elsewhere/data.bin.zst")).unwrap();
    let kept = archive.metadata().unwrap();
    assert_eq!((kept.mode() & 0o7777, kept.mtime()), (0o640, 1_000_000_000));
    assert!(!noted || sys::xattrs_equal(file.as_raw_fd(), archive.as_raw_fd()).unwrap());
}

#[test]
fn a_tree_whose_attributes_an_archive_cannot_hold_is_not_removed_for_good() {
    let sandbox = workplace("compress-tree-attributes");
    sandbox.directory(b"work/tree/inner");
    if !set_note(&sandbox.file(b"work/tree/inner/file", 100)) {
        eprintln!("this filesystem holds no attributes; nothing to check");
        return;
    }
    let request = compressing(&sandbox, b"work/tree", SourceDisposition::Permanent);
    let (_, items) = collect(|report| run_compress(&request, report, &AtomicBool::new(false)));
    assert_eq!(items[0].reason, Some("metadata-incompatible"));
    assert!(sandbox.path().join("work/tree/inner/file").exists());
    assert!(elsewhere(&sandbox).is_empty(), "{:?}", elsewhere(&sandbox));

    let request = compressing(&sandbox, b"work/tree", SourceDisposition::Trash);
    let (_, items) = collect(|report| run_compress(&request, report, &AtomicBool::new(false)));
    assert_eq!(items[0].outcome, Outcome::Completed);
    assert_eq!(
        items[0].message.as_deref(),
        Some("It was compressed, but the archive could not keep: user.note.")
    );
}

#[test]
fn a_file_saved_while_its_name_is_being_exchanged_is_never_lost_silently() {
    let sandbox = duplicates("link-saved-during-exchange");
    let request = linking(&sandbox, b"work/keep.txt", &[b"work/copy.txt"]);
    let work = sandbox.path().join("work");
    let saving = work.clone();
    at_checkpoint(move |at| {
        if at == Checkpoint::Exchanged {
            std::fs::write(saving.join("save.tmp"), b"a new save").unwrap();
            std::fs::rename(saving.join("save.tmp"), saving.join("copy.txt")).unwrap();
        }
    });
    let (_, items) =
        collect(|report| run_dedup_hardlink(&request, report, &AtomicBool::new(false)));
    assert_eq!(items[0].outcome, Outcome::Uncertain);
    let saved = std::fs::read_dir(&work)
        .unwrap()
        .map(|entry| entry.unwrap())
        .find(|entry| std::fs::read(entry.path()).unwrap() == b"a new save")
        .expect("the save is still in the directory");
    let name = saved.file_name().into_string().unwrap();
    assert!(
        items[0].message.as_deref().unwrap().contains(&name),
        "{:?}",
        items[0].message
    );
}

#[test]
fn staging_left_on_a_renumbered_device_is_released_or_kept_for_later() {
    let sandbox = workplace("staging-renumbered");
    let staged = joined(&sandbox, b"elsewhere/data.disktop-partial-1-0");
    let journal = Journal::open(&sandbox.path().join("state")).unwrap();
    for (forget_filesystem, released, left) in [(true, 0, 1), (false, 1, 0)] {
        sandbox.file(b"elsewhere/data.disktop-partial-1-0", 100);
        let live = sys::metadata_at(libc::AT_FDCWD, &staged).unwrap();
        let known = sys::device_and_filesystem_of(&sandbox.bytes()).unwrap().1;
        if live.created_nanoseconds.is_none() || known.is_none() {
            return;
        }
        let id = journal
            .begin("plan-0123456789abcd", "copy-move", None)
            .unwrap();
        journal.record_intent(&id, 0, b"/work/data", None).unwrap();
        journal
            .record_staging(&id, 0, &staged, &Identity::from_metadata(&live))
            .unwrap();
        let filesystem = if forget_filesystem {
            "NULL"
        } else {
            "staging_filesystem"
        };
        journal
            .connection_for_tests()
            .execute(
                &format!(
                    "UPDATE action_item SET staging_device = staging_device + 1,
                            staging_filesystem = {filesystem} WHERE action_id = ?1"
                ),
                [&id],
            )
            .unwrap();
        crate::journal::tests_support::abandon(&journal, &id);
        journal.reconcile().unwrap();
        assert_eq!(release_abandoned_staging(&journal, 1000).unwrap(), released);
        assert_eq!(journal.abandoned_staging().unwrap().len(), left);
        assert_eq!(elsewhere(&sandbox).len(), left);
        journal.clear_staging(&id, 0).unwrap();
    }
}
