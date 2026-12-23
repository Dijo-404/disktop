use std::fs::{self, FileType, OpenOptions};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::sync::Arc;

use disktop_core::domain::models::{Capability, CapabilityStatus, EntryKind};
use disktop_core::domain::paths::{RawPath, sanitize_text};
use disktop_core::domain::sizes::allocated_bytes_from_blocks;
use disktop_core::ports::providers::{PathFacts, PathProbe};
use disktop_core::{Error, Result};

const MAX_ENTRIES: usize = 4096;

struct FilesystemProbe;

pub fn create_path_probe() -> Arc<dyn PathProbe> {
    Arc::new(FilesystemProbe)
}

impl PathProbe for FilesystemProbe {
    fn facts(&self, path: &RawPath) -> Result<Option<PathFacts>> {
        let reading = present(fs::symlink_metadata(path.as_path()), path)?;
        Ok(reading.map(|reading| PathFacts {
            kind: kind_of(reading.file_type()),
            apparent_bytes: reading.size(),
            allocated_bytes: allocated_bytes_from_blocks(reading.blocks()),
            owner_id: reading.uid().into(),
            modified_nanoseconds: i128::from(reading.mtime()) * 1_000_000_000
                + i128::from(reading.mtime_nsec()),
            device: reading.dev(),
            inode: reading.ino(),
            mount_id: reading.dev().to_string(),
        }))
    }

    fn list(&self, path: &RawPath) -> Result<Vec<RawPath>> {
        let Some(entries) = present(fs::read_dir(path.as_path()), path)? else {
            return Ok(Vec::new());
        };
        let mut prefix = path.bytes().to_vec();
        if prefix.last() != Some(&b'/') {
            prefix.push(b'/');
        }
        let mut listed = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| unreadable(path, &error))?;
            if listed.len() == MAX_ENTRIES {
                return Err(Error::Internal(format!(
                    "Directory {} contains more than {MAX_ENTRIES} entries; discovery cannot report a complete listing within its bound. Use 'disktop scan' and 'disktop explore' for larger directories.",
                    path.display()
                )));
            }
            let name = entry.file_name();
            listed.push(RawPath::from_bytes([&prefix, name.as_bytes()].concat()));
        }
        listed.sort_unstable();
        Ok(listed)
    }

    fn read_text(&self, path: &RawPath, max_bytes: usize) -> Result<Option<String>> {
        let opened = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path.as_path());
        let Some(file) = present(opened, path)? else {
            return Ok(None);
        };
        let facts = file.metadata().map_err(|error| unreadable(path, &error))?;
        if !facts.is_file() {
            return Ok(None);
        }
        let mut text = Vec::new();
        let read = file.take(max_bytes as u64).read_to_end(&mut text);
        Ok(present(read, path)?.map(|_| String::from_utf8_lossy(&text).into_owned()))
    }
}

fn present<T>(reading: io::Result<T>, path: &RawPath) -> Result<Option<T>> {
    match reading {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(unreadable(path, &error)),
    }
}

fn unreadable(path: &RawPath, error: &io::Error) -> Error {
    let explanation = format!(
        "Cannot read {}: {}",
        path.display(),
        sanitize_text(&error.to_string())
    );
    if error.kind() == io::ErrorKind::PermissionDenied {
        return Error::CapabilityUnavailable(Capability {
            status: CapabilityStatus::PermissionDenied,
            explanation,
        });
    }
    Error::Internal(explanation)
}

fn kind_of(kind: FileType) -> EntryKind {
    if kind.is_dir() {
        EntryKind::Directory
    } else if kind.is_symlink() {
        EntryKind::Symlink
    } else if kind.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;
    use std::time::{Duration, Instant};
    use tempfile::tempdir;

    fn raw(path: &Path) -> RawPath {
        RawPath::from_bytes(path.as_os_str().as_bytes())
    }

    #[test]
    fn a_file_reports_both_sizes_and_a_link_reports_itself() {
        let root = tempdir().unwrap();
        let file = root.path().join("report.txt");
        fs::write(&file, "x".repeat(5000)).unwrap();
        symlink(&file, root.path().join("link")).unwrap();
        let facts = FilesystemProbe.facts(&raw(&file)).unwrap().unwrap();
        assert_eq!((facts.kind, facts.apparent_bytes), (EntryKind::File, 5000));
        assert!(facts.allocated_bytes >= 5000 && facts.allocated_bytes.is_multiple_of(512));
        assert!(facts.modified_nanoseconds > 0);
        assert_eq!(facts.mount_id, facts.device.to_string());
        let link = FilesystemProbe
            .facts(&raw(&root.path().join("link")))
            .unwrap()
            .unwrap();
        assert_eq!(link.kind, EntryKind::Symlink);
        assert!(link.apparent_bytes < 5000);
        for absent in [root.path().join("absent"), file.join("below")] {
            assert_eq!(FilesystemProbe.facts(&raw(&absent)).unwrap(), None);
            assert_eq!(FilesystemProbe.read_text(&raw(&absent), 64).unwrap(), None);
        }
        assert_eq!(FilesystemProbe.list(&raw(&file)).unwrap(), []);
    }

    #[test]
    fn a_listing_is_one_sorted_level_with_its_bytes_intact() {
        let root = tempdir().unwrap();
        let odd = root.path().join(OsStr::from_bytes(b"zz\xff\xfe"));
        fs::create_dir(root.path().join("beta")).unwrap();
        fs::write(root.path().join("beta/deep.txt"), "deep").unwrap();
        fs::write(root.path().join("alpha.txt"), "a").unwrap();
        fs::write(&odd, "odd").unwrap();
        let listed = FilesystemProbe.list(&raw(root.path())).unwrap();
        let expected = [root.path().join("alpha.txt"), root.path().join("beta"), odd];
        assert_eq!(listed, expected.map(|path| raw(&path)));
        assert_eq!(listed[2].utf8(), None);
        assert_eq!(
            FilesystemProbe
                .facts(&listed[2])
                .unwrap()
                .unwrap()
                .apparent_bytes,
            3
        );
    }

    #[test]
    fn a_denied_read_is_an_error_rather_than_an_empty_answer() {
        // SAFETY: geteuid takes nothing and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let root = tempdir().unwrap();
        let closed = root.path().join("closed");
        fs::create_dir(&closed).unwrap();
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
        let hidden = raw(&closed.join("hidden"));
        let failures = [
            FilesystemProbe.list(&raw(&closed)).unwrap_err(),
            FilesystemProbe.facts(&hidden).unwrap_err(),
            FilesystemProbe.read_text(&hidden, 64).unwrap_err(),
        ];
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
        for failure in failures {
            let Error::CapabilityUnavailable(denied) = failure else {
                panic!("{failure:?}");
            };
            assert_eq!(denied.status, CapabilityStatus::PermissionDenied);
            let message = denied.explanation;
            assert!(message.contains("Permission denied") && message.contains("closed"));
        }
    }

    #[test]
    fn text_stops_at_its_limit_and_only_regular_files_are_text() {
        let root = tempdir().unwrap();
        let file = root.path().join("settings.toml");
        fs::write(&file, "default_toolchain = 1\n").unwrap();
        let pipe = root.path().join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        let endless = root.path().join("endless");
        symlink("/dev/zero", &endless).unwrap();
        let begun = Instant::now();
        for (path, limit, text) in [
            (file.as_path(), 7, Some("default")),
            (root.path(), 64, None),
            (&pipe, 4096, None),
            (&endless, 4096, None),
            (Path::new("/proc/version"), 8, Some("Linux ve")),
        ] {
            let read = FilesystemProbe.read_text(&raw(path), limit).unwrap();
            assert_eq!(read.as_deref(), text, "{path:?}");
        }
        assert!(begun.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_listing_at_the_bound_is_complete_and_one_past_it_is_an_error() {
        let root = tempdir().unwrap();
        for index in (0..MAX_ENTRIES).rev() {
            fs::write(root.path().join(format!("{index:05}")), "").unwrap();
        }
        let listed = FilesystemProbe.list(&raw(root.path())).unwrap();
        let expected: Vec<_> = (0..MAX_ENTRIES)
            .map(|index| raw(&root.path().join(format!("{index:05}"))))
            .collect();
        assert_eq!(listed, expected);
        fs::write(root.path().join("overflow"), "").unwrap();
        let message = FilesystemProbe
            .list(&raw(root.path()))
            .unwrap_err()
            .to_string();
        assert!(message.contains(root.path().to_str().unwrap()));
        assert!(message.contains("4096") && message.contains("disktop scan"));
    }
}
