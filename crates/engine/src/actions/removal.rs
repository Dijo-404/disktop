use super::*;
use crate::directory_names::{Names, Store};

pub fn run_erase(
    request: &EraseRequest,
    report: &mut dyn FnMut(ItemReport),
    cancelled: &AtomicBool,
) -> Result<ActionSummary, ActionRefusal> {
    run_action(
        Operation::Erase,
        &request.plan_id,
        &request.journal_directory,
        &request.targets,
        report,
        cancelled,
        erase_one,
    )
}

pub(super) fn erase_one(
    guard: &Guard,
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
    if let Err((code, message)) = removable_completely(&parent) {
        return refuse(code, message, Outcome::Failed);
    }

    if let Err(error) = journal.record_intent(journal_id, position, &target.path, None) {
        return refuse(
            "journal-write-failed",
            format!("This item's intent could not be recorded, so it was not removed: {error}"),
            Outcome::Failed,
        );
    }

    let removed = remove_entry(parent.descriptor(), &parent.name, live.kind);
    let report = match removed {
        Ok(()) => ItemReport {
            path: target.path.clone(),
            outcome: Outcome::Completed,
            reason: None,
            message: None,
            bytes: target.reviewed_bytes,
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

pub(super) fn empty_directory(parent: libc::c_int, name: &[u8]) -> std::io::Result<()> {
    remove_children(open_for_removal(parent, name)?, Removal::AsFound)
}

pub(super) fn open_for_removal(parent: libc::c_int, name: &[u8]) -> std::io::Result<libc::c_int> {
    sys::open_child_directory(parent, name, false)
}

pub(super) fn unremovable_inside(
    parent: libc::c_int,
    name: &[u8],
) -> std::io::Result<Option<Vec<u8>>> {
    let credentials = Credentials::current();
    let holder = sys::metadata_of(parent)?;
    let top = sys::metadata_at(parent, name)?;
    if !credentials.may_empty(&holder) || !credentials.may_unlink(&holder, &top) {
        return Ok(Some(Vec::new()));
    }
    if top.kind != EntryKind::Directory {
        return Ok(None);
    }

    struct Frame {
        directory: sys::Directory,
        names: Names,
        path: Vec<u8>,
        metadata: sys::Metadata,
    }
    pub(super) fn enter(
        descriptor: libc::c_int,
        path: Vec<u8>,
        store: &Store,
    ) -> std::io::Result<Frame> {
        let mut directory = sys::Directory::from_descriptor(descriptor)?;
        let metadata = sys::metadata_of(directory.descriptor())?;
        let names = Names::read(&mut directory, store, &AtomicBool::new(false))?;
        Ok(Frame {
            directory,
            names,
            path,
            metadata,
        })
    }

    if !credentials.may_empty(&top) {
        return Ok(Some(name.to_vec()));
    }
    let store = Store::default();
    let mut stack = vec![enter(
        open_for_removal(parent, name)?,
        name.to_vec(),
        &store,
    )?];
    while let Some(frame) = stack.last_mut() {
        let Some(child) = frame.names.pop()? else {
            stack.pop();
            continue;
        };
        let descriptor = frame.directory.descriptor();
        let metadata = match sys::metadata_at(descriptor, &child) {
            Ok(metadata) => metadata,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => continue,
            Err(error) => return Err(error),
        };
        if !credentials.may_unlink(&frame.metadata, &metadata) {
            return Ok(Some(frame.path.clone()));
        }
        if metadata.kind != EntryKind::Directory {
            continue;
        }
        let mut path = frame.path.clone();
        path.push(b'/');
        path.extend_from_slice(&child);
        if !credentials.may_empty(&metadata) {
            return Ok(Some(path));
        }
        if stack.len() > crate::subtree::MAX_DEPTH {
            return Err(crate::subtree::too_deep());
        }
        let opened = open_for_removal(descriptor, &child)?;
        stack.push(enter(opened, path, &store)?);
    }
    Ok(None)
}

pub(super) struct Credentials {
    pub(super) user: u32,
    pub(super) groups: Vec<u32>,
}

impl Credentials {
    pub(super) fn current() -> Credentials {
        let user = unsafe { libc::geteuid() };
        let mut groups = vec![unsafe { libc::getegid() }];
        let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        if count > 0 {
            let mut supplementary = vec![0 as libc::gid_t; count as usize];
            let filled = unsafe { libc::getgroups(count, supplementary.as_mut_ptr()) };
            if filled > 0 {
                supplementary.truncate(filled as usize);
                groups.extend(supplementary);
            }
        }
        Credentials { user, groups }
    }

    pub(super) fn may_unlink(&self, directory: &sys::Metadata, entry: &sys::Metadata) -> bool {
        self.user == 0
            || directory.permissions & 0o1000 == 0
            || directory.owner_id == self.user
            || entry.owner_id == self.user
    }

    pub(super) fn may_empty(&self, directory: &sys::Metadata) -> bool {
        if self.user == 0 {
            return true;
        }
        let bits = if directory.owner_id == self.user {
            directory.permissions >> 6
        } else if self.groups.contains(&directory.group_id) {
            directory.permissions >> 3
        } else {
            directory.permissions
        };
        bits & 0o3 == 0o3
    }
}

pub(super) fn cannot_remove_completely(found: &[u8]) -> (&'static str, String) {
    let place = if found.is_empty() {
        "The directory holding it".to_owned()
    } else {
        format!("'{}'", String::from_utf8_lossy(found))
    };
    (
        "permission-denied",
        format!(
            "{place} does not let this user remove what is in it, so this could only be removed \
             partly. Disktop does not change permissions to force a removal, and nothing was \
             removed."
        ),
    )
}

pub(super) fn removable_completely(
    parent: &guard::ResolvedParent,
) -> Result<(), (&'static str, String)> {
    match unremovable_inside(parent.descriptor(), &parent.name) {
        Ok(None) => Ok(()),
        Ok(Some(found)) => Err(cannot_remove_completely(&found)),
        Err(error) => Err(describe_removal(&error)),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Removal {
    AsFound,
    Staged,
}

pub(super) fn remove_entry(
    parent: libc::c_int,
    name: &[u8],
    kind: EntryKind,
) -> std::io::Result<()> {
    remove_entry_as(parent, name, kind, Removal::AsFound)
}

pub(super) fn remove_staged(
    parent: libc::c_int,
    name: &[u8],
    kind: EntryKind,
) -> std::io::Result<()> {
    remove_entry_as(parent, name, kind, Removal::Staged)
}

pub(super) fn remove_entry_as(
    parent: libc::c_int,
    name: &[u8],
    kind: EntryKind,
    removal: Removal,
) -> std::io::Result<()> {
    if kind != EntryKind::Directory {
        return sys::unlinkat(parent, name, false);
    }
    let descriptor = open_for_removal(parent, name)?;
    if removal == Removal::Staged {
        let _ = sys::fchmod(descriptor, PRIVATE_DIRECTORY_MODE);
    }
    remove_children(descriptor, removal)?;
    sys::unlinkat(parent, name, true)
}

pub(super) fn remove_children(descriptor: libc::c_int, removal: Removal) -> std::io::Result<()> {
    struct Frame {
        directory: sys::Directory,
        names: Names,
        entered_as: Option<Vec<u8>>,
    }

    pub(super) fn enter(
        descriptor: libc::c_int,
        entered_as: Option<Vec<u8>>,
        store: &Store,
    ) -> std::io::Result<Frame> {
        let mut directory = sys::Directory::from_descriptor(descriptor)?;
        let names = Names::read(&mut directory, store, &AtomicBool::new(false))?;
        Ok(Frame {
            directory,
            names,
            entered_as,
        })
    }

    let store = Store::default();
    let mut stack = vec![enter(descriptor, None, &store)?];
    while let Some(frame) = stack.last_mut() {
        let Some(name) = frame.names.pop()? else {
            let finished = stack.pop().expect("the frame being read is on the stack");
            let entered_as = finished.entered_as.clone();
            drop(finished);
            if let (Some(name), Some(above)) = (entered_as, stack.last()) {
                sys::unlinkat(above.directory.descriptor(), &name, true)?;
            }
            continue;
        };
        let descriptor = frame.directory.descriptor();
        let metadata = match sys::metadata_at(descriptor, &name) {
            Ok(metadata) => metadata,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => continue,
            Err(error) => return Err(error),
        };
        if metadata.kind != EntryKind::Directory {
            sys::unlinkat(descriptor, &name, false)?;
            continue;
        }
        if stack.len() > crate::subtree::MAX_DEPTH {
            return Err(crate::subtree::too_deep());
        }
        let child = open_for_removal(descriptor, &name)?;
        if removal == Removal::Staged {
            let _ = sys::fchmod(child, PRIVATE_DIRECTORY_MODE);
        }
        stack.push(enter(child, Some(name), &store)?);
    }
    Ok(())
}

pub(super) fn describe_removal(error: &std::io::Error) -> (&'static str, String) {
    if crate::subtree::is_too_deep(error) {
        return ("invalid-arguments", crate::subtree::TOO_DEEP.to_owned());
    }
    match error.raw_os_error() {
        Some(libc::EXDEV) | Some(libc::ELOOP) => (
            "protected-path",
            "Something is mounted inside this tree, or a component of it is a symlink, so it \
             was left alone rather than removed through the mount point."
                .to_owned(),
        ),
        Some(libc::EACCES) | Some(libc::EPERM) => (
            "permission-denied",
            format!("This user may not remove part of the target: {error}"),
        ),
        Some(libc::ENOENT) => (
            "changed-target",
            "The target went away between the check and the removal.".to_owned(),
        ),
        Some(libc::ENOTEMPTY) | Some(libc::EBUSY) => (
            "changed-target",
            format!("The target changed while it was being removed: {error}"),
        ),
        _ => ("internal-error", format!("The removal failed: {error}")),
    }
}
