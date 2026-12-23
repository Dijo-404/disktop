use std::ffi::CString;
use std::fs::File;
use std::io::Read;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use disktop_core::domain::paths::RawPath;

pub const STATFS_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_UNREAPED_CHILDREN: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatfsReading {
    pub block_size: u64,
    pub blocks: u64,
    pub free_blocks: u64,
    pub available_blocks: u64,
    pub total_inodes: u64,
    pub free_inodes: u64,
}

#[derive(Debug, Default)]
pub struct StatfsReader {
    unreaped: Mutex<Vec<(RawPath, libc::pid_t)>>,
}

type Reply = [u64; 7];

impl StatfsReader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn read(&self, mount_point: &RawPath) -> Result<StatfsReading, String> {
        let path = CString::new(mount_point.bytes()).map_err(|_| "EINVAL")?;
        self.isolated(mount_point, STATFS_TIMEOUT, || read_statvfs(&path))
    }

    // The kernel can hold statfs on a dead network mount forever, and a thread stuck there would keep the whole process from exiting.
    fn isolated(
        &self,
        mount_point: &RawPath,
        timeout: Duration,
        work: impl FnOnce() -> Reply,
    ) -> Result<StatfsReading, String> {
        {
            let mut unreaped = self.unreaped.lock().unwrap_or_else(PoisonError::into_inner);
            unreaped.retain(|(_, pid)| !reap(*pid, libc::WNOHANG));
            if unreaped.len() >= MAX_UNREAPED_CHILDREN
                || unreaped.iter().any(|(stuck, _)| stuck == mount_point)
            {
                return Err("ETIMEDOUT".into());
            }
        }

        let (reader, writer) = pipe().map_err(|error| error_code(&error))?;
        // SAFETY: the child makes only async-signal-safe calls, allocates nothing and leaves through _exit.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            // SAFETY: as above; the reply is a plain integer array written from the child's own stack.
            unsafe {
                close_all_except(writer.as_raw_fd());
                let reply = work();
                libc::write(
                    writer.as_raw_fd(),
                    reply.as_ptr().cast(),
                    size_of::<Reply>(),
                );
                libc::_exit(0);
            }
        }
        if pid < 0 {
            return Err(error_code(&std::io::Error::last_os_error()));
        }
        drop(writer);

        if !readable_within(&reader, timeout) {
            // SAFETY: pid is this process's own child, not yet reaped.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            if !reap(pid, libc::WNOHANG) {
                self.unreaped
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((mount_point.clone(), pid));
            }
            return Err("ETIMEDOUT".into());
        }
        let mut bytes = [0; size_of::<Reply>()];
        let answered = File::from(reader).read_exact(&mut bytes);
        reap(pid, 0);
        answered.map_err(|_| "EIO")?;
        let mut words = bytes
            .chunks_exact(8)
            .map(|word| u64::from_ne_bytes(word.try_into().unwrap_or_default()));
        let mut next = || words.next().unwrap_or_default();
        match next() {
            0 => Ok(StatfsReading {
                block_size: next(),
                blocks: next(),
                free_blocks: next(),
                available_blocks: next(),
                total_inodes: next(),
                free_inodes: next(),
            }),
            errno => Err(errno_name(errno as i32).into()),
        }
    }
}

#[allow(clippy::unnecessary_cast)]
fn read_statvfs(path: &CString) -> Reply {
    let mut facts = MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: path is NUL-terminated and facts is a zeroed statvfs, which is valid as plain integers.
    let (status, facts) = unsafe {
        let status = libc::statvfs(path.as_ptr(), facts.as_mut_ptr());
        (status, facts.assume_init())
    };
    if status != 0 {
        // SAFETY: errno is always readable.
        return [
            unsafe { *libc::__errno_location() } as u64,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
    }
    [
        0,
        block_unit(facts.f_frsize as u64, facts.f_bsize as u64),
        facts.f_blocks as u64,
        facts.f_bfree as u64,
        facts.f_bavail as u64,
        facts.f_files as u64,
        facts.f_ffree as u64,
    ]
}

fn block_unit(fragment_size: u64, block_size: u64) -> u64 {
    if fragment_size == 0 {
        block_size
    } else {
        fragment_size
    }
}

fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut ends = [0; 2];
    // SAFETY: ends holds two integers, and on success both are new descriptors owned here.
    unsafe {
        if libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok((OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])))
    }
}

// SAFETY: only for a forked child, which never uses the closed descriptors again.
unsafe fn close_all_except(kept: i32) {
    let kept = kept as u32;
    unsafe {
        if kept > 0 {
            libc::syscall(libc::SYS_close_range, 0u32, kept - 1, 0u32);
        }
        libc::syscall(libc::SYS_close_range, kept + 1, u32::MAX, 0u32);
    }
}

fn readable_within(reader: &OwnedFd, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let mut poll = libc::pollfd {
            fd: reader.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll describes one live descriptor for the length of the call.
        let ready = unsafe { libc::poll(&mut poll, 1, left.as_millis() as i32) };
        if ready > 0 {
            return true;
        }
        if left.is_zero() {
            return false;
        }
    }
}

fn reap(pid: libc::pid_t, flags: i32) -> bool {
    loop {
        // SAFETY: a null status pointer is allowed and pid is this process's own child.
        let answer = unsafe { libc::waitpid(pid, std::ptr::null_mut(), flags) };
        if answer == 0 {
            return false;
        }
        if answer > 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return true;
        }
    }
}

pub(super) fn error_code(error: &std::io::Error) -> String {
    match error.raw_os_error() {
        Some(errno) => errno_name(errno).into(),
        None => error.to_string(),
    }
}

fn errno_name(errno: i32) -> &'static str {
    match errno {
        libc::EACCES => "EACCES",
        libc::EPERM => "EPERM",
        libc::ENOENT => "ENOENT",
        libc::ENOTDIR => "ENOTDIR",
        libc::ELOOP => "ELOOP",
        libc::ENAMETOOLONG => "ENAMETOOLONG",
        libc::ENOTCONN => "ENOTCONN",
        libc::ECONNABORTED => "ECONNABORTED",
        libc::ECONNREFUSED => "ECONNREFUSED",
        libc::ESTALE => "ESTALE",
        libc::EHOSTDOWN => "EHOSTDOWN",
        libc::EHOSTUNREACH => "EHOSTUNREACH",
        libc::ENETUNREACH => "ENETUNREACH",
        libc::ETIMEDOUT => "ETIMEDOUT",
        libc::ENOSYS => "ENOSYS",
        libc::ENOMEM => "ENOMEM",
        libc::EAGAIN => "EAGAIN",
        libc::EMFILE => "EMFILE",
        libc::ENFILE => "ENFILE",
        libc::EOVERFLOW => "EOVERFLOW",
        libc::ENODEV => "ENODEV",
        _ => "EIO",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reading_matches_the_kernel_and_failures_do_not_poison_later_ones() {
        let directory = tempfile::tempdir().unwrap();
        let path =
            |name: &str| RawPath::from_utf8(&format!("{}{name}", directory.path().display()));
        let reader = StatfsReader::new();
        assert_eq!(reader.read(&path("/does-not-exist")), Err("ENOENT".into()));
        let expected = read_statvfs(&CString::new(path("").bytes()).unwrap());
        let actual = reader.read(&path("")).unwrap();
        assert_eq!(
            [actual.block_size, actual.blocks, actual.total_inodes],
            [expected[1], expected[2], expected[5]]
        );
        assert!(actual.blocks > 0);
        assert!(reader.unreaped.lock().unwrap().is_empty());
    }

    #[test]
    fn simultaneous_readings_of_one_healthy_mount_all_answer() {
        let reader = StatfsReader::new();
        let root = RawPath::from_utf8("/");
        std::thread::scope(|scope| {
            let readings: Vec<_> = (0..2 * MAX_UNREAPED_CHILDREN)
                .map(|_| scope.spawn(|| reader.read(&root)))
                .collect();
            for reading in readings {
                assert!(reading.join().unwrap().unwrap().blocks > 0);
            }
        });
    }

    #[test]
    fn capacity_is_counted_in_fragments_not_in_the_preferred_block_size() {
        assert_eq!(block_unit(4096, 1_048_576), 4096);
        assert_eq!(block_unit(0, 512), 512);
    }

    #[test]
    fn a_reading_that_never_answers_is_left_behind_and_not_piled_up() {
        let reader = StatfsReader::new();
        let mount = RawPath::from_utf8("/mnt/gone");
        let started = Instant::now();
        let hang = || -> Reply {
            loop {
                // SAFETY: pause is async-signal-safe.
                unsafe { libc::pause() };
            }
        };
        let answer = reader.isolated(&mount, Duration::from_millis(50), hang);
        assert_eq!(answer, Err("ETIMEDOUT".into()));
        assert!(started.elapsed() < Duration::from_secs(5));

        // SAFETY: the child belongs to this test and is killed below.
        let stuck = unsafe { libc::fork() };
        if stuck == 0 {
            hang();
        }
        reader.unreaped.lock().unwrap().push((mount.clone(), stuck));
        assert_eq!(
            reader.isolated(&mount, Duration::from_secs(5), || [0; 7]),
            Err("ETIMEDOUT".into())
        );
        let other = RawPath::from_utf8("/mnt/other");
        assert!(
            reader
                .isolated(&other, Duration::from_secs(5), || [0; 7])
                .is_ok()
        );
        // SAFETY: stuck is this test's own child.
        unsafe { libc::kill(stuck, libc::SIGKILL) };
        while reader
            .isolated(&mount, Duration::from_secs(5), || [0; 7])
            .is_err()
        {
            assert!(started.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(reader.unreaped.lock().unwrap().is_empty());
    }
}
