use super::*;

pub fn run_trash(
    request: &TrashRequest,
    report: &mut dyn FnMut(ItemReport),
    cancelled: &AtomicBool,
) -> Result<ActionSummary, ActionRefusal> {
    let home_trash = request.home_trash_directory.clone();
    run_action(
        Operation::Trash,
        &request.plan_id,
        &request.journal_directory,
        &request.targets,
        report,
        cancelled,
        |guard, journal, journal_id, position, target, cancelled| {
            trash_one(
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

pub(super) fn trash_one(
    guard: &Guard,
    home_trash: &[u8],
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

    let destination = match choose_trash(guard, home_trash, &target.path, live.device) {
        Ok(destination) => destination,
        Err(refusal) => return refuse(refusal.code, refusal.message, Outcome::Failed),
    };

    let reserved = match reserve(&destination, &parent.name, &target.path) {
        Ok(reserved) => reserved,
        Err(refusal) => return refuse(refusal.code, refusal.message, Outcome::Failed),
    };

    let mut final_path = destination.files_path.clone();
    final_path.push(b'/');
    final_path.extend_from_slice(&reserved.name);

    if let Err(error) = journal.record_intent(journal_id, position, &target.path, Some(&final_path))
    {
        reserved.discard(&destination);
        return refuse(
            "journal-write-failed",
            format!("This item's intent could not be recorded, so it was not moved: {error}"),
            Outcome::Failed,
        );
    }

    let report = match move_into_trash(&parent, &destination, &reserved, &live) {
        IntoTrash::Moved => {
            return settle_move(
                journal,
                journal_id,
                position,
                target,
                target.reviewed_bytes,
                Some(Identity::from_metadata(&live)),
                None,
            );
        }
        IntoTrash::Refused(code, message, outcome) => refuse(code, message, outcome),
        IntoTrash::Failed(error) => {
            let (code, message) = match error.raw_os_error() {
                Some(libc::EXDEV) => (
                    "unsupported-filesystem",
                    "Trash for this filesystem is on another device, which needs a copy rather \
                     than a rename. Plan a move instead."
                        .to_owned(),
                ),
                Some(libc::EACCES) | Some(libc::EPERM) => (
                    "permission-denied",
                    format!("This user may not move the target: {error}"),
                ),
                Some(libc::ENOENT) => (
                    "changed-target",
                    "The target went away between the check and the move.".to_owned(),
                ),
                _ => (
                    "internal-error",
                    format!("The move into Trash failed: {error}"),
                ),
            };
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

pub(super) enum IntoTrash {
    Moved,
    Refused(&'static str, String, Outcome),
    Failed(std::io::Error),
}

pub(super) fn make_rename_durable(
    arrived_in: libc::c_int,
    left: libc::c_int,
) -> std::io::Result<()> {
    sys::fsync(arrived_in)?;
    sys::fsync(left)
}

pub(super) fn move_into_trash(
    parent: &guard::ResolvedParent,
    destination: &TrashDirectory,
    reserved: &Reservation,
    live: &sys::Metadata,
) -> IntoTrash {
    checkpoint(Checkpoint::Reserved);
    if let Err(error) = sys::renameat_no_replace(
        parent.descriptor(),
        &parent.name,
        destination.files_descriptor,
        &reserved.name,
    ) {
        reserved.discard(destination);
        return IntoTrash::Failed(error);
    }
    let in_trash = || {
        let mut path = destination.files_path.clone();
        path.push(b'/');
        path.extend_from_slice(&reserved.name);
        String::from_utf8_lossy(&path).into_owned()
    };
    match sys::metadata_at(destination.files_descriptor, &reserved.name) {
        Ok(held) if held.device == live.device && held.inode == live.inode => {
            match make_rename_durable(destination.files_descriptor, parent.descriptor()) {
                Ok(()) => IntoTrash::Moved,
                Err(error) => IntoTrash::Refused(
                    "internal-error",
                    format!(
                        "It was moved to Trash as '{}', but the move could not be made durable, \
                         so a power cut could still undo it: {error}",
                        in_trash(),
                    ),
                    Outcome::Uncertain,
                ),
            }
        }
        Ok(_) => match sys::renameat_no_replace(
            destination.files_descriptor,
            &reserved.name,
            parent.descriptor(),
            &parent.name,
        ) {
            Ok(()) => {
                reserved.discard(destination);
                IntoTrash::Refused(
                    "changed-target",
                    "It was replaced just before it was moved, so what replaced it was put back \
                     under its name and nothing went to Trash."
                        .to_owned(),
                    Outcome::Skipped,
                )
            }
            Err(error) => IntoTrash::Refused(
                "changed-target",
                format!(
                    "It was replaced just before it was moved, and what replaced it could not be \
                     put back; it is in Trash as '{}': {error}",
                    in_trash(),
                ),
                Outcome::Uncertain,
            ),
        },
        Err(error) => IntoTrash::Refused(
            "changed-target",
            format!(
                "It was moved to Trash as '{}', but what arrived there could not be checked: \
                 {error}",
                in_trash(),
            ),
            Outcome::Uncertain,
        ),
    }
}

pub(super) struct TrashDirectory {
    pub(super) files_path: Vec<u8>,
    pub(super) files_descriptor: libc::c_int,
    pub(super) info_descriptor: libc::c_int,
    pub(super) top_directory: Option<Vec<u8>>,
}

impl Drop for TrashDirectory {
    fn drop(&mut self) {
        sys::close(self.files_descriptor);
        sys::close(self.info_descriptor);
    }
}

pub(super) fn choose_trash(
    guard: &Guard,
    home_trash: &[u8],
    path: &[u8],
    device: u64,
) -> Result<TrashDirectory, guard::Refusal> {
    if let Some(home) = open_home_trash(home_trash, device) {
        return Ok(home);
    }

    let Some(top) = guard.mount_point_for(path) else {
        return Err(refusal(
            "no-safe-trash",
            "No mount holding this path could be identified, so no Trash could be chosen.",
        ));
    };

    if let Some(administrator) = open_administrator_trash(&top) {
        return Ok(administrator);
    }
    open_user_trash(&top).ok_or_else(|| {
        refusal(
            "no-safe-trash",
            "No Trash directory could be created on the filesystem holding this path.",
        )
    })
}

pub(super) fn refusal(code: &'static str, message: &str) -> guard::Refusal {
    guard::Refusal {
        code,
        message: message.to_owned(),
    }
}

pub(super) fn open_home_trash(path: &[u8], device: u64) -> Option<TrashDirectory> {
    let created = create_directory_chain(path)?;
    let metadata = sys::metadata_of(created).ok();
    sys::close(created);
    if metadata.map(|metadata| metadata.device) != Some(device) {
        return None;
    }
    open_trash_pair(path, None)
}

pub(super) fn open_administrator_trash(top: &[u8]) -> Option<TrashDirectory> {
    let mut shared = top.to_vec();
    if shared.last() != Some(&b'/') {
        shared.push(b'/');
    }
    shared.extend_from_slice(b".Trash");

    let parent = guard::resolve_parent(&shared).ok()?;
    let metadata = sys::metadata_at(parent.descriptor(), &parent.name).ok()?;
    if metadata.kind != EntryKind::Directory || metadata.writable_by_anyone_without_sticky {
        return None;
    }

    let mut mine = shared.clone();
    mine.push(b'/');
    mine.extend_from_slice(uid_text().as_bytes());
    open_mount_trash(&mine, top)
}

pub(super) fn open_user_trash(top: &[u8]) -> Option<TrashDirectory> {
    let mut mine = top.to_vec();
    if mine.last() != Some(&b'/') {
        mine.push(b'/');
    }
    mine.extend_from_slice(format!(".Trash-{}", uid_text()).as_bytes());
    open_mount_trash(&mine, top)
}

pub(super) fn open_mount_trash(trash: &[u8], top: &[u8]) -> Option<TrashDirectory> {
    let private = |descriptor| {
        sys::metadata_of(descriptor).is_ok_and(|metadata| {
            metadata.owner_id == unsafe { libc::geteuid() }
                && !metadata.writable_by_anyone_without_sticky
        })
    };
    let descriptor = create_directory_chain(trash)?;
    let ours = private(descriptor);
    sys::close(descriptor);
    if !ours {
        return None;
    }
    let opened = open_trash_pair(trash, Some(top.to_vec()))?;
    (private(opened.files_descriptor) && private(opened.info_descriptor)).then_some(opened)
}

pub(super) fn trashable(
    guard: &Guard,
    home_trash: &[u8],
    path: &[u8],
    parent: &guard::ResolvedParent,
    live: &sys::Metadata,
) -> Result<(), (&'static str, String)> {
    choose_trash(guard, home_trash, path, live.device)
        .map_err(|refusal| (refusal.code, refusal.message))?;
    let directory =
        sys::metadata_of(parent.descriptor()).map_err(|error| describe_removal(&error))?;
    let movable = may_access(parent.descriptor(), b".", libc::W_OK | libc::X_OK)
        && Credentials::current().may_unlink(&directory, live)
        && (live.kind != EntryKind::Directory
            || may_access(parent.descriptor(), &parent.name, libc::W_OK));
    if movable {
        return Ok(());
    }
    Err((
        "permission-denied",
        "This user may not move the original to Trash, so nothing was written.".to_owned(),
    ))
}

fn may_access(parent: libc::c_int, name: &[u8], mode: libc::c_int) -> bool {
    std::ffi::CString::new(name).is_ok_and(|name| unsafe {
        libc::faccessat(parent, name.as_ptr(), mode, libc::AT_EACCESS) == 0
    })
}

pub(super) fn open_trash_pair(
    trash: &[u8],
    top_directory: Option<Vec<u8>>,
) -> Option<TrashDirectory> {
    let mut files_path = trash.to_vec();
    files_path.extend_from_slice(b"/files");
    let mut info_path = trash.to_vec();
    info_path.extend_from_slice(b"/info");

    let files_descriptor = create_directory_chain(&files_path)?;
    let Some(info_descriptor) = create_directory_chain(&info_path) else {
        sys::close(files_descriptor);
        return None;
    };
    Some(TrashDirectory {
        files_path,
        files_descriptor,
        info_descriptor,
        top_directory,
    })
}

pub(super) fn create_directory_chain(path: &[u8]) -> Option<libc::c_int> {
    if !guard::is_absolute_normalised(path) || path == b"/" {
        return None;
    }
    let mut descriptor = sys::open_filesystem_root().ok()?;
    let mut segments = path[1..].split(|byte| *byte == b'/').peekable();
    while let Some(segment) = segments.next() {
        if sys::mkdirat(descriptor, segment, PRIVATE_DIRECTORY_MODE).is_err() {
            let existing = sys::metadata_at(descriptor, segment);
            if existing.map(|metadata| metadata.kind).ok() != Some(EntryKind::Directory) {
                sys::close(descriptor);
                return None;
            }
        }
        let open = if segments.peek().is_some() {
            sys::open_directory_to_traverse
        } else {
            sys::open_directory_no_symlinks
        };
        match open(descriptor, segment) {
            Ok(next) => {
                sys::close(descriptor);
                descriptor = next;
            }
            Err(_) => {
                sys::close(descriptor);
                return None;
            }
        }
    }
    Some(descriptor)
}

pub(super) struct Reservation {
    pub(super) name: Vec<u8>,
    pub(super) info_name: Vec<u8>,
}

impl Reservation {
    pub(super) fn discard(&self, destination: &TrashDirectory) {
        let _ = sys::unlinkat(destination.info_descriptor, &self.info_name, false);
    }
}

pub(super) fn reserve(
    destination: &TrashDirectory,
    name: &[u8],
    original: &[u8],
) -> Result<Reservation, guard::Refusal> {
    let recorded = match &destination.top_directory {
        Some(top) => relative_to(top, original),
        None => original.to_vec(),
    };
    let encoded = percent_encode(&recorded);
    let date = deletion_date();

    for attempt in 0..1000u32 {
        let candidate = candidate_name(name, attempt);
        let mut info_name = candidate.clone();
        info_name.extend_from_slice(TRASHINFO);

        match sys::openat_create_exclusive(
            destination.info_descriptor,
            &info_name,
            PRIVATE_FILE_MODE,
        ) {
            Ok(descriptor) if occupied(destination.files_descriptor, &candidate) => {
                sys::close(descriptor);
                let _ = sys::unlinkat(destination.info_descriptor, &info_name, false);
            }
            Ok(descriptor) => {
                let body = format!("[Trash Info]\nPath={encoded}\nDeletionDate={date}\n");
                let written = write_all(descriptor, body.as_bytes())
                    .and_then(|()| sys::fsync(descriptor))
                    .and_then(|()| sys::fsync(destination.info_descriptor));
                sys::close(descriptor);
                if let Err(error) = written {
                    let _ = sys::unlinkat(destination.info_descriptor, &info_name, false);
                    return Err(refusal(
                        "no-safe-trash",
                        &format!("The Trash metadata could not be written: {error}"),
                    ));
                }
                return Ok(Reservation {
                    name: candidate,
                    info_name,
                });
            }
            Err(error) if error.raw_os_error() == Some(libc::EEXIST) => continue,
            Err(error) => {
                return Err(refusal(
                    "no-safe-trash",
                    &format!("A name in Trash could not be reserved: {error}"),
                ));
            }
        }
    }
    Err(refusal(
        "no-safe-trash",
        "A thousand names in Trash were already taken for this file.",
    ))
}

pub(super) const TRASHINFO: &[u8] = b".trashinfo";

pub(super) fn candidate_name(name: &[u8], attempt: u32) -> Vec<u8> {
    let limit = NAME_MAX - TRASHINFO.len();
    let marker = if attempt == 0 {
        Vec::new()
    } else {
        format!(".{attempt}").into_bytes()
    };
    let dot = name
        .iter()
        .rposition(|byte| *byte == b'.')
        .filter(|position| *position > 0);
    let (stem, extension) = match dot {
        Some(position) if name.len() - position <= limit / 2 => {
            (&name[..position], &name[position..])
        }
        _ => (name, &b""[..]),
    };
    let mut tail = marker;
    tail.extend_from_slice(extension);
    fitted(stem, &tail, limit)
}

pub(super) fn relative_to(top: &[u8], path: &[u8]) -> Vec<u8> {
    if guard::is_within(top, path) && path.len() > top.len() {
        let start = if top.last() == Some(&b'/') {
            top.len()
        } else {
            top.len() + 1
        };
        return path[start..].to_vec();
    }
    path.to_vec()
}

pub fn percent_encode(path: &[u8]) -> String {
    let mut encoded = String::with_capacity(path.len());
    for byte in path {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' | b'/'
            );
        if unreserved {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

pub(super) fn deletion_date() -> String {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut parts: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&now, &mut parts) }.is_null() {
        return "1970-01-01T00:00:00".to_owned();
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        parts.tm_year + 1900,
        parts.tm_mon + 1,
        parts.tm_mday,
        parts.tm_hour,
        parts.tm_min,
        parts.tm_sec.min(59),
    )
}

pub(super) fn write_all(descriptor: libc::c_int, mut bytes: &[u8]) -> std::io::Result<()> {
    while !bytes.is_empty() {
        let written = unsafe {
            libc::write(
                descriptor,
                bytes.as_ptr() as *const libc::c_void,
                bytes.len(),
            )
        };
        if written < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if written == 0 {
            return Err(std::io::Error::other("the write made no progress"));
        }
        bytes = &bytes[written as usize..];
    }
    Ok(())
}
