use std::collections::hash_map::RandomState;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::xdg::PRIVATE_DIRECTORY_MODE;

pub fn read_own_file(path: &Path, max_bytes: u64, follow_symlinks: bool) -> io::Result<String> {
    let refuse = |reason: String| io::Error::other(format!("{} {reason}", path.display()));
    let no_follow = if follow_symlinks { 0 } else { libc::O_NOFOLLOW };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | no_follow)
        .open(path)?;
    let facts = file.metadata()?;
    if !facts.is_file() {
        return Err(refuse("is not a regular file".into()));
    }
    if facts.len() > max_bytes {
        return Err(refuse(format!(
            "holds {} bytes, more than the {max_bytes} it may",
            facts.len()
        )));
    }
    let mut contents = Vec::with_capacity(facts.len() as usize);
    file.take(max_bytes + 1).read_to_end(&mut contents)?;
    if contents.len() as u64 > max_bytes {
        return Err(refuse(format!(
            "grew past the {max_bytes} bytes it may hold while it was read"
        )));
    }
    Ok(String::from_utf8_lossy(&contents).into_owned())
}

pub fn write_file_atomically(
    path: &Path,
    contents: &str,
    mode: u32,
    replace_existing: bool,
) -> io::Result<()> {
    let mut staging = path.as_os_str().to_owned();
    staging.push(format!(".{}.partial", random_hex()));
    let staging = PathBuf::from(staging);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&staging)?;
    let published = publish(file, &staging, path, contents, mode, replace_existing);
    if published.is_err() {
        let _ = fs::remove_file(&staging);
    }
    published?;
    sync_directory(path.parent().unwrap_or(Path::new("/")))
}

fn publish(
    mut file: File,
    staging: &Path,
    path: &Path,
    contents: &str,
    mode: u32,
    replace_existing: bool,
) -> io::Result<()> {
    file.write_all(contents.as_bytes())?;
    file.set_permissions(Permissions::from_mode(mode))?;
    file.sync_all()?;
    if replace_existing {
        fs::rename(staging, path)
    } else {
        fs::hard_link(staging, path)?;
        fs::remove_file(staging)
    }
}

pub(crate) fn sync_directory(directory: &Path) -> io::Result<()> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(directory)?
        .sync_all()
}

pub fn create_private_directory(directory: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_DIRECTORY_MODE)
        .create(directory)
}

pub(crate) fn random_hex() -> String {
    format!("{:016x}", RandomState::new().build_hasher().finish())
}

#[cfg(test)]
pub(crate) mod testing {
    use std::ffi::CString;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    pub fn names(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    pub fn make_pipe(path: &Path) {
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: name is a NUL-terminated string that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{make_pipe, names};
    use super::*;
    use std::os::unix::fs::{MetadataExt, symlink};
    use tempfile::tempdir;

    #[test]
    fn an_atomic_write_publishes_the_whole_file_with_its_mode_alone() {
        let root = tempdir().unwrap();
        let target = root.path().join("config.json");
        fs::write(&target, "old").unwrap();
        write_file_atomically(&target, "new contents", 0o600, true).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "new contents");
        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o600);
        assert_eq!(names(root.path()), ["config.json"]);

        let refused = write_file_atomically(&target, "never", 0o600, false).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&target).unwrap(), "new contents");
        assert_eq!(names(root.path()), ["config.json"]);
    }

    #[test]
    fn a_write_that_cannot_publish_removes_its_staging_file() {
        let root = tempdir().unwrap();
        let target = root.path().join("occupied");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("inside"), "kept").unwrap();
        assert!(write_file_atomically(&target, "never published", 0o600, true).is_err());
        assert_eq!(names(root.path()), ["occupied"]);
        assert_eq!(fs::read_to_string(target.join("inside")).unwrap(), "kept");
    }

    #[test]
    fn a_pipe_a_device_or_an_oversized_file_is_refused_before_it_is_read() {
        let root = tempdir().unwrap();
        let at = |name: &str| root.path().join(name);
        make_pipe(&at("pipe"));
        symlink("/dev/zero", at("zero")).unwrap();
        fs::write(at("large"), "x".repeat(1025)).unwrap();
        fs::write(at("full"), "x".repeat(1024)).unwrap();
        for (name, reason) in [
            ("pipe", "not a regular file"),
            ("zero", "not a regular file"),
            ("large", "more than the 1024"),
        ] {
            let error = read_own_file(&at(name), 1024, true).unwrap_err();
            assert!(error.to_string().contains(reason), "{name}: {error}");
        }
        assert_eq!(read_own_file(&at("full"), 1024, true).unwrap().len(), 1024);
    }

    #[test]
    fn a_link_is_refused_where_links_are_not_expected() {
        let root = tempdir().unwrap();
        let (real, link) = (root.path().join("real"), root.path().join("link"));
        fs::write(&real, "{}").unwrap();
        symlink(&real, &link).unwrap();
        assert_eq!(read_own_file(&link, 1024, true).unwrap(), "{}");
        assert!(read_own_file(&link, 1024, false).is_err());
    }
}
