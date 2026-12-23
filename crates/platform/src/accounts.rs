use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Arc;

use disktop_core::domain::paths::sanitize_text;
use disktop_core::ports::accounts::AccountNamesPort;

const PASSWD_BYTES: u64 = 1024 * 1024;

struct PasswdNames(PathBuf);

pub fn create_account_names() -> Arc<dyn AccountNamesPort> {
    Arc::new(PasswdNames("/etc/passwd".into()))
}

impl PasswdNames {
    fn read(&self) -> io::Result<Vec<u8>> {
        let file: File = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&self.0)?;
        let facts = file.metadata()?;
        let mut text = Vec::new();
        if facts.is_file() {
            file.take(PASSWD_BYTES).read_to_end(&mut text)?;
            if facts.len() > text.len() as u64 {
                let whole = text.iter().rposition(|byte| *byte == b'\n');
                text.truncate(whole.map_or(0, |last| last + 1));
            }
        }
        Ok(text)
    }
}

impl AccountNamesPort for PasswdNames {
    fn names(&self) -> BTreeMap<u64, String> {
        let text = self.read().unwrap_or_default();
        String::from_utf8_lossy(&text)
            .lines()
            .filter_map(|line| {
                let mut fields = line.split(':');
                let name = fields.next().filter(|name| !name.is_empty())?;
                let id = fields.nth(1)?;
                let digits =
                    (1..=10).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_digit());
                let id = digits.then(|| id.parse().ok())??;
                Some((id, sanitize_text(name).chars().take(64).collect()))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn names_come_from_passwd_and_cannot_command_a_terminal() {
        let root = tempdir().unwrap();
        let file = root.path().join("passwd");
        fs::write(
            &file,
            "root:x:0:0::/root:/bin/sh\nalice:x:1000:1000::/:/bin/sh\nevil\u{1b}[2J:x:1002:1002::/:/bin/sh\nbroken line\n:x:5:5::/:\nplus:x:+6:6::/:\n",
        )
        .unwrap();
        let names = PasswdNames(file).names();
        assert_eq!(names.keys().copied().collect::<Vec<_>>(), [0, 1000, 1002]);
        assert_eq!(names[&1000], "alice");
        assert!(!names[&1002].contains('\u{1b}'));
        assert!(PasswdNames(root.path().join("absent")).names().is_empty());
        assert!(PasswdNames(root.path().into()).names().is_empty());
    }

    #[test]
    fn an_oversized_database_is_read_only_through_its_whole_first_lines() {
        let root = tempdir().unwrap();
        let file = root.path().join("passwd");
        fs::write(
            &file,
            "root:x:0:0::/root:/bin/sh\nalice:x:1000:1000::/:/bin/sh\n",
        )
        .unwrap();
        OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(1 << 40)
            .unwrap();
        let names = PasswdNames(file).names();
        assert_eq!(
            names,
            BTreeMap::from([(0, "root".into()), (1000, "alice".into())])
        );
    }
}
