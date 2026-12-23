use std::ffi::{CString, c_void};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::io::RawFd;
use std::sync::OnceLock;

pub fn duplicate(descriptor: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: the caller owns the descriptor for the duration of this call.
    unsafe { BorrowedFd::borrow_raw(descriptor) }.try_clone_to_owned()
}

#[derive(Debug)]
pub struct Metadata {
    pub kind: EntryKind,
    pub device: u64,
    pub inode: u64,
    pub mount_id: u64,
    pub link_count: u64,
    pub apparent_bytes: u64,
    pub allocated_bytes: u64,
    pub owner_id: u32,
    pub group_id: u32,
    pub permissions: u32,
    pub modified_nanoseconds: u64,
    pub created_nanoseconds: Option<u64>,
    pub writable_by_anyone_without_sticky: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

impl EntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EntryKind::File => "file",
            EntryKind::Directory => "directory",
            EntryKind::Symlink => "symlink",
            EntryKind::Other => "other",
        }
    }

    pub fn code(self) -> i64 {
        match self {
            EntryKind::File => 0,
            EntryKind::Directory => 1,
            EntryKind::Symlink => 2,
            EntryKind::Other => 3,
        }
    }

    pub fn from_code(code: i64) -> EntryKind {
        match code {
            0 => EntryKind::File,
            1 => EntryKind::Directory,
            2 => EntryKind::Symlink,
            _ => EntryKind::Other,
        }
    }
}

pub fn openat2_available() -> Result<(), io::Error> {
    let directory = CString::new("/").expect("a literal without a NUL byte");
    let descriptor = openat2_raw(
        libc::AT_FDCWD,
        &directory,
        (libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY) as u64,
        libc::RESOLVE_NO_MAGICLINKS,
    )?;
    close(descriptor);
    Ok(())
}

pub fn open_root(path: &[u8]) -> io::Result<RawFd> {
    let name = cstring(path)?;
    let descriptor = unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(descriptor)
}

pub fn descriptor_path(descriptor: RawFd) -> io::Result<Vec<u8>> {
    let link = std::fs::read_link(format!("/proc/self/fd/{descriptor}"))?;
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(link.as_os_str()).to_vec();
    if bytes.first() != Some(&b'/') {
        return Err(io::Error::from_raw_os_error(libc::ENOENT));
    }
    Ok(bytes)
}

pub fn open_child_directory(
    parent: RawFd,
    name: &[u8],
    cross_filesystems: bool,
) -> io::Result<RawFd> {
    let child = cstring(name)?;
    let mut resolve =
        libc::RESOLVE_BENEATH | libc::RESOLVE_NO_MAGICLINKS | libc::RESOLVE_NO_SYMLINKS;
    if !cross_filesystems {
        resolve |= libc::RESOLVE_NO_XDEV;
    }
    openat2_raw(
        parent,
        &child,
        (libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW) as u64,
        resolve,
    )
}

pub fn open_directory_no_symlinks(parent: RawFd, name: &[u8]) -> io::Result<RawFd> {
    open_child_directory(parent, name, true)
}

pub fn open_directory_to_traverse(parent: RawFd, name: &[u8]) -> io::Result<RawFd> {
    let child = cstring(name)?;
    openat2_raw(
        parent,
        &child,
        (libc::O_PATH | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW) as u64,
        libc::RESOLVE_BENEATH | libc::RESOLVE_NO_MAGICLINKS | libc::RESOLVE_NO_SYMLINKS,
    )
}

pub fn openat_read_no_symlinks(parent: RawFd, name: &[u8]) -> io::Result<RawFd> {
    let child = cstring(name)?;
    openat2_raw(
        parent,
        &child,
        (libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW) as u64,
        libc::RESOLVE_BENEATH | libc::RESOLVE_NO_MAGICLINKS | libc::RESOLVE_NO_SYMLINKS,
    )
}

pub fn open_filesystem_root() -> io::Result<RawFd> {
    let name = CString::new("/").expect("a literal without a NUL byte");
    let descriptor = unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(descriptor)
}

pub fn mkdirat(parent: RawFd, name: &[u8], mode: u32) -> io::Result<()> {
    let child = cstring(name)?;
    let result = unsafe { libc::mkdirat(parent, child.as_ptr(), mode as libc::mode_t) };
    if result < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EEXIST) {
            return Ok(());
        }
        return Err(error);
    }
    Ok(())
}

pub fn mkdirat_exclusive(parent: RawFd, name: &[u8], mode: u32) -> io::Result<()> {
    let child = cstring(name)?;
    if unsafe { libc::mkdirat(parent, child.as_ptr(), mode as libc::mode_t) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn unlinkat(parent: RawFd, name: &[u8], directory: bool) -> io::Result<()> {
    let child = cstring(name)?;
    let flags = if directory { libc::AT_REMOVEDIR } else { 0 };
    let result = unsafe { libc::unlinkat(parent, child.as_ptr(), flags) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    #[cfg(test)]
    trace::record(trace::Event::Unlink {
        name: name.to_vec(),
    });
    Ok(())
}

pub fn renameat_no_replace(
    old_parent: RawFd,
    old_name: &[u8],
    new_parent: RawFd,
    new_name: &[u8],
) -> io::Result<()> {
    let old = cstring(old_name)?;
    let new = cstring(new_name)?;
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            old_parent,
            old.as_ptr(),
            new_parent,
            new.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    #[cfg(test)]
    trace::record(trace::Event::Rename {
        to: new_name.to_vec(),
    });
    Ok(())
}

pub fn linkat(
    old_parent: RawFd,
    old_name: &[u8],
    new_parent: RawFd,
    new_name: &[u8],
) -> io::Result<()> {
    let old = cstring(old_name)?;
    let new = cstring(new_name)?;
    let result = unsafe { libc::linkat(old_parent, old.as_ptr(), new_parent, new.as_ptr(), 0) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn renameat_exchange(
    first_parent: RawFd,
    first_name: &[u8],
    second_parent: RawFd,
    second_name: &[u8],
) -> io::Result<()> {
    let first = cstring(first_name)?;
    let second = cstring(second_name)?;
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            first_parent,
            first.as_ptr(),
            second_parent,
            second.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn readlinkat(parent: RawFd, name: &[u8]) -> io::Result<Vec<u8>> {
    let child = cstring(name)?;
    let mut capacity = 1024;
    loop {
        let mut buffer = vec![0u8; capacity];
        let written = unsafe {
            libc::readlinkat(
                parent,
                child.as_ptr(),
                buffer.as_mut_ptr() as *mut libc::c_char,
                buffer.len(),
            )
        };
        if written < 0 {
            return Err(io::Error::last_os_error());
        }
        let written = written as usize;
        if written < buffer.len() {
            buffer.truncate(written);
            return Ok(buffer);
        }
        if capacity >= 64 * 1024 {
            return Err(io::Error::other("the symlink's target is implausibly long"));
        }
        capacity *= 2;
    }
}

pub fn symlinkat(target: &[u8], parent: RawFd, name: &[u8]) -> io::Result<()> {
    let target = cstring(target)?;
    let child = cstring(name)?;
    let result = unsafe { libc::symlinkat(target.as_ptr(), parent, child.as_ptr()) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn fchmod(descriptor: RawFd, permissions: u32) -> io::Result<()> {
    let result = unsafe { libc::fchmod(descriptor, permissions as libc::mode_t) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn set_modified(descriptor: RawFd, nanoseconds: u64) -> io::Result<()> {
    let seconds = (nanoseconds / 1_000_000_000).try_into().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "The modification time does not fit this system's time type.",
        )
    })?;
    let times = [
        libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_OMIT,
        },
        libc::timespec {
            tv_sec: seconds,
            tv_nsec: (nanoseconds % 1_000_000_000) as i64,
        },
    ];
    let result = unsafe { libc::futimens(descriptor, times.as_ptr()) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn openat_create_exclusive(parent: RawFd, name: &[u8], mode: u32) -> io::Result<RawFd> {
    let child = cstring(name)?;
    openat2_creating(
        parent,
        &child,
        (libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC | libc::O_NOFOLLOW) as u64,
        libc::RESOLVE_BENEATH | libc::RESOLVE_NO_MAGICLINKS | libc::RESOLVE_NO_SYMLINKS,
        mode,
    )
}

pub fn xattrs_equal(left: RawFd, right: RawFd) -> io::Result<bool> {
    const MAX_XATTR_BYTES: usize = 64 * 1024;
    fn names(descriptor: RawFd) -> io::Result<Vec<u8>> {
        let mut names = vec![0u8; MAX_XATTR_BYTES];
        let length =
            unsafe { libc::flistxattr(descriptor, names.as_mut_ptr().cast(), names.len()) };
        if length < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EOPNOTSUPP) {
                return Ok(Vec::new());
            }
            return Err(error);
        }
        names.truncate(length as usize);
        Ok(names)
    }
    let left_names = names(left)?;
    let right_names = names(right)?;
    let mut left_names: Vec<_> = left_names
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .collect();
    let mut right_names: Vec<_> = right_names
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .collect();
    left_names.sort_unstable();
    right_names.sort_unstable();
    if left_names != right_names {
        return Ok(false);
    }
    let mut left_value = vec![0u8; MAX_XATTR_BYTES];
    let mut right_value = vec![0u8; MAX_XATTR_BYTES];
    for name in left_names {
        let name = cstring(name)?;
        let read = |descriptor, buffer: &mut Vec<u8>| -> io::Result<usize> {
            let length = unsafe {
                libc::fgetxattr(
                    descriptor,
                    name.as_ptr(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                )
            };
            if length < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(length as usize)
        };
        let left_length = read(left, &mut left_value)?;
        let right_length = read(right, &mut right_value)?;
        if left_length != right_length || left_value[..left_length] != right_value[..right_length] {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn available_bytes_at(path: &[u8]) -> io::Result<u64> {
    let name = cstring(path)?;
    let mut buffer = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    let result = unsafe { libc::statvfs(name.as_ptr(), buffer.as_mut_ptr()) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    let stat = unsafe { buffer.assume_init() };
    let unit = if stat.f_frsize == 0 {
        stat.f_bsize
    } else {
        stat.f_frsize
    };
    Ok(stat.f_bavail.saturating_mul(unit))
}

pub fn device_and_filesystem_of(path: &[u8]) -> io::Result<(u64, Option<u64>)> {
    let name = cstring(path)?;
    let descriptor = unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: open just returned this descriptor and nothing else holds it.
    let held = unsafe { OwnedFd::from_raw_fd(descriptor) };
    let metadata = metadata_of(held.as_raw_fd())?;
    let directory = match path.iter().rposition(|byte| *byte == b'/') {
        Some(slash) if metadata.kind != EntryKind::Directory => &path[..slash.max(1)],
        _ => path,
    };
    let device = metadata.device;
    if let Some(uuid) = filesystem_uuid(directory).or_else(|| listed_uuid(device)) {
        return Ok((device, Some(uuid)));
    }
    let mut buffer = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    if unsafe { libc::fstatfs(held.as_raw_fd(), buffer.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fsid_t is two C ints, the same eight bytes as a u64.
    let filesystem: u64 = unsafe { std::mem::transmute(buffer.assume_init().f_fsid) };
    Ok((device, (filesystem != 0).then_some(filesystem)))
}

#[repr(C)]
struct FilesystemUuid {
    length: u8,
    bytes: [u8; 16],
}

const FS_IOC_GETFSUUID: libc::c_ulong =
    (2 << 30) | ((size_of::<FilesystemUuid>() as libc::c_ulong) << 16) | (0x15 << 8);

fn filesystem_uuid(directory: &[u8]) -> Option<u64> {
    // SAFETY: open_root just returned this descriptor and nothing else holds it.
    let held = unsafe { OwnedFd::from_raw_fd(open_root(directory).ok()?) };
    let mut uuid = FilesystemUuid {
        length: 0,
        bytes: [0; 16],
    };
    // SAFETY: the request number carries the size of this buffer.
    let answered =
        unsafe { libc::ioctl(held.as_raw_fd(), FS_IOC_GETFSUUID as _, &raw mut uuid) } == 0;
    (answered && uuid.length == 16).then(|| folded(u128::from_be_bytes(uuid.bytes)))
}

fn listed_uuid(device: u64) -> Option<u64> {
    std::fs::read_dir("/dev/disk/by-uuid")
        .ok()?
        .flatten()
        .find(|entry| {
            std::fs::metadata(entry.path())
                .is_ok_and(|block| std::os::unix::fs::MetadataExt::rdev(&block) == device)
        })
        .and_then(|entry| {
            let digits = entry.file_name().to_str()?.replace('-', "");
            u128::from_str_radix(&digits, 16).ok()
        })
        .map(folded)
}

fn folded(uuid: u128) -> u64 {
    (uuid >> 64) as u64 ^ uuid as u64
}

pub fn raise_descriptor_limit() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0
        && limit.rlim_cur < limit.rlim_max
    {
        limit.rlim_cur = limit.rlim_max;
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) };
    }
}

pub fn fsync(descriptor: RawFd) -> io::Result<()> {
    if unsafe { libc::fsync(descriptor) } < 0 {
        return Err(io::Error::last_os_error());
    }
    #[cfg(test)]
    trace::record(trace::Event::Fsync {
        inode: metadata_of(descriptor).map_or(0, |metadata| metadata.inode),
    });
    Ok(())
}

#[cfg(test)]
pub mod trace {
    use std::cell::RefCell;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Event {
        Fsync { inode: u64 },
        Rename { to: Vec<u8> },
        Unlink { name: Vec<u8> },
    }

    thread_local! {
        static EVENTS: RefCell<Option<Vec<Event>>> = const { RefCell::new(None) };
    }

    pub fn start() {
        EVENTS.with(|events| *events.borrow_mut() = Some(Vec::new()));
    }

    pub fn take() -> Vec<Event> {
        EVENTS.with(|events| events.borrow_mut().take().unwrap_or_default())
    }

    pub(super) fn record(event: Event) {
        EVENTS.with(|events| {
            if let Some(events) = events.borrow_mut().as_mut() {
                events.push(event);
            }
        });
    }
}

fn openat2_raw(parent: RawFd, name: &CString, flags: u64, resolve: u64) -> io::Result<RawFd> {
    openat2_creating(parent, name, flags, resolve, 0)
}

fn openat2_creating(
    parent: RawFd,
    name: &CString,
    flags: u64,
    resolve: u64,
    mode: u32,
) -> io::Result<RawFd> {
    // SAFETY: open_how is plain integers and the kernel requires any unnamed tail to be zero.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = flags;
    how.mode = u64::from(mode);
    how.resolve = resolve;
    let result = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent,
            name.as_ptr(),
            &how as *const libc::open_how as *const c_void,
            size_of::<libc::open_how>(),
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result as RawFd)
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct StatxTimestamp {
    tv_sec: i64,
    tv_nsec: u32,
    reserved: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct RawStatx {
    stx_mask: u32,
    stx_blksize: u32,
    stx_attributes: u64,
    stx_nlink: u32,
    stx_uid: u32,
    stx_gid: u32,
    stx_mode: u16,
    spare0: u16,
    stx_ino: u64,
    stx_size: u64,
    stx_blocks: u64,
    stx_attributes_mask: u64,
    stx_atime: StatxTimestamp,
    stx_btime: StatxTimestamp,
    stx_ctime: StatxTimestamp,
    stx_mtime: StatxTimestamp,
    stx_rdev_major: u32,
    stx_rdev_minor: u32,
    stx_dev_major: u32,
    stx_dev_minor: u32,
    stx_mnt_id: u64,
    stx_dio_mem_align: u32,
    stx_dio_offset_align: u32,
    spare3: [u64; 12],
}

const _: () = assert!(size_of::<RawStatx>() == 0x100);

const AT_STATX_DONT_SYNC: libc::c_int = 0x4000;
const STATX_TYPE: u32 = 0x0001;
const STATX_BASIC_STATS: u32 = 0x07ff;
const STATX_BTIME: u32 = 0x0800;
const STATX_MNT_ID: u32 = 0x1000;

fn raw_statx(parent: RawFd, name: &CString, flags: libc::c_int, mask: u32) -> io::Result<RawStatx> {
    let mut buffer = std::mem::MaybeUninit::<RawStatx>::zeroed();
    let result = unsafe {
        libc::syscall(
            libc::SYS_statx,
            parent,
            name.as_ptr(),
            flags,
            mask,
            buffer.as_mut_ptr(),
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: every field is an integer, so whatever the kernel left alone is a valid zero.
    Ok(unsafe { buffer.assume_init() })
}

pub fn metadata_at(parent: RawFd, name: &[u8]) -> io::Result<Metadata> {
    metadata_at_flags(
        parent,
        name,
        libc::AT_SYMLINK_NOFOLLOW | AT_STATX_DONT_SYNC | libc::AT_NO_AUTOMOUNT,
    )
}

pub fn metadata_at_mounting(parent: RawFd, name: &[u8]) -> io::Result<Metadata> {
    metadata_at_flags(parent, name, libc::AT_SYMLINK_NOFOLLOW | AT_STATX_DONT_SYNC)
}

fn metadata_at_flags(parent: RawFd, name: &[u8], flags: libc::c_int) -> io::Result<Metadata> {
    let child = cstring(name)?;
    let stat = raw_statx(
        parent,
        &child,
        flags,
        STATX_BASIC_STATS | STATX_MNT_ID | STATX_BTIME,
    )?;

    let mode = u32::from(stat.stx_mode);
    let kind = match mode & libc::S_IFMT {
        libc::S_IFREG => EntryKind::File,
        libc::S_IFDIR => EntryKind::Directory,
        libc::S_IFLNK => EntryKind::Symlink,
        _ => EntryKind::Other,
    };

    let device = device_number(stat.stx_dev_major, stat.stx_dev_minor);
    let mount_id = if stat.stx_mask & STATX_MNT_ID != 0 {
        stat.stx_mnt_id
    } else {
        device
    };

    let shared_write = mode & (libc::S_IWGRP | libc::S_IWOTH) != 0;
    let sticky = mode & libc::S_ISVTX != 0;

    Ok(Metadata {
        kind,
        device,
        inode: stat.stx_ino,
        mount_id,
        link_count: u64::from(stat.stx_nlink),
        apparent_bytes: stat.stx_size,
        allocated_bytes: stat.stx_blocks.saturating_mul(512),
        owner_id: stat.stx_uid,
        group_id: stat.stx_gid,
        permissions: mode & 0o7777,
        modified_nanoseconds: nanoseconds(stat.stx_mtime.tv_sec, stat.stx_mtime.tv_nsec),
        created_nanoseconds: (stat.stx_mask & STATX_BTIME != 0)
            .then(|| nanoseconds(stat.stx_btime.tv_sec, stat.stx_btime.tv_nsec)),
        writable_by_anyone_without_sticky: shared_write && !sticky,
    })
}

pub fn mount_id_at(parent: RawFd, name: &[u8]) -> io::Result<Option<u64>> {
    // Asking for no attributes is the one stat another user's FUSE mount answers.
    let stat = raw_statx(
        parent,
        &cstring(name)?,
        libc::AT_SYMLINK_NOFOLLOW | AT_STATX_DONT_SYNC | libc::AT_NO_AUTOMOUNT,
        0,
    )?;
    Ok((stat.stx_mask & STATX_MNT_ID != 0).then_some(stat.stx_mnt_id))
}

pub const BTRFS_SUBVOLUME_ROOT_INODE: u64 = 256;

#[repr(C)]
struct BtrfsSubvolume {
    before_parent_uuid: [u8; 312],
    parent_uuid: [u8; 16],
    after_parent_uuid: [u64; 22],
}

const _: () = assert!(size_of::<BtrfsSubvolume>() == 504);

const BTRFS_IOC_GET_SUBVOL_INFO: libc::c_ulong =
    (2 << 30) | ((size_of::<BtrfsSubvolume>() as libc::c_ulong) << 16) | (0x94 << 8) | 60;

pub fn is_btrfs_snapshot(directory: RawFd) -> bool {
    let mut information = std::mem::MaybeUninit::<BtrfsSubvolume>::zeroed();
    // SAFETY: the request number carries the size of this buffer, and every field is an integer.
    unsafe {
        // The kernel answers a nested subvolume with 1, not 0.
        libc::ioctl(
            directory,
            BTRFS_IOC_GET_SUBVOL_INFO as _,
            information.as_mut_ptr(),
        ) >= 0
            && information.assume_init().parent_uuid != [0; 16]
    }
}

pub fn target_exists(parent: RawFd, name: &[u8]) -> bool {
    let Ok(child) = cstring(name) else {
        return false;
    };
    raw_statx(
        parent,
        &child,
        AT_STATX_DONT_SYNC | libc::AT_NO_AUTOMOUNT,
        STATX_TYPE,
    )
    .map_or_else(
        |error| {
            !matches!(
                error.raw_os_error(),
                Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP)
            )
        },
        |_| true,
    )
}

pub fn metadata_of(descriptor: RawFd) -> io::Result<Metadata> {
    let mut metadata =
        metadata_at_flags(descriptor, b"", libc::AT_EMPTY_PATH | AT_STATX_DONT_SYNC)?;
    if metadata.writable_by_anyone_without_sticky
        && metadata.kind == EntryKind::Directory
        && metadata.permissions & libc::S_IWOTH == 0
        && belongs_to_this_user_alone(&metadata)
        && has_no_access_list(descriptor)
    {
        metadata.writable_by_anyone_without_sticky = false;
    }
    Ok(metadata)
}

fn belongs_to_this_user_alone(metadata: &Metadata) -> bool {
    static PRIVATE_GROUP: OnceLock<Option<u32>> = OnceLock::new();
    let user = unsafe { libc::geteuid() };
    metadata.owner_id == user
        && *PRIVATE_GROUP.get_or_init(|| {
            let services = match std::fs::read_to_string("/etc/nsswitch.conf") {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return None,
                read => read.unwrap_or_default(),
            };
            if !accounts_are_local(&services) {
                return None;
            }
            private_group(
                user,
                &std::fs::read_to_string("/etc/passwd").ok()?,
                &std::fs::read_to_string("/etc/group").ok()?,
            )
        }) == Some(metadata.group_id)
}

fn accounts_are_local(services: &str) -> bool {
    services
        .lines()
        .filter_map(|line| line.split('#').next()?.split_once(':'))
        .filter(|(database, _)| matches!(database.trim(), "passwd" | "group" | "initgroups"))
        .flat_map(|(_, sources)| sources.split(['[', ']']).step_by(2))
        .flat_map(str::split_whitespace)
        .all(|source| matches!(source, "files" | "compat" | "systemd" | "altfiles"))
}

fn private_group(user: u32, accounts: &str, groups: &str) -> Option<u32> {
    let accounts: Vec<(&str, u32, u32)> = accounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            let user = fields.nth(1)?.parse().ok()?;
            Some((name, user, fields.next()?.parse().ok()?))
        })
        .collect();
    let (name, _, group) = *accounts.iter().find(|(_, id, _)| *id == user)?;
    if accounts
        .iter()
        .any(|(_, id, primary)| *id != user && *primary == group)
    {
        return None;
    }
    let mut listed = groups.lines().filter_map(|line| {
        let mut fields = line.split(':');
        let id: u32 = fields.nth(2)?.parse().ok()?;
        (id == group).then(|| fields.next().unwrap_or(""))
    });
    let members = listed.next()?;
    (listed.next().is_none()
        && members
            .split(',')
            .all(|member| member.trim().is_empty() || member.trim() == name))
    .then_some(group)
}

fn has_no_access_list(descriptor: RawFd) -> bool {
    let Ok(path) = CString::new(format!("/proc/self/fd/{descriptor}")) else {
        return false;
    };
    let length = unsafe {
        libc::getxattr(
            path.as_ptr(),
            c"system.posix_acl_access".as_ptr(),
            std::ptr::null_mut(),
            0,
        )
    };
    length < 0
        && matches!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ENODATA | libc::EOPNOTSUPP)
        )
}

fn device_number(major: u32, minor: u32) -> u64 {
    libc::makedev(major, minor)
}

fn nanoseconds(seconds: i64, nanoseconds: u32) -> u64 {
    if seconds < 0 {
        return 0;
    }
    (seconds as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::from(nanoseconds))
}

pub fn close(descriptor: RawFd) {
    let result = unsafe { libc::close(descriptor) };
    debug_assert!(
        result == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::EBADF),
        "descriptor {descriptor} was closed although nothing owned it any more",
    );
}

fn cstring(bytes: &[u8]) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

pub struct Directory {
    stream: *mut libc::DIR,
}

impl Directory {
    pub fn from_descriptor(descriptor: RawFd) -> io::Result<Directory> {
        let stream = unsafe { libc::fdopendir(descriptor) };
        if stream.is_null() {
            let error = io::Error::last_os_error();
            close(descriptor);
            return Err(error);
        }
        Ok(Directory { stream })
    }

    pub fn descriptor(&self) -> RawFd {
        unsafe { libc::dirfd(self.stream) }
    }

    pub fn next_name(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            // SAFETY: errno is thread-local; clearing it is what tells end-of-stream from failure.
            unsafe { *libc::__errno_location() = 0 };
            let entry = unsafe { libc::readdir64(self.stream) };
            if entry.is_null() {
                let error = io::Error::last_os_error();
                return match error.raw_os_error() {
                    Some(0) | None => Ok(None),
                    _ => Err(error),
                };
            }
            let name = unsafe { name_bytes(&(*entry).d_name) };
            if name == b"." || name == b".." {
                continue;
            }
            return Ok(Some(name));
        }
    }
}

unsafe fn name_bytes(field: &[libc::c_char]) -> Vec<u8> {
    let mut name = Vec::new();
    for byte in field {
        if *byte == 0 {
            break;
        }
        name.push(*byte as u8);
    }
    name
}

impl Drop for Directory {
    fn drop(&mut self) {
        unsafe { libc::closedir(self.stream) };
    }
}

// SAFETY: only the thread that owns the walk ever touches the stream.
unsafe impl Send for Directory {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Sandbox;

    #[test]
    fn the_mount_of_an_entry_is_known_without_reading_its_attributes() {
        let root = open_root(b"/").unwrap();
        for name in [&b"proc"[..], b"usr"] {
            let metadata = metadata_at(root, name).unwrap();
            assert_eq!(mount_id_at(root, name).unwrap(), Some(metadata.mount_id));
        }
        close(root);
    }

    #[test]
    fn the_raw_statx_call_reads_what_lstat_reads() {
        use std::os::unix::fs::MetadataExt;
        let sandbox = Sandbox::new("sys-raw-statx");
        sandbox.file(b"file", 70_000);
        sandbox.directory(b"directory");
        sandbox.symlink(b"/nonexistent/target", b"link");
        sandbox.hardlink(b"file", b"second-name");
        sandbox.chmod(b"directory", 0o1750);
        let parent = open_root(&sandbox.bytes()).unwrap();

        for (name, kind) in [
            (&b"file"[..], EntryKind::File),
            (b"directory", EntryKind::Directory),
            (b"link", EntryKind::Symlink),
        ] {
            let ours = metadata_at(parent, name).unwrap();
            let theirs =
                std::fs::symlink_metadata(sandbox.path().join(std::str::from_utf8(name).unwrap()))
                    .unwrap();
            let label = String::from_utf8_lossy(name);
            assert_eq!(ours.kind, kind, "{label}");
            assert_eq!(ours.device, theirs.dev(), "{label}");
            assert_eq!(ours.inode, theirs.ino(), "{label}");
            assert_eq!(ours.link_count, theirs.nlink(), "{label}");
            assert_eq!(ours.apparent_bytes, theirs.size(), "{label}");
            assert_eq!(ours.allocated_bytes, theirs.blocks() * 512, "{label}");
            assert_eq!(ours.owner_id, theirs.uid(), "{label}");
            assert_eq!(ours.group_id, theirs.gid(), "{label}");
            assert_eq!(ours.permissions, theirs.mode() & 0o7777, "{label}");
            assert_eq!(
                ours.modified_nanoseconds,
                theirs.mtime() as u64 * 1_000_000_000 + theirs.mtime_nsec() as u64,
                "{label}"
            );
        }
        assert_eq!(metadata_at(parent, b"file").unwrap().link_count, 2);
        assert_eq!(
            metadata_at(parent, b"directory").unwrap().permissions,
            0o1750,
            "the sticky bit comes through"
        );

        let descriptor = openat_read_no_symlinks(parent, b"file").unwrap();
        let through_descriptor = metadata_of(descriptor).unwrap();
        assert_eq!(
            through_descriptor.inode,
            metadata_at(parent, b"file").unwrap().inode
        );
        close(descriptor);

        assert!(target_exists(parent, b"file"));
        assert!(
            !target_exists(parent, b"link"),
            "a dangling link resolves to nothing"
        );
        assert_eq!(
            metadata_at(parent, b"missing").unwrap_err().raw_os_error(),
            Some(libc::ENOENT),
            "an error comes back with its errno",
        );
        close(parent);
    }

    #[test]
    fn only_a_group_nobody_else_is_in_counts_as_private() {
        let accounts = "root:x:0:0::/root:/bin/sh\nana:x:1000:1000::/home/ana:/bin/sh\nben:x:1001:1001::/home/ben:/bin/sh\n";
        for (accounts, groups, expected) in [
            (accounts, "root:x:0:\nana:x:1000:\n", Some(1000)),
            (accounts, "ana:x:1000:ana\n", Some(1000)),
            (accounts, "ana:x:1000:ben\n", None),
            (accounts, "ana:x:1000:ana,ben\n", None),
            (accounts, "ana:x:1000:\nalias:x:1000:ben\n", None),
            (accounts, "root:x:0:\n", None),
            ("ben:x:1001:1001::/:/bin/sh\n", "ana:x:1000:\n", None),
            (
                "ana:x:1000:100::/:/bin/sh\nben:x:1001:100::/:/bin/sh\n",
                "users:x:100:\n",
                None,
            ),
        ] {
            assert_eq!(private_group(1000, accounts, groups), expected, "{groups}");
        }
    }

    #[test]
    fn a_private_group_needs_every_account_to_be_local() {
        for (services, local) in [
            ("", true),
            ("passwd: files\nhosts: dns\n", true),
            (
                "passwd: files systemd # sss\ngroup: files [SUCCESS=merge] systemd\n",
                true,
            ),
            ("passwd: compat\ngroup: files altfiles\n", true),
            ("passwd: files sss\ngroup: files\n", false),
            (
                "passwd: files\ngroup: files [NOTFOUND=continue] ldap\n",
                false,
            ),
            ("passwd: files\ninitgroups: files winbind\n", false),
        ] {
            assert_eq!(accounts_are_local(services), local, "{services}");
        }
    }

    #[test]
    fn a_filesystem_is_identified_by_its_uuid_whichever_way_that_is_read() {
        let sandbox = Sandbox::new("sys-filesystem-uuid");
        sandbox.file(b"file", 1);
        let of = |relative: &[u8]| {
            let mut path = sandbox.bytes();
            path.extend_from_slice(relative);
            device_and_filesystem_of(&path).unwrap()
        };
        let (device, filesystem) = of(b"/file");
        assert_eq!(of(b""), (device, filesystem));
        let uuid = filesystem_uuid(&sandbox.bytes());
        if uuid.is_some() {
            assert_eq!(filesystem, uuid);
        }
        let boot = std::os::unix::fs::MetadataExt::dev(&std::fs::metadata("/").unwrap());
        if let (Some(listed), Some(asked)) = (listed_uuid(boot), filesystem_uuid(b"/")) {
            assert_eq!(listed, asked);
        }
        assert_eq!(
            folded(0x0123_4567_89ab_cdef_0000_0000_0000_0001),
            0x0123_4567_89ab_cdee
        );
    }

    #[test]
    fn a_directory_writable_by_everybody_is_never_private() {
        let sandbox = Sandbox::new("sys-shared-directory");
        sandbox.directory(b"shared");
        let parent = open_root(&sandbox.bytes()).unwrap();
        for (mode, expected) in [
            (0o755, Some(false)),
            (0o777, Some(true)),
            (0o1777, Some(false)),
            (0o775, None),
        ] {
            sandbox.chmod(b"shared", mode);
            let descriptor = open_directory_no_symlinks(parent, b"shared").unwrap();
            let metadata = metadata_of(descriptor).unwrap();
            let expected = expected.unwrap_or(!belongs_to_this_user_alone(&metadata));
            assert_eq!(
                metadata.writable_by_anyone_without_sticky, expected,
                "{mode:o}"
            );
            close(descriptor);
        }
        close(parent);
    }

    #[test]
    fn a_directory_that_cannot_be_listed_can_still_be_traversed() {
        let sandbox = Sandbox::new("sys-traverse");
        sandbox.directory(b"locked/inside");
        sandbox.chmod(b"locked", 0o311);
        let parent = open_root(&sandbox.bytes()).unwrap();
        let locked = open_directory_to_traverse(parent, b"locked").unwrap();
        close(open_directory_no_symlinks(locked, b"inside").unwrap());
        close(locked);
        close(parent);
    }

    #[test]
    #[should_panic(expected = "closed although nothing owned it")]
    fn closing_a_descriptor_twice_is_caught_in_a_debug_build() {
        let sandbox = Sandbox::new("sys-double-close");
        sandbox.file(b"file", 1);
        let parent = open_root(&sandbox.bytes()).unwrap();
        let descriptor = openat_read_no_symlinks(parent, b"file").unwrap();
        close(parent);
        close(descriptor);
        close(descriptor);
    }
}
