use std::io;

const CAP_DAC_READ_SEARCH: u32 = 2;
const LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;
const UNCHANGED_ID: u32 = u32::MAX;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reader {
    pub user: u32,
    pub group: u32,
    pub groups: Vec<u32>,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CapabilitySets {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

#[repr(C)]
struct CapabilityHeader {
    version: u32,
    process: libc::c_int,
}

impl Reader {
    pub fn parse(text: &str) -> Option<Reader> {
        let mut fields = text.split(':');
        let user = identifier(fields.next()?)?;
        let group = identifier(fields.next()?)?;
        let groups = match fields.next()? {
            "" => Vec::new(),
            listed => listed.split(',').map(identifier).collect::<Option<_>>()?,
        };
        (fields.next().is_none() && user != 0).then_some(Reader {
            user,
            group,
            groups,
        })
    }

    pub fn become_reader(&self) -> io::Result<()> {
        if unsafe { libc::geteuid() } != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "reader mode has to be started by root",
            ));
        }
        // SAFETY: each call takes plain integers or a buffer that outlives it.
        unsafe {
            succeeded(libc::setgroups(self.groups.len(), self.groups.as_ptr()))?;
            succeeded(libc::setresgid(self.group, self.group, self.group))?;
            succeeded(libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0))?;
            succeeded(libc::setresuid(self.user, self.user, self.user))?;
        }
        set_capabilities(&only(CAP_DAC_READ_SEARCH))?;
        // SAFETY: prctl with these options takes plain integers only.
        unsafe {
            succeeded(libc::prctl(
                libc::PR_CAP_AMBIENT,
                libc::PR_CAP_AMBIENT_CLEAR_ALL,
                0,
                0,
                0,
            ))?;
            succeeded(libc::prctl(libc::PR_SET_KEEPCAPS, 0, 0, 0, 0))?;
            succeeded(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0))?;
            succeeded(libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0))?;
        }
        self.verify()
    }

    fn verify(&self) -> io::Result<()> {
        let (mut users, mut groups) = ([UNCHANGED_ID; 3], [UNCHANGED_ID; 3]);
        // SAFETY: every pointer is to a live integer in the arrays above.
        unsafe {
            succeeded(libc::getresuid(&mut users[0], &mut users[1], &mut users[2]))?;
            succeeded(libc::getresgid(
                &mut groups[0],
                &mut groups[1],
                &mut groups[2],
            ))?;
        }
        let mut wanted = self.groups.clone();
        let mut held = supplementary_groups()?;
        for list in [&mut wanted, &mut held] {
            list.sort_unstable();
            list.dedup();
        }
        let ambient = unsafe {
            libc::prctl(
                libc::PR_CAP_AMBIENT,
                libc::PR_CAP_AMBIENT_IS_SET,
                CAP_DAC_READ_SEARCH,
                0,
                0,
            )
        };
        let settled = users == [self.user; 3]
            && groups == [self.group; 3]
            && held == wanted
            && capabilities()? == only(CAP_DAC_READ_SEARCH)
            && ambient == 0
            && unsafe { libc::prctl(libc::PR_GET_KEEPCAPS, 0, 0, 0, 0) } == 0
            && unsafe { libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) } == 1
            && unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) } == 0;
        if settled {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "administrator rights were not reduced as far as reader mode needs",
            ))
        }
    }
}

fn identifier(text: &str) -> Option<u32> {
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|id| *id != UNCHANGED_ID)
}

fn only(capability: u32) -> [CapabilitySets; 2] {
    let mut sets = [CapabilitySets::default(); 2];
    let word = &mut sets[(capability / 32) as usize];
    word.effective = 1 << (capability % 32);
    word.permitted = word.effective;
    sets
}

fn header() -> CapabilityHeader {
    CapabilityHeader {
        version: LINUX_CAPABILITY_VERSION_3,
        process: 0,
    }
}

fn set_capabilities(sets: &[CapabilitySets; 2]) -> io::Result<()> {
    // SAFETY: version 3 of the call reads one header and two data words.
    let result = unsafe { libc::syscall(libc::SYS_capset, &mut header(), sets.as_ptr()) };
    succeeded(result as libc::c_int)
}

fn capabilities() -> io::Result<[CapabilitySets; 2]> {
    let mut sets = [CapabilitySets::default(); 2];
    // SAFETY: version 3 of the call writes two data words, which is what `sets` holds.
    let result = unsafe { libc::syscall(libc::SYS_capget, &mut header(), sets.as_mut_ptr()) };
    succeeded(result as libc::c_int)?;
    Ok(sets)
}

fn supplementary_groups() -> io::Result<Vec<u32>> {
    let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    succeeded(count)?;
    let mut groups = vec![0; count as usize];
    // SAFETY: the buffer holds exactly the count passed with it.
    let count = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
    succeeded(count)?;
    groups.truncate(count as usize);
    Ok(groups)
}

fn succeeded(result: libc::c_int) -> io::Result<()> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_identity_is_parsed_strictly() {
        let reader = |user, group, groups: &[u32]| {
            Some(Reader {
                user,
                group,
                groups: groups.to_vec(),
            })
        };
        for (text, expected) in [
            ("1000:1000:1000,998", reader(1000, 1000, &[1000, 998])),
            ("1000:100:", reader(1000, 100, &[])),
            ("1000:0:0", reader(1000, 0, &[0])),
            ("0:0:0", None),
            ("1000:1000", None),
            ("1000:1000:1:2", None),
            ("1000:1000:1,", None),
            (":1000:", None),
            ("+1000:1000:", None),
            ("-1:1000:", None),
            ("4294967295:1000:", None),
            ("1000:4294967295:", None),
            ("1000:1000:4294967295", None),
            ("4294967296:1000:", None),
            ("me:users:", None),
            ("", None),
        ] {
            assert_eq!(Reader::parse(text), expected, "{text:?}");
        }
    }

    #[test]
    fn a_capability_lands_in_its_own_word_and_is_never_inheritable() {
        let set = |bits| CapabilitySets {
            effective: bits,
            permitted: bits,
            inheritable: 0,
        };
        assert_eq!(only(CAP_DAC_READ_SEARCH), [set(0b100), set(0)]);
        assert_eq!(only(39), [set(0), set(1 << 7)]);
    }

    #[test]
    fn reader_mode_refuses_to_start_without_root() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let error = Reader::parse("1000:1000:")
            .unwrap()
            .become_reader()
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            unsafe { libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) },
            0
        );
    }

    #[test]
    #[ignore = "needs unshare with subordinate ids"]
    fn a_reader_in_a_user_namespace_reads_everything_and_writes_nothing() {
        if unsafe { libc::geteuid() } != 0 {
            let status = std::process::Command::new("unshare")
                .args(["--user", "--map-root-user", "--map-auto"])
                .arg(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "--nocapture"])
                .arg("reader::tests::a_reader_in_a_user_namespace_reads_everything_and_writes_nothing")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }

        let sandbox = crate::testing::Sandbox::new("reader");
        sandbox.chmod(b"", 0o755);
        let private = sandbox.directory(b"private");
        sandbox.file(b"private/secret", 5000);
        sandbox.chmod(b"private/secret", 0o600);
        sandbox.chmod(b"private", 0o700);
        let index = sandbox.directory(b"index");
        std::os::unix::fs::chown(&index, Some(1000), Some(1000)).unwrap();

        Reader::parse("1000:1000:1000,998")
            .unwrap()
            .become_reader()
            .unwrap();

        let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
        for line in status.lines().filter(|line| {
            ["Cap", "Uid", "Gid", "Groups", "NoNewPrivs"]
                .iter()
                .any(|name| line.starts_with(name))
        }) {
            println!("{line}");
        }
        for (name, value) in [
            ("CapInh", "0000000000000000"),
            ("CapPrm", "0000000000000004"),
            ("CapEff", "0000000000000004"),
            ("CapAmb", "0000000000000000"),
            ("NoNewPrivs", "1"),
        ] {
            assert!(status.contains(&format!("{name}:\t{value}\n")), "{name}");
        }
        assert_eq!(std::fs::read(private.join("secret")).unwrap().len(), 5000);
        assert!(std::fs::write(private.join("secret"), b"").is_err());
        assert!(std::fs::remove_file(private.join("secret")).is_err());
        assert!(std::fs::write(private.join("new"), b"").is_err());

        use crate::protocol::tests::{scan_request, session, terminal};
        let index_path = std::os::unix::ffi::OsStrExt::as_bytes(index.as_os_str());
        let events = session(
            &[scan_request("scan-1", &sandbox.bytes(), index_path)],
            |events| terminal(events, "scan-1"),
        );
        let result = &events.last().unwrap()["result"];
        assert_eq!(result["complete"], true, "{events:?}");
        assert_eq!(result["inaccessibleDirectories"], "0");
        let written = std::fs::read_dir(&index).unwrap().next().unwrap().unwrap();
        assert_eq!(
            std::os::unix::fs::MetadataExt::uid(&written.metadata().unwrap()),
            1000
        );
    }
}
