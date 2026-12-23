use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use disktop_core::domain::paths::sanitize_text;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ownership {
    pub uid: u32,
    pub mode: u32,
}

pub trait OwnershipReader {
    fn lstat(&self, path: &Path) -> io::Result<Ownership>;
}

struct SystemReader;

impl OwnershipReader for SystemReader {
    fn lstat(&self, path: &Path) -> io::Result<Ownership> {
        let facts = fs::symlink_metadata(path)?;
        Ok(Ownership {
            uid: facts.uid(),
            mode: facts.mode(),
        })
    }
}

pub fn verify_root_owned_executable(executable: &Path) -> Result<(), String> {
    verify_executable(executable, &SystemReader)
}

fn verify_executable(executable: &Path, reader: &dyn OwnershipReader) -> Result<(), String> {
    verify_ancestors(executable, reader)?;
    let facts = inspect(executable, reader)?;
    if facts.uid != 0 || writable_by_others(facts.mode) {
        return refuse(
            executable,
            "is not owned by root and closed to other accounts, so whoever can write it can run code as root.",
        );
    }
    Ok(())
}

fn verify_ancestors(path: &Path, reader: &dyn OwnershipReader) -> Result<(), String> {
    for ancestor in path.ancestors().skip(1) {
        let facts = inspect(ancestor, reader)?;
        let sticky = facts.mode & libc::S_ISVTX != 0;
        if facts.uid != 0 || (writable_by_others(facts.mode) && !sticky) {
            return refuse(
                ancestor,
                "is not owned by root and closed to other accounts, so whoever can write it can replace Disktop.",
            );
        }
    }
    Ok(())
}

fn inspect(path: &Path, reader: &dyn OwnershipReader) -> Result<Ownership, String> {
    reader.lstat(path).map_err(|error| failed(path, &error))
}

fn failed(path: &Path, error: &io::Error) -> String {
    format!("{} could not be checked: {error}", shown(path))
}

fn refuse(path: &Path, why: &str) -> Result<(), String> {
    Err(format!("{} {why}", shown(path)))
}

fn shown(path: &Path) -> String {
    sanitize_text(&path.to_string_lossy())
}

fn writable_by_others(mode: u32) -> bool {
    mode & 0o022 != 0
}

pub fn in_initial_user_namespace() -> bool {
    is_initial_map(fs::read_to_string("/proc/self/uid_map").ok().as_deref())
}

fn is_initial_map(uid_map: Option<&str>) -> bool {
    uid_map.is_none_or(|map| {
        map.lines()
            .any(|line| line.split_whitespace().eq(["0", "0", "4294967295"]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use tempfile::tempdir;

    const BINARY: &str = "/usr/lib/disktop/bin/disktop";

    struct Tree(BTreeMap<PathBuf, Ownership>);

    impl OwnershipReader for Tree {
        fn lstat(&self, path: &Path) -> io::Result<Ownership> {
            self.0
                .get(path)
                .copied()
                .ok_or_else(|| io::ErrorKind::NotFound.into())
        }
    }

    impl Tree {
        fn with(mut self, path: &str, uid: u32, mode: u32) -> Self {
            self.0.insert(path.into(), Ownership { uid, mode });
            self
        }
    }

    const DIRECTORY: u32 = libc::S_IFDIR | 0o755;
    const FILE: u32 = libc::S_IFREG | 0o755;

    fn installed() -> Tree {
        [
            "/",
            "/usr",
            "/usr/lib",
            "/usr/lib/disktop",
            "/usr/lib/disktop/bin",
        ]
        .into_iter()
        .fold(Tree(BTreeMap::new()), |tree, path| {
            tree.with(path, 0, DIRECTORY)
        })
        .with(BINARY, 0, FILE)
    }

    #[test]
    fn root_runs_only_a_binary_nobody_else_can_change() {
        for (tree, refusal) in [
            (installed(), None),
            (installed().with("/usr/lib", 0, DIRECTORY | 0o1022), None),
            (
                installed().with(BINARY, 1000, FILE),
                Some("bin/disktop is not owned"),
            ),
            (
                installed().with(BINARY, 0, FILE | 0o002),
                Some("run code as root"),
            ),
            (
                installed().with("/usr/lib/disktop/bin", 0, DIRECTORY | 0o020),
                Some("/usr/lib/disktop/bin is not owned"),
            ),
            (
                installed().with("/usr/lib", 1000, DIRECTORY),
                Some("/usr/lib is not owned"),
            ),
            (
                installed().with("/usr/lib", 0, DIRECTORY | 0o022),
                Some("/usr/lib is not owned"),
            ),
            (Tree(BTreeMap::new()), Some("could not be checked")),
        ] {
            let outcome = verify_executable(Path::new(BINARY), &tree);
            match refusal {
                None => assert_eq!(outcome, Ok(())),
                Some(text) => assert!(outcome.unwrap_err().contains(text), "{text}"),
            }
        }
    }

    #[test]
    fn a_temporary_directory_of_this_user_is_not_a_root_owned_install() {
        // SAFETY: geteuid takes nothing and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let root = tempdir().unwrap();
        fs::write(root.path().join("disktop"), "").unwrap();
        assert!(verify_root_owned_executable(&root.path().join("disktop")).is_err());
    }

    #[test]
    fn only_the_identity_map_is_the_initial_user_namespace() {
        for (map, initial) in [
            (Some("         0          0 4294967295\n"), true),
            (Some("         0       1000          1\n"), false),
            (None, true),
        ] {
            assert_eq!(is_initial_map(map), initial);
        }
    }
}
