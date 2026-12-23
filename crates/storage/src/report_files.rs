use disktop_core::domain::errors::{OperationFailure, OperationFailureCode as Code};
use disktop_core::domain::models::Warning;
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::reports::{ReportFilePort, ReportTargetCheck, ReportWriteOutcome};
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use crate::files::{random_hex, sync_directory};

pub const REPORT_FILE_MODE: u32 = 0o600;

type Link = fn(&Path, &Path) -> io::Result<()>;

pub struct ReportFiles {
    link: Link,
}

impl ReportFiles {
    pub fn new() -> Self {
        Self {
            link: |staging, target| fs::hard_link(staging, target),
        }
    }

    fn publish(
        &self,
        target: &RawPath,
        content: &[u8],
    ) -> Result<ReportWriteOutcome, OperationFailure> {
        let directory = parent_of(target);
        let explain = |error| failure_for(error, target, &directory);
        let name = format!("/.disktop-report-{}.partial", random_hex());
        let staging = RawPath::from_bytes([directory.bytes(), name.as_bytes()].concat());

        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(REPORT_FILE_MODE)
            .open(staging.as_path())
            .map_err(explain)?;
        let published = file
            .write_all(content)
            .and_then(|()| file.sync_all())
            .map_err(explain)
            .and_then(|()| {
                (self.link)(staging.as_path(), target.as_path()).map_err(|error| {
                    match error.raw_os_error() {
                        Some(libc::EPERM | libc::EOPNOTSUPP | libc::ENOSYS) => {
                            without_hard_links(&error, &directory)
                        }
                        Some(libc::EEXIST) => exists_failure(target),
                        _ => explain(error),
                    }
                })
            });
        let unstaged = fs::remove_file(staging.as_path());
        published?;

        let mut warnings = Vec::new();
        if let Err(error) = unstaged {
            warnings.push(Warning {
                code: "report-staging-left".into(),
                message: format!(
                    "The report was written, but its staging file {} could not be removed: {}.",
                    staging.display(),
                    code_of(&error)
                ),
                path: Some(staging),
            });
        }
        if let Err(error) = sync_directory(directory.as_path())
            && !matches!(
                error.raw_os_error(),
                Some(libc::EINVAL | libc::EOPNOTSUPP | libc::EBADF)
            )
        {
            warnings.push(Warning::new(
                "report-not-durable",
                format!(
                    "The report was written, but {} could not be flushed to disk ({}); a power cut could still lose it.",
                    directory.display(),
                    code_of(&error)
                ),
            ));
        }
        Ok(ReportWriteOutcome::Written {
            bytes_written: content.len() as u64,
            warnings,
        })
    }
}

impl Default for ReportFiles {
    fn default() -> Self {
        Self::new()
    }
}

impl ReportFilePort for ReportFiles {
    fn check(&self, target: &RawPath) -> ReportTargetCheck {
        let directory = parent_of(target);
        let refused = |error| ReportTargetCheck::Refused(failure_for(error, target, &directory));
        match fs::symlink_metadata(target.as_path()) {
            Ok(_) => return ReportTargetCheck::Refused(exists_failure(target)),
            Err(error) if error.kind() != io::ErrorKind::NotFound => return refused(error),
            Err(_) => {}
        }
        match fs::metadata(directory.as_path()) {
            Ok(found) if !found.is_dir() => ReportTargetCheck::Refused(OperationFailure::new(
                Code::InvalidInput,
                format!(
                    "{} is not a directory, so {} cannot be created in it.",
                    directory.display(),
                    target.display()
                ),
            )),
            found => match found.and_then(|_| may_create_in(&directory)) {
                Ok(()) => ReportTargetCheck::Clear,
                Err(error) => refused(error),
            },
        }
    }

    fn create_exclusive(&self, target: &RawPath, content: &[u8]) -> ReportWriteOutcome {
        self.publish(target, content)
            .unwrap_or_else(ReportWriteOutcome::Refused)
    }
}

fn may_create_in(directory: &RawPath) -> io::Result<()> {
    let name = CString::new(directory.bytes())?;
    // SAFETY: name is a NUL-terminated string that outlives the call.
    match unsafe { libc::access(name.as_ptr(), libc::W_OK | libc::X_OK) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn without_hard_links(error: &io::Error, directory: &RawPath) -> OperationFailure {
    OperationFailure::new(
        Code::Unsupported,
        format!(
            "{} cannot publish a report without overwriting a concurrent file because this filesystem does not support hard links ({}). Choose an output directory on a filesystem with hard-link support, such as ext4 or Btrfs. Nothing was published.",
            directory.display(),
            code_of(error)
        ),
    )
}

fn exists_failure(target: &RawPath) -> OperationFailure {
    let what = match fs::symlink_metadata(target.as_path()) {
        Ok(found) if found.is_dir() => "is a directory",
        Ok(found) if found.is_symlink() => "is a symlink",
        _ => "already exists",
    };
    OperationFailure::new(
        Code::InvalidInput,
        format!(
            "{} {what}. Disktop never replaces a file with a report: name a new file, or move the old one away first.",
            target.display()
        ),
    )
}

fn failure_for(error: io::Error, target: &RawPath, directory: &RawPath) -> OperationFailure {
    let (target, directory, code) = (target.display(), directory.display(), code_of(&error));
    let (failure, message) = match error.raw_os_error() {
        Some(libc::ENOENT | libc::ENOTDIR) => (
            Code::InvalidInput,
            format!("{directory} is not an existing directory, so {target} cannot be created."),
        ),
        Some(libc::ENAMETOOLONG) => (
            Code::InvalidInput,
            format!("{target} is longer than this filesystem allows for a name."),
        ),
        Some(libc::ELOOP) => (
            Code::InvalidInput,
            format!("{target} cannot be reached without following too many symlinks."),
        ),
        Some(libc::EISDIR) => (
            Code::InvalidInput,
            format!("{target} is a directory. Name a file inside it instead."),
        ),
        Some(libc::EACCES | libc::EPERM | libc::EROFS) => (
            Code::PermissionDenied,
            format!("Disktop may not create {target} in {directory} ({code})."),
        ),
        Some(libc::ENOSPC | libc::EDQUOT) => (
            Code::InternalError,
            format!("There is no room left for {target} ({code}). Nothing was published."),
        ),
        _ => (
            Code::InternalError,
            format!("Writing {target} failed ({code}). Nothing was published."),
        ),
    };
    OperationFailure::new(failure, message)
}

fn parent_of(target: &RawPath) -> RawPath {
    let bytes = target.bytes();
    match bytes.iter().rposition(|byte| *byte == b'/') {
        None | Some(0) => RawPath::from_utf8("/"),
        Some(slash) => RawPath::from_bytes(&bytes[..slash]),
    }
}

fn code_of(error: &io::Error) -> String {
    let name = match error.raw_os_error() {
        Some(libc::EACCES) => "EACCES",
        Some(libc::EPERM) => "EPERM",
        Some(libc::EROFS) => "EROFS",
        Some(libc::ENOSPC) => "ENOSPC",
        Some(libc::EDQUOT) => "EDQUOT",
        Some(libc::EOPNOTSUPP) => "EOPNOTSUPP",
        Some(libc::ENOSYS) => "ENOSYS",
        Some(libc::ENOENT) => "ENOENT",
        Some(libc::EIO) => "EIO",
        _ => return error.to_string(),
    };
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::testing::names;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use tempfile::tempdir;

    const CONTENT: &[u8] = b"<!DOCTYPE html>\n<p>report</p>\n";

    fn below(directory: &Path, name: &str) -> RawPath {
        RawPath::from_bytes(directory.join(name).as_os_str().as_bytes())
    }

    fn checked(target: &RawPath) -> OperationFailure {
        match ReportFiles::new().check(target) {
            ReportTargetCheck::Refused(failure) => failure,
            ReportTargetCheck::Clear => panic!("{target:?} was clear"),
        }
    }

    fn refused(files: &ReportFiles, target: &RawPath) -> OperationFailure {
        match files.create_exclusive(target, CONTENT) {
            ReportWriteOutcome::Refused(failure) => failure,
            written => panic!("{target:?}: {written:?}"),
        }
    }

    #[test]
    fn a_report_is_published_whole_under_its_exact_name_and_privately() {
        let root = tempdir().unwrap();
        let mut name = root.path().as_os_str().as_bytes().to_vec();
        name.extend_from_slice(b"/rep\xff\xfe.csv");
        let target = RawPath::from_bytes(name);
        let files = ReportFiles::new();
        assert_eq!(files.check(&target), ReportTargetCheck::Clear);
        assert_eq!(
            files.create_exclusive(&target, CONTENT),
            ReportWriteOutcome::Written {
                bytes_written: CONTENT.len() as u64,
                warnings: vec![],
            }
        );
        assert_eq!(fs::read(target.as_path()).unwrap(), CONTENT);
        let facts = fs::metadata(target.as_path()).unwrap();
        assert_eq!(facts.mode() & 0o777 & !REPORT_FILE_MODE, 0);
        assert_eq!(facts.nlink(), 1);
        assert_eq!(names(root.path()).len(), 1);
    }

    #[test]
    fn nothing_that_exists_is_ever_replaced_or_written_through() {
        let root = tempdir().unwrap();
        let victim = root.path().join("victim.txt");
        fs::write(&victim, "keep me").unwrap();
        symlink(&victim, root.path().join("to-victim.html")).unwrap();
        symlink(root.path().join("nowhere"), root.path().join("dangling")).unwrap();
        fs::create_dir(root.path().join("directory")).unwrap();
        let before = names(root.path());
        for (name, reason) in [
            (
                "victim.txt",
                "victim.txt already exists. Disktop never replaces a file with a report",
            ),
            ("to-victim.html", "is a symlink"),
            ("dangling", "is a symlink"),
            ("directory", "is a directory"),
        ] {
            let target = below(root.path(), name);
            for failure in [checked(&target), refused(&ReportFiles::new(), &target)] {
                assert_eq!(failure.code, Code::InvalidInput);
                assert!(failure.message.contains(reason), "{}", failure.message);
            }
        }
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me");
        assert_eq!(names(root.path()), before);
    }

    #[test]
    fn a_directory_that_cannot_hold_the_report_is_refused_with_the_reason() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("file"), "").unwrap();
        for (name, reason) in [
            (
                "no-such/report.html",
                "no-such is not an existing directory",
            ),
            ("file/report.html", "file is not an existing directory"),
        ] {
            let target = below(root.path(), name);
            for failure in [checked(&target), refused(&ReportFiles::new(), &target)] {
                assert_eq!(failure.code, Code::InvalidInput);
                assert!(failure.message.contains(reason), "{}", failure.message);
            }
        }

        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let read_only = root.path().join("read-only");
        fs::create_dir(&read_only).unwrap();
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o500)).unwrap();
        let target = below(&read_only, "report.html");
        for failure in [checked(&target), refused(&ReportFiles::new(), &target)] {
            assert_eq!(failure.code, Code::PermissionDenied);
            assert!(failure.message.ends_with("(EACCES)."));
        }
    }

    #[test]
    fn a_filesystem_without_hard_links_refuses_instead_of_risking_an_overwrite() {
        let root = tempdir().unwrap();
        let target = below(root.path(), "report.csv");
        let files = ReportFiles {
            link: |_, target| {
                fs::write(target, "concurrent notes")?;
                Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP))
            },
        };
        let failure = refused(&files, &target);
        assert_eq!(failure.code, Code::Unsupported);
        assert!(failure.message.contains("hard links (EOPNOTSUPP)"));
        assert_eq!(names(root.path()), ["report.csv"]);
        assert_eq!(fs::read(target.as_path()).unwrap(), b"concurrent notes");
    }

    #[test]
    fn a_link_that_fails_leaves_nothing_behind() {
        let root = tempdir().unwrap();
        let target = below(root.path(), "report.json");
        let cases: [(Link, Code, &str); 2] = [
            (
                |_, _| Err(io::Error::from_raw_os_error(libc::EPERM)),
                Code::Unsupported,
                "hard-link support",
            ),
            (
                |_, _| Err(io::Error::from_raw_os_error(libc::ENOSPC)),
                Code::InternalError,
                "no room left",
            ),
        ];
        for (link, code, reason) in cases {
            let failure = refused(&ReportFiles { link }, &target);
            assert_eq!(failure.code, code);
            assert!(failure.message.contains(reason));
            assert!(names(root.path()).is_empty());
        }
    }
}
