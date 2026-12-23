use crate::content::pread;
use crate::directory_names::{Names, Store};
use crate::sys::{self, EntryKind};
use crate::transfer::{self, Losses, check};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd};
use std::os::unix::io::{FromRawFd, RawFd};
use std::sync::atomic::AtomicBool;

const COMPRESSION_LEVEL: i32 = 3;

const READ_BYTES: usize = 256 * 1024;

pub fn suffix(kind: EntryKind) -> &'static [u8] {
    if kind == EntryKind::Directory {
        b".tar.zst"
    } else {
        b".zst"
    }
}

pub fn compress_file(
    source: RawFd,
    destination_parent: RawFd,
    name: &[u8],
    on_created: &mut dyn FnMut(RawFd) -> io::Result<()>,
    losses: &mut Losses,
    cancelled: &AtomicBool,
) -> io::Result<[u8; 32]> {
    let staged =
        sys::openat_create_exclusive(destination_parent, name, transfer::WORKING_FILE_MODE)?;
    if let Err(error) = on_created(staged) {
        sys::close(staged);
        return Err(error);
    }
    let outcome = (|| -> io::Result<[u8; 32]> {
        let mut writer = zstd::stream::write::Encoder::new(Sink(staged), COMPRESSION_LEVEL)?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; READ_BYTES];
        let mut offset = 0u64;
        loop {
            check(cancelled)?;
            let read = pread(source, &mut buffer, offset)?;
            if read == 0 {
                break;
            }
            writer.write_all(&buffer[..read])?;
            hasher.update(&buffer[..read]);
            offset += read as u64;
        }
        writer.finish()?.flush()?;
        transfer::carry_metadata(source, staged, &sys::metadata_of(source)?, losses)?;
        sys::fsync(staged)?;
        Ok(hasher.finalize().into())
    })();
    sys::close(staged);
    outcome
}

pub fn verify_file(
    destination_parent: RawFd,
    name: &[u8],
    cancelled: &AtomicBool,
) -> io::Result<[u8; 32]> {
    let mut decoder = zstd::stream::read::Decoder::new(Source::open(destination_parent, name)?)?;
    digest_stream(&mut decoder, cancelled)
}

fn digest_stream(reader: &mut dyn Read, cancelled: &AtomicBool) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; READ_BYTES];
    loop {
        check(cancelled)?;
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().into())
}

pub fn compress_tree(
    source: RawFd,
    root: &[u8],
    destination_parent: RawFd,
    name: &[u8],
    on_created: &mut dyn FnMut(RawFd) -> io::Result<()>,
    losses: &mut Losses,
    cancelled: &AtomicBool,
) -> io::Result<[u8; 32]> {
    let staged =
        sys::openat_create_exclusive(destination_parent, name, transfer::WORKING_FILE_MODE)?;
    if let Err(error) = on_created(staged) {
        sys::close(staged);
        return Err(error);
    }
    let outcome = (|| -> io::Result<[u8; 32]> {
        sys::fchmod(staged, transfer::WORKING_FILE_MODE)?;
        let encoder = zstd::stream::write::Encoder::new(Sink(staged), COMPRESSION_LEVEL)?;
        let mut builder = tar::Builder::new(Digesting {
            inner: encoder,
            hasher: Sha256::new(),
        });
        builder.follow_symlinks(false);
        append_children(&mut builder, source, root, losses, cancelled)?;

        let digesting = builder.into_inner()?;
        let digest: [u8; 32] = digesting.hasher.finalize().into();
        digesting.inner.finish()?.flush()?;
        sys::fsync(staged)?;
        Ok(digest)
    })();
    sys::close(staged);
    outcome
}

struct Digesting<W: Write> {
    inner: W,
    hasher: Sha256,
}

impl<W: Write> Write for Digesting<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buffer)?;
        self.hasher.update(&buffer[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub fn verify_tree(
    destination_parent: RawFd,
    name: &[u8],
    cancelled: &AtomicBool,
) -> io::Result<[u8; 32]> {
    let mut decoder = zstd::stream::read::Decoder::new(Source::open(destination_parent, name)?)?;
    digest_stream(&mut decoder, cancelled)
}

pub fn readable_as_tar(
    destination_parent: RawFd,
    name: &[u8],
    cancelled: &AtomicBool,
) -> io::Result<u64> {
    let decoder = zstd::stream::read::Decoder::new(Source::open(destination_parent, name)?)?;
    let mut reader = tar::Archive::new(decoder);
    let mut entries = 0u64;
    let mut buffer = vec![0u8; READ_BYTES];
    for entry in reader.entries()? {
        let mut entry = entry?;
        loop {
            check(cancelled)?;
            if entry.read(&mut buffer)? == 0 {
                break;
            }
        }
        entries += 1;
    }
    Ok(entries)
}

struct Frame {
    source: OwnedFd,
    prefix: Vec<u8>,
    names: Names,
}

impl Frame {
    fn enter(
        source: OwnedFd,
        prefix: Vec<u8>,
        store: &Store,
        cancelled: &AtomicBool,
    ) -> io::Result<Frame> {
        let mut stream =
            sys::Directory::from_descriptor(sys::duplicate(source.as_raw_fd())?.into_raw_fd())?;
        let names = Names::read(&mut stream, store, cancelled)?;
        Ok(Frame {
            source,
            prefix,
            names,
        })
    }
}

fn append_children<W: Write>(
    builder: &mut tar::Builder<W>,
    source: RawFd,
    root: &[u8],
    losses: &mut Losses,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let mut archived = crate::inode_map::Map::<Vec<u8>>::new();
    let store = Store::default();
    append_directory(builder, &sys::metadata_of(source)?, root)?;
    losses.lose_attributes_of(source)?;
    let mut stack = vec![Frame::enter(
        sys::duplicate(source)?,
        root.to_vec(),
        &store,
        cancelled,
    )?];
    while let Some(frame) = stack.last_mut() {
        let Some(name) = frame.names.pop()? else {
            stack.pop();
            continue;
        };
        check(cancelled)?;
        let source = frame.source.as_raw_fd();
        let metadata = sys::metadata_at(source, &name)?;
        let mut path = frame.prefix.clone();
        path.push(b'/');
        path.extend_from_slice(&name);

        match metadata.kind {
            EntryKind::Directory => {
                if stack.len() > crate::subtree::MAX_DEPTH {
                    return Err(crate::subtree::too_deep());
                }
                append_directory(builder, &metadata, &path)?;
                let child = owned(sys::open_child_directory(source, &name, false)?);
                losses.lose_attributes_of(child.as_raw_fd())?;
                stack.push(Frame::enter(child, path, &store, cancelled)?);
            }
            EntryKind::File => {
                let key = (metadata.device, metadata.inode);
                if metadata.link_count > 1
                    && let Some(first) = archived.get(&key)?
                {
                    let mut header = header_for(tar::EntryType::Link, &metadata, 0);
                    builder.append_link(&mut header, osstr(&path), osstr(&first))?;
                    continue;
                }
                if metadata.link_count > 1 {
                    archived.insert(key, path.clone())?;
                }
                let file = Source::open(source, &name)?;
                losses.lose_attributes_of(file.0.as_raw_fd())?;
                let mut reader = Member::new(file, metadata.apparent_bytes, cancelled);
                let mut header =
                    header_for(tar::EntryType::Regular, &metadata, metadata.apparent_bytes);
                append(builder, &mut header, &path, &mut reader)?;
                reader.finish()?;
            }
            EntryKind::Symlink => {
                let target = sys::readlinkat(source, &name)?;
                let mut header = header_for(tar::EntryType::Symlink, &metadata, 0);
                let fits = target.len().min(header.as_old().linkname.len());
                if fits < target.len() {
                    append_long_link(builder, &target)?;
                }
                header.set_link_name_literal(&target[..fits])?;
                append(builder, &mut header, &path, &mut io::empty())?;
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

fn append_long_link<W: Write>(builder: &mut tar::Builder<W>, target: &[u8]) -> io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_path("@LongLink")?;
    header.set_entry_type(tar::EntryType::GNULongLink);
    header.set_mode(0o644);
    header.set_size(target.len() as u64 + 1);
    header.set_cksum();
    builder.append(&header, target.chain(&b"\0"[..]))
}

fn append_directory<W: Write>(
    builder: &mut tar::Builder<W>,
    metadata: &sys::Metadata,
    path: &[u8],
) -> io::Result<()> {
    let mut header = header_for(tar::EntryType::Directory, metadata, 0);
    append(builder, &mut header, path, &mut io::empty())
}

fn header_for(kind: tar::EntryType, metadata: &sys::Metadata, size: u64) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_size(size);
    header.set_mode(metadata.permissions);
    header.set_uid(u64::from(metadata.owner_id));
    header.set_gid(u64::from(metadata.group_id));
    header.set_mtime(metadata.modified_nanoseconds / 1_000_000_000);
    header
}

struct Member<'a> {
    source: Source,
    remaining: u64,
    cancelled: &'a AtomicBool,
}

impl<'a> Member<'a> {
    fn new(source: Source, length: u64, cancelled: &'a AtomicBool) -> Member<'a> {
        Member {
            source,
            remaining: length,
            cancelled,
        }
    }

    fn finish(mut self) -> io::Result<()> {
        let mut probe = [0u8; 1];
        if self.source.read(&mut probe)? != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a file grew while it was being archived",
            ));
        }
        Ok(())
    }
}

impl Read for Member<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 || buffer.is_empty() {
            return Ok(0);
        }
        check(self.cancelled)?;
        let wanted = buffer
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        let read = self.source.read(&mut buffer[..wanted])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a file shrank while it was being archived",
            ));
        }
        self.remaining -= read as u64;
        Ok(read)
    }
}

fn owned(descriptor: RawFd) -> OwnedFd {
    unsafe { OwnedFd::from_raw_fd(descriptor) }
}

fn append<W: Write, R: Read>(
    builder: &mut tar::Builder<W>,
    header: &mut tar::Header,
    path: &[u8],
    data: &mut R,
) -> io::Result<()> {
    let name = std::path::PathBuf::from(osstr(path));
    builder.append_data(header, name, data)
}

fn osstr(bytes: &[u8]) -> &std::ffi::OsStr {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(bytes)
}

struct Sink(RawFd);

impl Write for Sink {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let result =
            unsafe { libc::write(self.0, buffer.as_ptr() as *const libc::c_void, buffer.len()) };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(result as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Source(std::fs::File);

impl Source {
    fn new(descriptor: RawFd) -> Source {
        Source(unsafe { std::fs::File::from_raw_fd(descriptor) })
    }

    fn open(parent: RawFd, name: &[u8]) -> io::Result<Source> {
        sys::openat_read_no_symlinks(parent, name).map(Source::new)
    }
}

impl Read for Source {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Sandbox;
    use std::os::unix::io::AsRawFd;

    static NOT_CANCELLED: AtomicBool = AtomicBool::new(false);

    #[test]
    fn an_archive_whose_content_changed_does_not_verify_against_what_went_in() {
        let sandbox = Sandbox::new("archive-torn");
        sandbox.directory(b"work");
        sandbox.directory(b"out");
        std::fs::write(sandbox.path().join("work/a.bin"), vec![1u8; 40_000]).unwrap();

        let source = std::fs::File::open(sandbox.path().join("work")).unwrap();
        let destination = std::fs::File::open(sandbox.path().join("out")).unwrap();

        let written = compress_tree(
            source.as_raw_fd(),
            b"work",
            destination.as_raw_fd(),
            b"first.tar.zst",
            &mut |_| Ok(()),
            &mut Losses::default(),
            &NOT_CANCELLED,
        )
        .expect("the archive is written");

        std::fs::write(sandbox.path().join("work/a.bin"), vec![2u8; 40_000]).unwrap();
        let source = std::fs::File::open(sandbox.path().join("work")).unwrap();
        let second = compress_tree(
            source.as_raw_fd(),
            b"work",
            destination.as_raw_fd(),
            b"second.tar.zst",
            &mut |_| Ok(()),
            &mut Losses::default(),
            &NOT_CANCELLED,
        )
        .expect("the second archive is written");

        assert_ne!(
            written, second,
            "two archives of different content must not share a digest",
        );
        assert_eq!(
            verify_tree(destination.as_raw_fd(), b"first.tar.zst", &NOT_CANCELLED).unwrap(),
            written,
            "an archive reads back as what went into it",
        );
        assert_ne!(
            verify_tree(destination.as_raw_fd(), b"second.tar.zst", &NOT_CANCELLED).unwrap(),
            written,
            "an archive of other bytes does not pass the first one's check",
        );
    }

    fn member_over(sandbox: &Sandbox, bytes: usize, length: u64) -> Member<'static> {
        sandbox.file(b"member.bin", bytes);
        let parent = sys::open_root(&sandbox.bytes()).unwrap();
        let source = Source::open(parent, b"member.bin").unwrap();
        sys::close(parent);
        Member::new(source, length, &NOT_CANCELLED)
    }

    #[test]
    fn a_member_holds_exactly_the_bytes_its_header_promised() {
        let sandbox = Sandbox::new("archive-member-exact");
        let mut member = member_over(&sandbox, 300_000, 300_000);
        let mut read = Vec::new();
        member.read_to_end(&mut read).unwrap();
        assert_eq!(read.len(), 300_000);
        member.finish().expect("nothing beyond the header's length");
    }

    #[test]
    fn a_file_that_grew_past_its_header_is_not_archived() {
        let sandbox = Sandbox::new("archive-member-grew");
        let mut member = member_over(&sandbox, 300_000, 200_000);
        let mut read = Vec::new();
        member.read_to_end(&mut read).unwrap();
        assert_eq!(read.len(), 200_000, "never more than the header says");
        let error = member.finish().expect_err("the rest is noticed");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_file_that_shrank_under_its_header_is_not_archived() {
        let sandbox = Sandbox::new("archive-member-shrank");
        let mut member = member_over(&sandbox, 100_000, 200_000);
        let error = member
            .read_to_end(&mut Vec::new())
            .expect_err("the missing bytes are noticed");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn names_for_one_file_inside_a_tree_are_archived_once() {
        use std::os::unix::fs::MetadataExt;
        let sandbox = Sandbox::new("archive-hardlinks");
        sandbox.directory(b"work/inner");
        sandbox.directory(b"out");
        sandbox.directory(b"unpacked");
        std::fs::write(sandbox.path().join("work/first"), vec![5u8; 50_000]).unwrap();
        sandbox.hardlink(b"work/first", b"work/inner/second");
        sandbox.file(b"work/alone", 1000);

        let source = std::fs::File::open(sandbox.path().join("work")).unwrap();
        let destination = std::fs::File::open(sandbox.path().join("out")).unwrap();
        let written = compress_tree(
            source.as_raw_fd(),
            b"work",
            destination.as_raw_fd(),
            b"work.tar.zst",
            &mut |_| Ok(()),
            &mut Losses::default(),
            &NOT_CANCELLED,
        )
        .expect("the archive is written");
        assert_eq!(
            verify_tree(destination.as_raw_fd(), b"work.tar.zst", &NOT_CANCELLED).unwrap(),
            written,
        );
        assert_eq!(
            readable_as_tar(destination.as_raw_fd(), b"work.tar.zst", &NOT_CANCELLED).unwrap(),
            5,
            "work, work/first, work/inner, work/inner/second, and work/alone",
        );

        let archive = || {
            let file = std::fs::File::open(sandbox.path().join("out/work.tar.zst")).unwrap();
            tar::Archive::new(zstd::stream::read::Decoder::new(file).unwrap())
        };
        let mut regular = 0;
        let mut links = Vec::new();
        for entry in archive().entries().unwrap() {
            let entry = entry.unwrap();
            match entry.header().entry_type() {
                tar::EntryType::Regular => regular += 1,
                tar::EntryType::Link => links.push((
                    entry.path().unwrap().into_owned(),
                    entry.link_name().unwrap().unwrap().into_owned(),
                )),
                _ => {}
            }
        }
        assert_eq!(regular, 2, "the shared file's bytes are stored once");
        assert_eq!(links.len(), 1);
        let names = [links[0].0.clone(), links[0].1.clone()];
        assert!(
            names.contains(&"work/first".into()) && names.contains(&"work/inner/second".into()),
            "{links:?}"
        );

        archive()
            .unpack(sandbox.path().join("unpacked"))
            .expect("the archive unpacks");
        let unpacked = sandbox.path().join("unpacked/work");
        let first = std::fs::metadata(unpacked.join("first")).unwrap();
        assert_eq!(
            first.ino(),
            std::fs::metadata(unpacked.join("inner/second"))
                .unwrap()
                .ino()
        );
        assert_eq!(
            std::fs::read(unpacked.join("inner/second")).unwrap(),
            vec![5u8; 50_000]
        );
    }

    #[test]
    fn a_truncated_archive_is_not_readable_as_a_tar() {
        let sandbox = Sandbox::new("archive-truncated");
        sandbox.directory(b"work");
        sandbox.directory(b"out");
        std::fs::write(sandbox.path().join("work/a.bin"), vec![3u8; 80_000]).unwrap();

        let source = std::fs::File::open(sandbox.path().join("work")).unwrap();
        let destination = std::fs::File::open(sandbox.path().join("out")).unwrap();
        compress_tree(
            source.as_raw_fd(),
            b"work",
            destination.as_raw_fd(),
            b"a.tar.zst",
            &mut |_| Ok(()),
            &mut Losses::default(),
            &NOT_CANCELLED,
        )
        .unwrap();

        let path = sandbox.path().join("out/a.tar.zst");
        let length = std::fs::metadata(&path).unwrap().len();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(length / 2)
            .unwrap();

        assert!(
            readable_as_tar(destination.as_raw_fd(), b"a.tar.zst", &NOT_CANCELLED).is_err()
                || verify_tree(destination.as_raw_fd(), b"a.tar.zst", &NOT_CANCELLED).is_err(),
            "half an archive is not an archive",
        );
    }

    fn packed(sandbox: &Sandbox) -> tar::Archive<impl Read> {
        let source = std::fs::File::open(sandbox.path().join("work")).unwrap();
        let destination = std::fs::File::open(sandbox.path()).unwrap();
        compress_tree(
            source.as_raw_fd(),
            b"work",
            destination.as_raw_fd(),
            b"work.tar.zst",
            &mut |_| Ok(()),
            &mut Losses::default(),
            &NOT_CANCELLED,
        )
        .expect("the archive is written");
        let file = std::fs::File::open(sandbox.path().join("work.tar.zst")).unwrap();
        tar::Archive::new(zstd::stream::read::Decoder::new(file).unwrap())
    }

    #[test]
    fn symlink_targets_of_any_length_are_archived_byte_for_byte() {
        let sandbox = Sandbox::new("archive-long-links");
        sandbox.directory(b"work");
        let targets = [100, 101, 3000].map(|length| {
            let mut target = b".././/".to_vec();
            target.extend(b"x/".iter().cycle().take(length - 7));
            target.push(b'y');
            target
        });
        for (index, target) in targets.iter().enumerate() {
            sandbox.symlink(target, format!("work/link-{index}").as_bytes());
        }
        let mut found = 0;
        for entry in packed(&sandbox).entries().unwrap() {
            let entry = entry.unwrap();
            if entry.header().entry_type() == tar::EntryType::Symlink {
                assert!(targets.contains(&entry.link_name_bytes().unwrap().into_owned()));
                found += 1;
            }
        }
        assert_eq!(found, targets.len());
    }

    #[test]
    fn the_compressed_directory_itself_is_archived_with_its_mode_and_time() {
        let sandbox = Sandbox::new("archive-root");
        sandbox.directory(b"work");
        sandbox.chmod(b"work", 0o700);
        let directory = std::fs::File::open(sandbox.path().join("work")).unwrap();
        sys::set_modified(directory.as_raw_fd(), 1_000_000_000_000_000_000).unwrap();
        let mut archive = packed(&sandbox);
        let entry = archive.entries().unwrap().next().unwrap().unwrap();
        assert_eq!(entry.path().unwrap().as_ref(), std::path::Path::new("work"));
        assert_eq!(entry.header().entry_type(), tar::EntryType::Directory);
        assert_eq!(entry.header().mode().unwrap(), 0o700);
        let made = sys::metadata_of(directory.as_raw_fd()).unwrap();
        assert_eq!(entry.header().uid().unwrap(), u64::from(made.owner_id));
        assert_eq!(entry.header().gid().unwrap(), u64::from(made.group_id));
        assert_eq!(entry.header().mtime().unwrap(), 1_000_000_000);
    }
}
