use crate::content::{self, pread};
use crate::directory_names::{Names, Store};
use crate::sys::{self, EntryKind};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::io::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};

const COPY_BYTES: usize = 256 * 1024;

#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the action was cancelled while this was being written")
    }
}

impl std::error::Error for Cancelled {}

pub fn is_cancelled(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Cancelled>())
}

pub fn check(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::other(Cancelled));
    }
    Ok(())
}

#[derive(Default)]
pub struct Losses {
    attributes: BTreeSet<String>,
    ownership: BTreeSet<&'static str>,
}

impl Losses {
    const NAMED: usize = 8;

    #[cfg(test)]
    pub fn for_tests(attribute: &str) -> Losses {
        Losses {
            attributes: BTreeSet::from([attribute.to_owned()]),
            ..Losses::default()
        }
    }

    fn lose_attribute(&mut self, name: &[u8]) {
        if self.attributes.len() < Losses::NAMED {
            self.attributes
                .insert(String::from_utf8_lossy(name).into_owned());
        }
    }

    pub fn lose_attributes_of(&mut self, source: RawFd) -> io::Result<()> {
        for name in attribute_names(source)? {
            self.lose_attribute(&name);
        }
        Ok(())
    }

    pub fn attributes(&self) -> Option<String> {
        (!self.attributes.is_empty())
            .then(|| Vec::from_iter(self.attributes.iter().map(String::as_str)).join(", "))
    }

    pub fn describe(&self, published: &str) -> Option<String> {
        let lost: Vec<&str> = self
            .ownership
            .iter()
            .copied()
            .chain(self.attributes.iter().map(String::as_str))
            .collect();
        (!lost.is_empty()).then(|| format!("{published} could not keep: {}.", lost.join(", ")))
    }
}

pub struct Copied {
    pub files: u64,
    pub bytes: u64,
}

pub fn copy_file(
    source: RawFd,
    destination_parent: RawFd,
    name: &[u8],
    on_created: &mut dyn FnMut(RawFd) -> io::Result<()>,
    losses: &mut Losses,
    cancelled: &AtomicBool,
) -> io::Result<u64> {
    let staged = sys::openat_create_exclusive(destination_parent, name, WORKING_FILE_MODE)?;
    if let Err(error) = on_created(staged) {
        sys::close(staged);
        return Err(error);
    }
    let outcome = sys::metadata_of(source).and_then(|metadata| {
        let (bytes, written) = stream(source, staged, cancelled)?;
        carry_metadata(source, staged, &metadata, losses)?;
        sys::fsync(staged)?;
        verify(staged, &written, cancelled)?;
        Ok(bytes)
    });
    sys::close(staged);
    outcome
}

fn stream(source: RawFd, staged: RawFd, cancelled: &AtomicBool) -> io::Result<(u64, [u8; 32])> {
    let length = sys::metadata_of(source)?.apparent_bytes;
    let mut buffer = vec![0u8; COPY_BYTES];
    let mut hasher = Sha256::new();
    let mut offset = 0u64;

    while offset < length {
        let data = seek(source, offset, libc::SEEK_DATA)?
            .unwrap_or(length)
            .min(length);
        hash_zeros(&mut hasher, data - offset, cancelled)?;
        offset = data;
        if offset == length {
            break;
        }
        let hole = seek(source, offset, libc::SEEK_HOLE)?
            .unwrap_or(length)
            .min(length);
        while offset < hole {
            check(cancelled)?;
            let wanted = usize::try_from(hole - offset)
                .unwrap_or(usize::MAX)
                .min(COPY_BYTES);
            let read = pread(source, &mut buffer[..wanted], offset)?;
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the file shrank while it was being copied",
                ));
            }
            write_all(staged, &buffer[..read], offset)?;
            hasher.update(&buffer[..read]);
            offset += read as u64;
        }
    }
    ftruncate(staged, length)?;
    Ok((length, hasher.finalize().into()))
}

fn hash_zeros(hasher: &mut Sha256, mut count: u64, cancelled: &AtomicBool) -> io::Result<()> {
    static ZEROS: [u8; 64 * 1024] = [0; 64 * 1024];
    while count > 0 {
        check(cancelled)?;
        let chunk = count.min(ZEROS.len() as u64) as usize;
        hasher.update(&ZEROS[..chunk]);
        count -= chunk as u64;
    }
    Ok(())
}

fn seek(descriptor: RawFd, offset: u64, whence: libc::c_int) -> io::Result<Option<u64>> {
    let result = unsafe { libc::lseek(descriptor, offset as libc::off_t, whence) };
    if result >= 0 {
        return Ok(Some(result as u64));
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ENXIO) => Ok(None),
        Some(libc::EINVAL) | Some(libc::EOPNOTSUPP) if whence == libc::SEEK_DATA => {
            Ok(Some(offset))
        }
        Some(libc::EINVAL) | Some(libc::EOPNOTSUPP) => Ok(None),
        _ => Err(error),
    }
}

fn ftruncate(descriptor: RawFd, length: u64) -> io::Result<()> {
    loop {
        if unsafe { libc::ftruncate(descriptor, length as libc::off_t) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn verify(staged: RawFd, written: &[u8; 32], cancelled: &AtomicBool) -> io::Result<()> {
    if content::full_digest_cancellable(staged, cancelled)? != *written {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the copy does not match what was read, so it was not published",
        ));
    }
    Ok(())
}

const WORKING_DIRECTORY_MODE: u32 = 0o700;
pub const WORKING_FILE_MODE: u32 = 0o600;
const ACCESS_ACL: &[u8] = b"system.posix_acl_access";
const MAX_XATTR_BYTES: usize = 64 * 1024;

pub fn carry_metadata(
    source: RawFd,
    staged: RawFd,
    metadata: &sys::Metadata,
    losses: &mut Losses,
) -> io::Result<()> {
    let made = sys::metadata_of(staged)?;
    let mut permissions = metadata.permissions;
    if made.owner_id != metadata.owner_id {
        permissions &= !0o4000;
        losses.ownership.insert("its owner");
    }
    if made.group_id != metadata.group_id && !give_group(staged, metadata.group_id) {
        losses.ownership.insert("its group");
        permissions = group_bits_of_another_group(permissions);
    }
    for name in attribute_names(source)? {
        if !copy_attribute(source, staged, &name)? {
            if name == ACCESS_ACL {
                permissions = group_bits_without_the_acl(permissions);
            }
            losses.lose_attribute(&name);
        }
    }
    sys::fchmod(staged, permissions)?;
    let special = metadata.permissions & 0o6000;
    if special != 0 && sys::metadata_of(staged)?.permissions & 0o6000 != special {
        losses.ownership.insert("its setuid or setgid bit");
    }
    sys::set_modified(staged, metadata.modified_nanoseconds)
}

fn group_bits_of_another_group(permissions: u32) -> u32 {
    permissions & (!0o2070 | ((permissions & 0o007) << 3))
}

fn group_bits_without_the_acl(permissions: u32) -> u32 {
    permissions & !0o070
}

fn give_group(descriptor: RawFd, group: u32) -> bool {
    unsafe { libc::fchown(descriptor, libc::uid_t::MAX, group) == 0 }
}

fn attribute_names(descriptor: RawFd) -> io::Result<Vec<Vec<u8>>> {
    let mut names = vec![0u8; MAX_XATTR_BYTES];
    let length = unsafe { libc::flistxattr(descriptor, names.as_mut_ptr().cast(), names.len()) };
    if length < 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::EOPNOTSUPP | libc::ENOSYS) => Ok(Vec::new()),
            _ => Err(error),
        };
    }
    Ok(names[..length as usize]
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty() && !assigned_by_the_system(name))
        .map(<[u8]>::to_vec)
        .collect())
}

fn assigned_by_the_system(name: &[u8]) -> bool {
    name.starts_with(b"btrfs.")
        || (name.starts_with(b"security.") && name != b"security.capability")
}

fn copy_attribute(source: RawFd, staged: RawFd, name: &[u8]) -> io::Result<bool> {
    let name = CString::new(name)?;
    let mut value = vec![0u8; MAX_XATTR_BYTES];
    let length = unsafe {
        libc::fgetxattr(
            source,
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    if length < 0 {
        return Err(io::Error::last_os_error());
    }
    let set = unsafe {
        libc::fsetxattr(
            staged,
            name.as_ptr(),
            value.as_ptr().cast(),
            length as usize,
            0,
        )
    };
    Ok(set == 0)
}

pub fn copy_tree(
    source: RawFd,
    destination_parent: RawFd,
    name: &[u8],
    on_created: &mut dyn FnMut(RawFd) -> io::Result<()>,
    losses: &mut Losses,
    cancelled: &AtomicBool,
) -> io::Result<Copied> {
    sys::mkdirat_exclusive(destination_parent, name, WORKING_DIRECTORY_MODE)?;
    let staged = owned(sys::open_directory_no_symlinks(destination_parent, name)?);
    on_created(staged.as_raw_fd())?;
    let mut copied = Copied { files: 0, bytes: 0 };
    copy_children(source, staged, &mut copied, losses, cancelled)?;
    Ok(copied)
}

struct Frame {
    source: OwnedFd,
    destination: OwnedFd,
    path: Vec<Vec<u8>>,
    metadata: sys::Metadata,
    names: Names,
}

impl Frame {
    fn enter(
        source: OwnedFd,
        destination: OwnedFd,
        path: Vec<Vec<u8>>,
        store: &Store,
        cancelled: &AtomicBool,
    ) -> io::Result<Frame> {
        let mut stream =
            sys::Directory::from_descriptor(sys::duplicate(source.as_raw_fd())?.into_raw_fd())?;
        let names = Names::read(&mut stream, store, cancelled)?;
        Ok(Frame {
            metadata: sys::metadata_of(source.as_raw_fd())?,
            source,
            destination,
            path,
            names,
        })
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct FirstCopy {
    directory: Vec<Vec<u8>>,
    name: Vec<u8>,
    device: u64,
    inode: u64,
}

fn link_to(root: RawFd, first: &FirstCopy, destination: RawFd, name: &[u8]) -> io::Result<()> {
    let mut directory = sys::duplicate(root)?;
    for component in &first.directory {
        directory = owned(sys::open_child_directory(
            directory.as_raw_fd(),
            component,
            false,
        )?);
    }
    sys::linkat(directory.as_raw_fd(), &first.name, destination, name)?;
    let linked = sys::metadata_at(destination, name)?;
    if linked.device != first.device || linked.inode != first.inode {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a file inside the copy changed while it was being written, so it was not published",
        ));
    }
    Ok(())
}

fn copy_children(
    source: RawFd,
    destination: OwnedFd,
    copied: &mut Copied,
    losses: &mut Losses,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let root = sys::duplicate(destination.as_raw_fd())?;
    let mut first_copies = crate::inode_map::Map::<FirstCopy>::new();
    let store = Store::default();
    let mut stack = vec![Frame::enter(
        sys::duplicate(source)?,
        destination,
        Vec::new(),
        &store,
        cancelled,
    )?];
    while let Some(frame) = stack.last_mut() {
        let Some(name) = frame.names.pop()? else {
            let finished = stack.pop().expect("the frame being copied is on the stack");
            carry_metadata(
                finished.source.as_raw_fd(),
                finished.destination.as_raw_fd(),
                &finished.metadata,
                losses,
            )?;
            sys::fsync(finished.destination.as_raw_fd())?;
            continue;
        };
        check(cancelled)?;
        let source = frame.source.as_raw_fd();
        let destination = frame.destination.as_raw_fd();
        let metadata = sys::metadata_at(source, &name)?;
        match metadata.kind {
            EntryKind::Directory => {
                let mut path = frame.path.clone();
                if stack.len() > crate::subtree::MAX_DEPTH {
                    return Err(crate::subtree::too_deep());
                }
                let child = owned(sys::open_child_directory(source, &name, false)?);
                sys::mkdirat_exclusive(destination, &name, WORKING_DIRECTORY_MODE)?;
                let into = owned(sys::open_directory_no_symlinks(destination, &name)?);
                path.push(name);
                stack.push(Frame::enter(child, into, path, &store, cancelled)?);
            }
            EntryKind::File => {
                let key = (metadata.device, metadata.inode);
                if metadata.link_count > 1
                    && let Some(first) = first_copies.get(&key)?
                {
                    link_to(root.as_raw_fd(), &first, destination, &name)?;
                    continue;
                }
                let descriptor = owned(sys::openat_read_no_symlinks(source, &name)?);
                let bytes = copy_file(
                    descriptor.as_raw_fd(),
                    destination,
                    &name,
                    &mut |_| Ok(()),
                    losses,
                    cancelled,
                )?;
                copied.files += 1;
                copied.bytes += bytes;
                if metadata.link_count > 1 {
                    let made = sys::metadata_at(destination, &name)?;
                    first_copies.insert(
                        key,
                        FirstCopy {
                            directory: frame.path.clone(),
                            name,
                            device: made.device,
                            inode: made.inode,
                        },
                    )?;
                }
            }
            EntryKind::Symlink => {
                let target = sys::readlinkat(source, &name)?;
                sys::symlinkat(&target, destination, &name)?;
            }
            EntryKind::Other => {
                return Err(io::Error::other(
                    "the tree holds something that is not a file, directory, or link",
                ));
            }
        }
    }
    Ok(())
}

fn owned(descriptor: RawFd) -> OwnedFd {
    unsafe { OwnedFd::from_raw_fd(descriptor) }
}

fn write_all(descriptor: RawFd, bytes: &[u8], offset: u64) -> io::Result<()> {
    let mut written = 0;
    while written < bytes.len() {
        let result = unsafe {
            libc::pwrite(
                descriptor,
                bytes[written..].as_ptr() as *const libc::c_void,
                bytes.len() - written,
                (offset + written as u64) as libc::off_t,
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if result == 0 {
            return Err(io::Error::other("the write made no progress"));
        }
        written += result as usize;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Sandbox;

    #[test]
    fn cancellation_during_read_back_keeps_the_source_and_staged_copy_intact() {
        use std::os::fd::AsRawFd;
        let sandbox = Sandbox::new("transfer-cancel-verify");
        sandbox.file(b"source.bin", 4096);
        sandbox.file(b"staged.bin", 4096);
        let staged = std::fs::File::open(sandbox.path().join("staged.bin")).unwrap();
        let expected = content::full_digest(staged.as_raw_fd()).unwrap();
        let error = verify(staged.as_raw_fd(), &expected, &AtomicBool::new(true)).unwrap_err();
        assert!(is_cancelled(&error));
        assert!(sandbox.path().join("source.bin").exists());
        assert!(sandbox.path().join("staged.bin").exists());
    }

    #[test]
    fn the_caller_learns_what_was_created_before_a_byte_is_copied() {
        let sandbox = Sandbox::new("transfer-created");
        sandbox.file(b"source.bin", 4096);
        let parent = sys::open_root(&sandbox.bytes()).unwrap();
        let source = sys::openat_read_no_symlinks(parent, b"source.bin").unwrap();
        let mut seen = None;
        copy_file(
            source,
            parent,
            b"copy.bin",
            &mut |descriptor| {
                let metadata = sys::metadata_of(descriptor)?;
                seen = Some((metadata.inode, metadata.apparent_bytes));
                Ok(())
            },
            &mut Losses::default(),
            &AtomicBool::new(false),
        )
        .unwrap();
        let copied = sys::metadata_at(parent, b"copy.bin").unwrap();
        sys::close(source);
        sys::close(parent);
        assert_eq!(
            seen,
            Some((copied.inode, 0)),
            "the hook ran on the new, still empty file"
        );
    }

    #[test]
    fn a_hook_that_fails_stops_the_copy() {
        let sandbox = Sandbox::new("transfer-hook-fails");
        sandbox.file(b"source.bin", 4096);
        let parent = sys::open_root(&sandbox.bytes()).unwrap();
        let source = sys::openat_read_no_symlinks(parent, b"source.bin").unwrap();
        let outcome = copy_file(
            source,
            parent,
            b"copy.bin",
            &mut |_| Err(io::Error::other("the journal refused")),
            &mut Losses::default(),
            &AtomicBool::new(false),
        );
        sys::close(source);
        sys::close(parent);
        assert!(outcome.is_err());
    }

    fn allocated(path: &std::path::Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).unwrap().blocks() * 512
    }

    fn sparse(sandbox: &Sandbox, name: &str, data: &[u64], length: u64) -> Option<()> {
        use std::os::unix::fs::FileExt;
        let path = sandbox.path().join(name);
        let file = std::fs::File::create(&path).unwrap();
        for offset in data {
            file.write_all_at(&[7u8; 4096], *offset).unwrap();
        }
        file.set_len(length).unwrap();
        drop(file);
        (allocated(&path) < length / 2).then_some(())
    }

    fn copied(sandbox: &Sandbox, from: &[u8], to: &[u8]) -> u64 {
        let parent = sys::open_root(&sandbox.bytes()).unwrap();
        let source = sys::openat_read_no_symlinks(parent, from).unwrap();
        let bytes = copy_file(
            source,
            parent,
            to,
            &mut |_| Ok(()),
            &mut Losses::default(),
            &AtomicBool::new(false),
        )
        .unwrap();
        sys::close(source);
        sys::close(parent);
        bytes
    }

    #[test]
    fn a_sparse_file_arrives_with_its_holes() {
        const LENGTH: u64 = 16 * 1024 * 1024;
        for (name, data) in [
            ("leading-data", &[0, 8 * 1024 * 1024][..]),
            ("leading-hole", &[4 * 1024 * 1024][..]),
            ("only-holes", &[][..]),
            ("ends-in-data", &[0, LENGTH - 4096][..]),
        ] {
            let sandbox = Sandbox::new(&format!("transfer-sparse-{name}"));
            if sparse(&sandbox, "source.img", data, LENGTH).is_none() {
                eprintln!("{name}: this filesystem does not keep holes; nothing to check");
                continue;
            }
            assert_eq!(copied(&sandbox, b"source.img", b"copy.img"), LENGTH);

            let source = sandbox.path().join("source.img");
            let copy = sandbox.path().join("copy.img");
            assert_eq!(std::fs::metadata(&copy).unwrap().len(), LENGTH, "{name}");
            assert!(
                allocated(&copy) <= allocated(&source) + 1024 * 1024,
                "{name}: the copy allocated {} bytes for a source that holds {}",
                allocated(&copy),
                allocated(&source),
            );
            assert!(
                std::fs::read(&copy).unwrap() == std::fs::read(&source).unwrap(),
                "{name}: the copy reads back as different bytes",
            );
        }
    }

    #[test]
    fn names_for_one_file_inside_a_tree_stay_one_file_when_it_is_copied() {
        use std::os::unix::fs::MetadataExt;
        let sandbox = Sandbox::new("transfer-hardlinks");
        sandbox.directory(b"work/inner/deeper");
        sandbox.directory(b"outside");
        sandbox.directory(b"elsewhere");
        sandbox.file(b"work/first", 8192);
        sandbox.hardlink(b"work/first", b"work/inner/second");
        sandbox.hardlink(b"work/first", b"work/inner/deeper/third");
        sandbox.file(b"work/alone", 4096);
        sandbox.file(b"outside/shared", 2048);
        sandbox.hardlink(b"outside/shared", b"work/inner/from-outside");

        let source = sys::open_root(&joined(&sandbox, b"work")).unwrap();
        let destination = sys::open_root(&joined(&sandbox, b"elsewhere")).unwrap();
        let outcome = copy_tree(
            source,
            destination,
            b"work",
            &mut |_| Ok(()),
            &mut Losses::default(),
            &AtomicBool::new(false),
        );
        sys::close(source);
        sys::close(destination);
        let copied = outcome.expect("the tree is copied");

        let copy = sandbox.path().join("elsewhere/work");
        let inode = |relative: &str| std::fs::metadata(copy.join(relative)).unwrap().ino();
        assert_eq!(inode("first"), inode("inner/second"));
        assert_eq!(inode("first"), inode("inner/deeper/third"));
        assert_eq!(std::fs::metadata(copy.join("first")).unwrap().nlink(), 3);
        assert_ne!(inode("first"), inode("alone"));
        assert_eq!(
            std::fs::metadata(copy.join("inner/from-outside"))
                .unwrap()
                .nlink(),
            1,
            "a name whose other names are outside the tree arrives as a file of its own",
        );
        assert_eq!(
            std::fs::read(copy.join("inner/deeper/third")).unwrap(),
            vec![b'x'; 8192]
        );
        assert_eq!(
            copied.bytes,
            8192 + 4096 + 2048,
            "a file's bytes are written once, however many names it has",
        );
    }

    fn joined(sandbox: &Sandbox, relative: &[u8]) -> Vec<u8> {
        let mut path = sandbox.bytes();
        path.push(b'/');
        path.extend_from_slice(relative);
        path
    }

    #[test]
    fn a_cancelled_copy_stops_and_says_why() {
        let sandbox = Sandbox::new("transfer-cancelled");
        sandbox.file(b"source.bin", 4 * COPY_BYTES);
        let parent = sys::open_root(&sandbox.bytes()).unwrap();
        let source = sys::openat_read_no_symlinks(parent, b"source.bin").unwrap();
        let outcome = copy_file(
            source,
            parent,
            b"copy.bin",
            &mut |_| Ok(()),
            &mut Losses::default(),
            &AtomicBool::new(true),
        );
        sys::close(source);
        sys::close(parent);
        let error = outcome.expect_err("a cancelled copy does not finish");
        assert!(is_cancelled(&error), "{error}");
    }

    fn set_attribute(file: &std::fs::File, name: &std::ffi::CStr, value: &[u8]) -> bool {
        unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            ) == 0
        }
    }

    fn acl(entries: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut bytes = 2u32.to_le_bytes().to_vec();
        for (tag, permissions, id) in entries {
            bytes.extend_from_slice(&tag.to_le_bytes());
            bytes.extend_from_slice(&permissions.to_le_bytes());
            bytes.extend_from_slice(&id.to_le_bytes());
        }
        bytes
    }

    fn copy_with_losses(sandbox: &Sandbox, from: &[u8], to: &[u8]) -> Losses {
        let parent = sys::open_root(&sandbox.bytes()).unwrap();
        let source = sys::openat_read_no_symlinks(parent, from).unwrap();
        let mut losses = Losses::default();
        copy_file(
            source,
            parent,
            to,
            &mut |_| Ok(()),
            &mut losses,
            &AtomicBool::new(false),
        )
        .unwrap();
        sys::close(source);
        sys::close(parent);
        losses
    }

    #[test]
    fn a_copy_keeps_extended_attributes_and_the_acl() {
        use std::os::unix::fs::PermissionsExt;
        const NOBODY: u32 = u32::MAX;
        let sandbox = Sandbox::new("transfer-attributes");
        let path = sandbox.file(b"source.bin", 100);
        let file = std::fs::File::open(&path).unwrap();
        let entries = acl(&[
            (0x01, 6, NOBODY),
            (0x02, 6, 65534),
            (0x04, 0, NOBODY),
            (0x10, 6, NOBODY),
            (0x20, 0, NOBODY),
        ]);
        if !set_attribute(&file, c"user.note", b"mine")
            || !set_attribute(&file, c"system.posix_acl_access", &entries)
        {
            eprintln!("this filesystem holds no attributes or ACLs; nothing to check");
            return;
        }
        assert!(
            copy_with_losses(&sandbox, b"source.bin", b"copy.bin")
                .describe("The copy")
                .is_none()
        );
        let copy = std::fs::File::open(sandbox.path().join("copy.bin")).unwrap();
        assert!(sys::xattrs_equal(file.as_raw_fd(), copy.as_raw_fd()).unwrap());
        assert_eq!(
            copy.metadata().unwrap().permissions().mode() & 0o7777,
            0o660
        );
    }

    #[test]
    fn an_acl_that_cannot_be_carried_is_reported_and_never_widens_the_group() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let sandbox = Sandbox::new("transfer-lost-attribute");
        let source = std::fs::File::open(sandbox.file(b"source.bin", 100)).unwrap();
        if !set_attribute(&source, c"user.note", b"mine") {
            eprintln!("this filesystem holds no attributes; nothing to check");
            return;
        }
        let staged = std::fs::File::open(sandbox.file(b"staged.bin", 100)).unwrap();
        sandbox.chmod(b"staged.bin", 0o400);
        let mut losses = Losses::default();
        let metadata = sys::metadata_of(source.as_raw_fd()).unwrap();
        carry_metadata(
            source.as_raw_fd(),
            staged.as_raw_fd(),
            &metadata,
            &mut losses,
        )
        .unwrap();
        assert_eq!(losses.attributes().as_deref(), Some("user.note"));

        assert_eq!(group_bits_without_the_acl(0o660), 0o600);
        assert_eq!(group_bits_of_another_group(0o6764), 0o4744);
    }

    #[test]
    fn a_copy_that_belongs_to_somebody_else_says_so() {
        let sandbox = Sandbox::new("transfer-owner");
        let source = std::fs::File::open(sandbox.file(b"theirs", 10)).unwrap();
        let staged = std::fs::File::open(sandbox.file(b"staged", 10)).unwrap();
        let mut metadata = sys::metadata_of(source.as_raw_fd()).unwrap();
        metadata.owner_id += 1;
        let mut losses = Losses::default();
        carry_metadata(
            source.as_raw_fd(),
            staged.as_raw_fd(),
            &metadata,
            &mut losses,
        )
        .unwrap();
        assert_eq!(
            losses.describe("The copy").as_deref(),
            Some("The copy could not keep: its owner.")
        );
    }

    #[test]
    fn labels_the_system_assigns_are_not_expected_to_arrive() {
        for (name, assigned) in [
            (&b"security.selinux"[..], true),
            (b"btrfs.compression", true),
            (b"security.capability", false),
            (b"user.note", false),
            (b"system.posix_acl_access", false),
        ] {
            assert_eq!(assigned_by_the_system(name), assigned);
        }
    }

    #[test]
    fn setuid_and_setgid_survive_the_write() {
        let sandbox = Sandbox::new("transfer-setuid");
        sandbox.file(b"tool", 100);
        sandbox.chmod(b"tool", 0o6755);
        assert!(
            copy_with_losses(&sandbox, b"tool", b"copy")
                .describe("The copy")
                .is_none()
        );
        let copy = sys::metadata_at(libc::AT_FDCWD, &joined(&sandbox, b"copy")).unwrap();
        assert_eq!(copy.permissions, 0o6755);
    }

    #[test]
    fn a_moved_tree_keeps_its_directories_modification_times() {
        let sandbox = Sandbox::new("transfer-directory-times");
        sandbox.directory(b"work/inner");
        sandbox.directory(b"elsewhere");
        sandbox.file(b"work/inner/file", 10);
        for (relative, seconds) in [
            (&b"work/inner"[..], 1_000_000_000),
            (b"work", 1_100_000_000),
        ] {
            let directory = sys::open_root(&joined(&sandbox, relative)).unwrap();
            sys::set_modified(directory, seconds * 1_000_000_000).unwrap();
            sys::close(directory);
        }
        let source = sys::open_root(&joined(&sandbox, b"work")).unwrap();
        let destination = sys::open_root(&joined(&sandbox, b"elsewhere")).unwrap();
        copy_tree(
            source,
            destination,
            b"work",
            &mut |_| Ok(()),
            &mut Losses::default(),
            &AtomicBool::new(false),
        )
        .expect("the tree is copied");
        sys::close(source);
        sys::close(destination);
        for (relative, seconds) in [
            (&b"elsewhere/work"[..], 1_100_000_000),
            (b"elsewhere/work/inner", 1_000_000_000),
        ] {
            let copy = sys::metadata_at(libc::AT_FDCWD, &joined(&sandbox, relative)).unwrap();
            assert_eq!(copy.modified_nanoseconds, seconds * 1_000_000_000);
        }
    }
}
