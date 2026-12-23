use super::errors::{Error, Result};
use super::models::{Bytes, RawPath};
use super::paths::is_within;

crate::string_enum!(KeepRule {
    Oldest => "oldest",
    Newest => "newest",
    InPath => "in-path",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateFile {
    pub path: RawPath,
    pub device: u64,
    pub inode: u64,
    pub apparent_bytes: Bytes,
    pub modified_nanoseconds: i128,
    pub owner_id: u64,
    pub group_id: u64,
    pub permissions: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub apparent_bytes: Bytes,
    pub digest: String,
    pub files: Vec<DuplicateFile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeepDecision {
    Decided {
        kept: DuplicateFile,
        others: Vec<DuplicateFile>,
        basis: String,
        arbitrary: bool,
    },
    Undecidable {
        reason: String,
    },
}

pub fn apply_keep_rule(
    group: &DuplicateGroup,
    rule: KeepRule,
    keep_under: Option<&RawPath>,
) -> Result<KeepDecision> {
    if group.files.len() < 2 {
        return Err(Error::Invalid(
            "A keep rule needs a group of at least two files".into(),
        ));
    }
    if rule == KeepRule::InPath {
        let under = keep_under
            .ok_or_else(|| Error::Invalid("'in-path' needs the directory to keep under".into()))?;
        return Ok(keep_only_copy_under(group, under));
    }

    let mut files = group.files.clone();
    files.sort_by(|left, right| {
        let by_time = left.modified_nanoseconds.cmp(&right.modified_nanoseconds);
        let by_time = if rule == KeepRule::Oldest {
            by_time
        } else {
            by_time.reverse()
        };
        by_time.then_with(|| left.path.cmp(&right.path))
    });
    let kept = files.remove(0);
    let tied = 1 + files
        .iter()
        .filter(|file| file.modified_nanoseconds == kept.modified_nanoseconds)
        .count();
    let arbitrary = tied > 1;
    let basis = if arbitrary {
        format!(
            "{tied} copies share the same modification time, so the first path in order was kept; the choice between them was arbitrary"
        )
    } else {
        format!(
            "{} modification time, which is when the file's contents last changed",
            if rule == KeepRule::Oldest {
                "the earliest"
            } else {
                "the latest"
            }
        )
    };
    Ok(KeepDecision::Decided {
        kept,
        others: files,
        basis,
        arbitrary,
    })
}

fn keep_only_copy_under(group: &DuplicateGroup, under: &RawPath) -> KeepDecision {
    let (mut inside, others): (Vec<_>, Vec<_>) = group
        .files
        .iter()
        .cloned()
        .partition(|file| is_within(under.bytes(), file.path.bytes()));
    match inside.len() {
        0 => KeepDecision::Undecidable {
            reason: format!(
                "No copy of this file is under {}, so there is nothing there to keep.",
                under.display()
            ),
        },
        1 => KeepDecision::Decided {
            kept: inside.remove(0),
            others,
            basis: format!("the only copy under {}", under.display()),
            arbitrary: false,
        },
        count => KeepDecision::Undecidable {
            reason: format!(
                "{count} copies are under {}, so the rule does not say which one to keep.",
                under.display()
            ),
        },
    }
}

pub fn reclaimable_bytes(group: &DuplicateGroup) -> Bytes {
    group
        .apparent_bytes
        .saturating_mul(group.files.len().saturating_sub(1) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, modified: i128) -> DuplicateFile {
        DuplicateFile {
            path: RawPath::from_utf8(path),
            device: 66306,
            inode: 1,
            apparent_bytes: 1 << 20,
            modified_nanoseconds: modified,
            owner_id: 1000,
            group_id: 1000,
            permissions: 0o644,
        }
    }

    fn group(files: &[(&str, i128)]) -> DuplicateGroup {
        DuplicateGroup {
            apparent_bytes: 1 << 20,
            digest: "a".repeat(64),
            files: files.iter().map(|(path, time)| file(path, *time)).collect(),
        }
    }

    fn decided(
        files: &[(&str, i128)],
        rule: KeepRule,
        under: Option<&str>,
    ) -> (String, Vec<String>, String, bool) {
        let under = under.map(RawPath::from_utf8);
        match apply_keep_rule(&group(files), rule, under.as_ref()).unwrap() {
            KeepDecision::Decided {
                kept,
                others,
                basis,
                arbitrary,
            } => (
                kept.path.display(),
                others.iter().map(|other| other.path.display()).collect(),
                basis,
                arbitrary,
            ),
            KeepDecision::Undecidable { reason } => panic!("undecidable: {reason}"),
        }
    }

    #[test]
    fn oldest_and_newest_read_the_modification_time_and_say_so() {
        let files = [("/h/second.jpg", 20), ("/h/first.jpg", 10)];
        for (rule, kept, other) in [
            (KeepRule::Oldest, "/h/first.jpg", "/h/second.jpg"),
            (KeepRule::Newest, "/h/second.jpg", "/h/first.jpg"),
        ] {
            let (actual, others, basis, arbitrary) = decided(&files, rule, None);
            assert_eq!((actual.as_str(), others), (kept, vec![other.to_string()]));
            assert!(basis.contains("modification time"));
            assert!(!basis.contains("access"));
            assert!(!arbitrary);
        }
    }

    #[test]
    fn a_tie_is_decided_by_path_order_and_admits_it() {
        for rule in [KeepRule::Oldest, KeepRule::Newest] {
            let (kept, _, basis, arbitrary) = decided(&[("/h/b", 7), ("/h/a", 7)], rule, None);
            assert_eq!(kept, "/h/a");
            assert!(arbitrary && basis.contains("same"));
        }
    }

    #[test]
    fn in_path_keeps_the_only_copy_there_or_refuses_to_choose() {
        let (kept, others, basis, _) = decided(
            &[("/h/Downloads/a", 20), ("/h/Pictures/a", 10)],
            KeepRule::InPath,
            Some("/h/Pictures"),
        );
        assert_eq!(kept, "/h/Pictures/a");
        assert_eq!(others, ["/h/Downloads/a"]);
        assert!(basis.contains("/h/Pictures"));

        let under = RawPath::from_utf8("/h/Pictures");
        for files in [
            [("/h/Downloads/a", 1), ("/h/Desktop/a", 2)],
            [("/h/Pictures/a", 1), ("/h/Pictures/copy/a", 2)],
        ] {
            let decision = apply_keep_rule(&group(&files), KeepRule::InPath, Some(&under)).unwrap();
            assert!(
                matches!(decision, KeepDecision::Undecidable { reason } if reason.contains("/h/Pictures"))
            );
        }
    }

    #[test]
    fn a_missing_directory_or_a_lone_file_is_an_error() {
        let pair = group(&[("/h/a", 1), ("/h/b", 2)]);
        assert!(apply_keep_rule(&pair, KeepRule::InPath, None).is_err());
        assert!(apply_keep_rule(&group(&[("/h/a", 1)]), KeepRule::Oldest, None).is_err());
    }

    #[test]
    fn reclaimable_bytes_leave_out_the_kept_copy() {
        for (files, copies) in [
            (&[][..], 0),
            (&[("/a", 1)][..], 0),
            (&[("/a", 1), ("/b", 2)][..], 1),
            (&[("/a", 1), ("/b", 2), ("/c", 3)][..], 2),
        ] {
            assert_eq!(reclaimable_bytes(&group(files)), copies << 20);
        }
    }
}
