use crate::mounts::{self, Decision, MountPlan, MountRow, View};
use crate::sys::{self, Directory, EntryKind, Metadata};
use disktop_core::domain::models::NotEntered;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::io::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const MAX_DEPTH: u32 = 512;

const PROGRESS_ENTRIES: u64 = 4096;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(100);

const MAX_WARNINGS: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Accounting {
    Allocated,
    Apparent,
}

impl Accounting {
    pub fn as_str(self) -> &'static str {
        match self {
            Accounting::Allocated => "allocated",
            Accounting::Apparent => "apparent",
        }
    }
}

pub struct ScanOptions {
    pub roots: Vec<Vec<u8>>,
    pub cross_filesystems: bool,
    pub excludes: Vec<Vec<u8>>,
    pub accounting: Accounting,
    pub throttle_bytes_per_second: Option<u64>,
    pub max_depth: Option<u32>,
    pub administrator: bool,
}

pub struct EntryRecord<'a> {
    pub parent: Option<i64>,
    pub name: &'a [u8],
    pub metadata: &'a Metadata,
    pub shared: bool,
    pub repeated: bool,
    pub broken: bool,
    pub not_entered: Option<NotEntered>,
}

pub struct DirectoryTotals {
    pub entries: u64,
    pub allocated_bytes: u64,
    pub apparent_bytes: u64,
    pub child_entries: Option<u64>,
    pub not_entered: Option<NotEntered>,
}

pub trait ScanSink {
    fn entry(&mut self, record: &EntryRecord<'_>) -> io::Result<i64>;
    fn finish_directory(&mut self, id: i64, totals: &DirectoryTotals) -> io::Result<()>;
    fn progress(&mut self, snapshot: &Progress);
}

pub struct Progress {
    pub scanned_entries: u64,
    pub processed_bytes: u64,
    pub inaccessible_directories: u64,
    pub current_path: Vec<u8>,
}

#[derive(Clone)]
pub struct ScanWarning {
    pub code: &'static str,
    pub message: String,
    pub path: Option<Vec<u8>>,
}

pub struct ScanTotals {
    pub complete: bool,
    pub scanned_entries: u64,
    pub inaccessible_directories: u64,
    pub allocated_bytes: u64,
    pub apparent_bytes: u64,
    pub shared_bytes: u64,
    pub excluded_mounts: Vec<Vec<u8>>,
    pub warnings: Vec<ScanWarning>,
    pub filesystems: Vec<u64>,
}

struct Frame {
    directory: Directory,
    path: Vec<u8>,
    id: i64,
    depth: u32,
    mount_id: u64,
    repeated: bool,
    totals: DirectoryTotals,
}

struct Walk<'a> {
    options: &'a ScanOptions,
    sink: &'a mut dyn ScanSink,
    cancelled: &'a AtomicBool,
    totals: ScanTotals,
    counted_inodes: crate::inode_map::Map<()>,
    repeated_inodes: crate::inode_map::Map<()>,
    root_trees: HashSet<(u64, u64)>,
    counted_trees: HashSet<(u64, u64)>,
    snapshots: u64,
    processed_bytes: u64,
    suppressed: BTreeMap<&'static str, u64>,
    filesystems: HashSet<u64>,
    last_progress: Instant,
    since_progress: u64,
    started: Instant,
    warned_depth: bool,
    mount_table: Vec<MountRow>,
    views: Vec<View>,
    unreached: BTreeMap<u64, Vec<u8>>,
    plan: MountPlan,
    excludes: Vec<Vec<u8>>,
}

pub fn walk(
    options: &ScanOptions,
    sink: &mut dyn ScanSink,
    cancelled: &AtomicBool,
) -> io::Result<ScanTotals> {
    sys::openat2_available().map_err(|error| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!("openat2 containment is unavailable: {error}"),
        )
    })?;

    let mut walk = Walk::new(options, sink, cancelled);
    let roots = nested_first(&options.roots);
    walk.survey(&roots);
    for root in roots {
        walk.root(&root)?;
        if walk.stopped() {
            break;
        }
    }
    walk.note_unreached();

    if walk.cancelled.load(Ordering::Relaxed) {
        walk.totals.complete = false;
        walk.totals.warnings.push(ScanWarning {
            code: "cancelled",
            message: "The scan stopped at a directory boundary when cancellation was requested."
                .to_owned(),
            path: None,
        });
    }

    if walk.snapshots > 0 {
        walk.totals.warnings.push(ScanWarning {
            code: "snapshot-not-counted",
            message: format!(
                "{} Btrfs snapshot{} listed but not counted, because the space snapshots share \
                 would be counted twice. Scan one on its own to see its size.",
                walk.snapshots,
                if walk.snapshots == 1 {
                    " was"
                } else {
                    "s were"
                }
            ),
            path: None,
        });
    }

    for (code, count) in std::mem::take(&mut walk.suppressed) {
        walk.totals.warnings.push(ScanWarning {
            code: "warnings-truncated",
            message: format!("{count} further '{code}' warnings were counted but not listed."),
            path: None,
        });
    }
    let mut filesystems: Vec<u64> = walk.filesystems.iter().copied().collect();
    filesystems.sort_unstable();
    walk.totals.filesystems = filesystems;

    Ok(walk.totals)
}

impl<'a> Walk<'a> {
    fn new(
        options: &'a ScanOptions,
        sink: &'a mut dyn ScanSink,
        cancelled: &'a AtomicBool,
    ) -> Walk<'a> {
        Walk {
            options,
            sink,
            cancelled,
            totals: ScanTotals {
                complete: true,
                scanned_entries: 0,
                inaccessible_directories: 0,
                allocated_bytes: 0,
                apparent_bytes: 0,
                shared_bytes: 0,
                excluded_mounts: Vec::new(),
                warnings: Vec::new(),
                filesystems: Vec::new(),
            },
            counted_inodes: crate::inode_map::Map::new(),
            repeated_inodes: crate::inode_map::Map::new(),
            root_trees: HashSet::new(),
            counted_trees: HashSet::new(),
            snapshots: 0,
            processed_bytes: 0,
            suppressed: BTreeMap::new(),
            filesystems: HashSet::new(),
            last_progress: Instant::now(),
            since_progress: 0,
            started: Instant::now(),
            warned_depth: false,
            mount_table: Vec::new(),
            views: Vec::new(),
            unreached: BTreeMap::new(),
            plan: MountPlan::default(),
            excludes: Vec::new(),
        }
    }

    fn warn(&mut self, code: &'static str, message: String, path: Option<Vec<u8>>) {
        if self.totals.warnings.len() >= MAX_WARNINGS {
            *self.suppressed.entry(code).or_insert(0) += 1;
            return;
        }
        self.totals.warnings.push(ScanWarning {
            code,
            message,
            path,
        });
    }

    fn stopped(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    fn survey(&mut self, roots: &[Vec<u8>]) {
        let mut opened = Vec::new();
        for path in roots {
            let Ok(descriptor) = sys::open_root(path) else {
                continue;
            };
            if let Ok(metadata) = sys::metadata_of(descriptor) {
                self.root_trees.insert((metadata.device, metadata.inode));
                opened.push((resolved(descriptor, path), metadata.mount_id));
            }
            sys::close(descriptor);
        }
        self.mount_table = mounts::read();
        self.views = opened
            .iter()
            .filter_map(|(path, mount)| View::of_root(&self.mount_table, path, *mount))
            .collect();
    }

    fn note_unreached(&mut self) {
        let mut unreached = std::mem::take(&mut self.unreached);
        for view in &self.views {
            unreached.remove(&view.mount.id);
        }
        for path in unreached.into_values() {
            self.totals.excluded_mounts.push(path.clone());
            self.warn(
                "crossed-filesystem-skipped",
                "This mount lies below one the scan stays out of, so it was not read. Scan it on \
                 its own to see it."
                    .to_owned(),
                Some(path),
            );
        }
    }

    fn root(&mut self, path: &[u8]) -> io::Result<()> {
        let descriptor = match sys::open_root(path) {
            Ok(descriptor) => descriptor,
            Err(error) => {
                self.totals.complete = false;
                self.totals.inaccessible_directories += 1;
                self.warn(
                    "inaccessible-directory",
                    format!("The scan root could not be opened: {error}"),
                    Some(path.to_vec()),
                );
                if let Ok(metadata) = sys::metadata_at(libc::AT_FDCWD, &located(path))
                    && metadata.kind == EntryKind::Directory
                {
                    self.sink.entry(&EntryRecord {
                        parent: None,
                        name: path,
                        metadata: &metadata,
                        shared: false,
                        repeated: false,
                        broken: false,
                        not_entered: Some(refusal_reason(&error)),
                    })?;
                    self.account(&metadata, false);
                }
                return Ok(());
            }
        };

        let metadata = match sys::metadata_of(descriptor) {
            Ok(metadata) => metadata,
            Err(error) => {
                sys::close(descriptor);
                self.totals.complete = false;
                self.totals.inaccessible_directories += 1;
                self.warn(
                    "inaccessible-directory",
                    format!("The scan root could not be read: {error}"),
                    Some(path.to_vec()),
                );
                return Ok(());
            }
        };

        let resolved = resolved(descriptor, path);
        self.plan = MountPlan::new(
            &self.mount_table,
            &mut self.views,
            &resolved,
            metadata.mount_id,
            self.options.cross_filesystems,
        );
        let excludes = self.options.excludes.iter();
        self.excludes = excludes
            .filter(|exclude| !is_within(exclude, path))
            .flat_map(|exclude| {
                let real = located_entry(exclude);
                let moved = (!is_within(&real, &resolved))
                    .then(|| mounts::rebase(&real, &resolved, path))
                    .flatten();
                std::iter::once(exclude.clone()).chain(moved)
            })
            .collect();
        let mut unreached = std::mem::take(&mut self.plan.unreached);
        unreached.retain(|(_, mount)| !self.excluded(mount));
        self.unreached.extend(unreached);

        let directory = match Directory::from_descriptor(descriptor) {
            Ok(directory) => directory,
            Err(error) => {
                self.note_error(path, "directory", &error);
                return Ok(());
            }
        };
        let repeated = !self.counted_trees.insert((metadata.device, metadata.inode));
        let id = self.sink.entry(&EntryRecord {
            parent: None,
            name: path,
            metadata: &metadata,
            shared: false,
            repeated,
            broken: false,
            not_entered: None,
        })?;
        self.repeated_inodes = crate::inode_map::Map::new();
        if !repeated {
            self.account(&metadata, false);
        }

        self.filesystems.insert(metadata.device);

        let mut stack = vec![Frame {
            directory,
            path: path.to_vec(),
            id,
            depth: 0,
            mount_id: metadata.mount_id,
            repeated,
            totals: DirectoryTotals {
                entries: 1,
                allocated_bytes: metadata.allocated_bytes,
                apparent_bytes: metadata.apparent_bytes,
                child_entries: Some(0),
                not_entered: None,
            },
        }];
        self.descend(&mut stack)
    }

    fn descend(&mut self, stack: &mut Vec<Frame>) -> io::Result<()> {
        while let Some(frame) = stack.last_mut() {
            if self.cancelled.load(Ordering::Relaxed) {
                self.unwind(stack)?;
                return Ok(());
            }

            let name = match frame.directory.next_name() {
                Ok(Some(name)) => name,
                Ok(None) => {
                    self.close_frame(stack)?;
                    continue;
                }
                Err(error) => {
                    frame.totals.child_entries = None;
                    frame.totals.not_entered = Some(refusal_reason(&error));
                    let path = frame.path.clone();
                    if moved(&error) {
                        self.note_churn(&path, &error);
                    } else {
                        self.note_error(&path, "directory", &error);
                    }
                    self.close_frame(stack)?;
                    continue;
                }
            };

            frame.totals.child_entries = frame.totals.child_entries.map(|children| children + 1);

            let path = join(&frame.path, &name);
            let descriptor = frame.directory.descriptor();
            let parent_id = frame.id;
            let parent_mount = frame.mount_id;
            let mut repeated = frame.repeated;
            if self.excluded(&path) {
                if let Ok(metadata) = sys::metadata_at(descriptor, &name)
                    && metadata.kind == EntryKind::Directory
                {
                    self.sink.entry(&EntryRecord {
                        parent: Some(parent_id),
                        name: &name,
                        metadata: &metadata,
                        shared: false,
                        repeated,
                        broken: false,
                        not_entered: Some(NotEntered::Excluded),
                    })?;
                }
                self.totals.excluded_mounts.push(path);
                continue;
            }

            let depth = frame.depth + 1;
            let mut metadata = match self.stat(descriptor, &name) {
                Ok(metadata) => metadata,
                Err(error) if moved(&error) => {
                    self.totals.complete = false;
                    self.warn(
                        "changed-during-scan",
                        format!("The entry could not be read: {error}"),
                        Some(path),
                    );
                    continue;
                }
                Err(error) => {
                    if denied(&error) && unsearchable(descriptor) {
                        frame.totals.child_entries = None;
                        frame.totals.not_entered = Some(NotEntered::Permission);
                        let path = frame.path.clone();
                        self.note_unread(
                            &path,
                            format!(
                                "The directory's names can be listed but nothing in it can be opened: {error}"
                            ),
                        );
                        self.close_frame(stack)?;
                    } else if denied(&error)
                        && let Ok(Some(mount)) = sys::mount_id_at(descriptor, &name)
                        && let Some(Decision::OtherFilesystem(_)) = self.plan.decision(mount)
                    {
                        let refusal = io::Error::from_raw_os_error(libc::EXDEV);
                        self.note_refusal(&path, mount, &refusal);
                    } else {
                        self.note_error(&path, "entry", &error);
                    }
                    continue;
                }
            };

            let (opened, not_entered) = if metadata.kind == EntryKind::Directory {
                self.open_child(descriptor, depth, &name, &path, &mut metadata)
            } else {
                (None, None)
            };
            let identity = (metadata.device, metadata.inode);
            let mounted = metadata.mount_id != parent_mount;
            if opened.is_some() {
                let counted = self.counted_trees.contains(&identity);
                repeated = counted || (repeated && !mounted);
                if mounted || self.root_trees.contains(&identity) {
                    self.counted_trees.insert(identity);
                }
            }

            let shared = metadata.kind != EntryKind::Directory
                && if mounted && self.decision(&metadata) == Some(&Decision::Repeats) {
                    true
                } else if metadata.link_count < 2 {
                    false
                } else if repeated {
                    !self.repeated_inodes.insert(identity, ())?
                } else {
                    !self.counted_inodes.insert(identity, ())?
                };
            let broken =
                metadata.kind == EntryKind::Symlink && !sys::target_exists(descriptor, &name);
            let id = self.sink.entry(&EntryRecord {
                parent: Some(parent_id),
                name: &name,
                metadata: &metadata,
                shared,
                repeated,
                broken,
                not_entered,
            })?;
            if !repeated {
                self.account(&metadata, shared);
            }
            self.report(&path);

            if let Some(directory) = opened {
                self.filesystems.insert(metadata.device);
                stack.push(Frame {
                    directory,
                    path,
                    id,
                    depth,
                    mount_id: metadata.mount_id,
                    repeated,
                    totals: DirectoryTotals {
                        entries: 1,
                        allocated_bytes: metadata.allocated_bytes,
                        apparent_bytes: metadata.apparent_bytes,
                        child_entries: Some(0),
                        not_entered: None,
                    },
                });
                continue;
            }

            let frame = stack.last_mut().expect("the frame is still on the stack");
            frame.totals.entries += 1;
            if !shared {
                frame.totals.allocated_bytes = frame
                    .totals
                    .allocated_bytes
                    .saturating_add(metadata.allocated_bytes);
                frame.totals.apparent_bytes = frame
                    .totals
                    .apparent_bytes
                    .saturating_add(metadata.apparent_bytes);
            }
        }
        Ok(())
    }

    fn stat(&self, parent: RawFd, name: &[u8]) -> io::Result<Metadata> {
        if self.options.cross_filesystems {
            sys::metadata_at_mounting(parent, name)
        } else {
            sys::metadata_at(parent, name)
        }
    }

    fn open_child(
        &mut self,
        parent: RawFd,
        depth: u32,
        name: &[u8],
        path: &[u8],
        metadata: &mut Metadata,
    ) -> (Option<Directory>, Option<NotEntered>) {
        let ceiling = self.options.max_depth.unwrap_or(MAX_DEPTH).min(MAX_DEPTH);
        if depth > ceiling {
            self.totals.complete = false;
            if !self.warned_depth {
                self.warned_depth = true;
                self.warn(
                    "depth-limit-reached",
                    format!("The walk stopped descending at depth {ceiling}."),
                    Some(path.to_vec()),
                );
            }
            return (None, Some(NotEntered::Depth));
        }

        let mut opened = self.open_indexed(parent, name, metadata);
        if opened
            .as_ref()
            .is_err_and(|error| moved(error) || error.kind() == io::ErrorKind::Interrupted)
            && let Ok(live) = self.stat(parent, name)
        {
            *metadata = live;
            if metadata.kind != EntryKind::Directory {
                return (None, None);
            }
            opened = self.open_indexed(parent, name, metadata);
        }
        match opened {
            Ok(directory) if self.is_uncounted_snapshot(parent, &directory, metadata) => {
                self.snapshots += 1;
                self.totals.excluded_mounts.push(path.to_vec());
                (None, Some(NotEntered::Snapshot))
            }
            Ok(directory) => (Some(directory), None),
            Err(error) => {
                self.note_refusal(path, metadata.mount_id, &error);
                (None, Some(refusal_reason(&error)))
            }
        }
    }

    fn is_uncounted_snapshot(
        &self,
        parent: RawFd,
        directory: &Directory,
        metadata: &Metadata,
    ) -> bool {
        self.options.administrator
            && metadata.inode == sys::BTRFS_SUBVOLUME_ROOT_INODE
            && !self.root_trees.contains(&(metadata.device, metadata.inode))
            && sys::metadata_of(parent).is_ok_and(|above| above.mount_id == metadata.mount_id)
            && sys::is_btrfs_snapshot(directory.descriptor())
    }

    fn decision(&self, metadata: &Metadata) -> Option<&Decision> {
        // A kernel without STATX_MNT_ID reports the device here, which can collide with a mount ID.
        (metadata.mount_id != metadata.device)
            .then(|| self.plan.decision(metadata.mount_id))
            .flatten()
    }

    fn open_indexed(
        &self,
        parent: RawFd,
        name: &[u8],
        metadata: &Metadata,
    ) -> io::Result<Directory> {
        if matches!(
            self.decision(metadata),
            Some(Decision::OtherFilesystem(_) | Decision::Repeats | Decision::Contains)
        ) {
            return Err(io::Error::from_raw_os_error(libc::EXDEV));
        }
        let descriptor =
            match sys::open_child_directory(parent, name, self.options.cross_filesystems) {
                Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {
                    self.enter_same_filesystem(parent, name, metadata, error)?
                }
                other => other?,
            };
        let directory = Directory::from_descriptor(descriptor)?;
        let live = sys::metadata_of(directory.descriptor())?;
        if live.device != metadata.device
            || live.inode != metadata.inode
            || live.kind != EntryKind::Directory
        {
            return Err(io::Error::other(
                "the directory was replaced before it could be opened",
            ));
        }
        Ok(directory)
    }

    fn enter_same_filesystem(
        &self,
        parent: RawFd,
        name: &[u8],
        metadata: &Metadata,
        refusal: io::Error,
    ) -> io::Result<RawFd> {
        if self.plan.decision(metadata.mount_id) != Some(&Decision::Enter) {
            return Err(refusal);
        }
        let descriptor = sys::open_child_directory(parent, name, true)?;
        match sys::metadata_of(descriptor) {
            Ok(live) if live.mount_id == metadata.mount_id && live.kind == EntryKind::Directory => {
                Ok(descriptor)
            }
            _ => {
                sys::close(descriptor);
                Err(refusal)
            }
        }
    }

    fn close_frame(&mut self, stack: &mut Vec<Frame>) -> io::Result<()> {
        let frame = stack
            .pop()
            .expect("close_frame is only called with a frame");
        self.sink.finish_directory(frame.id, &frame.totals)?;
        if let Some(parent) = stack.last_mut() {
            parent.totals.entries += frame.totals.entries;
            parent.totals.allocated_bytes = parent
                .totals
                .allocated_bytes
                .saturating_add(frame.totals.allocated_bytes);
            parent.totals.apparent_bytes = parent
                .totals
                .apparent_bytes
                .saturating_add(frame.totals.apparent_bytes);
        }
        Ok(())
    }

    fn unwind(&mut self, stack: &mut Vec<Frame>) -> io::Result<()> {
        while let Some(frame) = stack.last_mut() {
            unread(&mut frame.totals);
            self.close_frame(stack)?;
        }
        Ok(())
    }

    fn account(&mut self, metadata: &Metadata, shared: bool) {
        self.totals.scanned_entries += 1;
        self.since_progress += 1;
        if metadata.kind != EntryKind::Directory {
            self.filesystems.insert(metadata.device);
        }
        let counted = match self.options.accounting {
            Accounting::Allocated => metadata.allocated_bytes,
            Accounting::Apparent => metadata.apparent_bytes,
        };
        if shared {
            self.totals.shared_bytes = self.totals.shared_bytes.saturating_add(counted);
            return;
        }
        self.totals.allocated_bytes = self
            .totals
            .allocated_bytes
            .saturating_add(metadata.allocated_bytes);
        self.totals.apparent_bytes = self
            .totals
            .apparent_bytes
            .saturating_add(metadata.apparent_bytes);
        self.processed_bytes = self
            .processed_bytes
            .saturating_add(match self.options.accounting {
                Accounting::Allocated => metadata.allocated_bytes,
                Accounting::Apparent => metadata.apparent_bytes,
            });
    }

    fn report(&mut self, path: &[u8]) {
        self.throttle();
        let elapsed = self.last_progress.elapsed();
        if elapsed < PROGRESS_MIN_INTERVAL
            || (self.since_progress < PROGRESS_ENTRIES && elapsed < PROGRESS_INTERVAL)
        {
            return;
        }
        self.since_progress = 0;
        self.last_progress = Instant::now();
        self.sink.progress(&Progress {
            scanned_entries: self.totals.scanned_entries,
            processed_bytes: self.processed_bytes,
            inaccessible_directories: self.totals.inaccessible_directories,
            current_path: path.to_vec(),
        });
    }

    fn throttle(&mut self) {
        let Some(limit) = self.options.throttle_bytes_per_second else {
            return;
        };
        if limit == 0 {
            return;
        }
        let earned = self.started.elapsed().as_secs_f64() * limit as f64;
        let spent = self.processed_bytes as f64;
        if spent <= earned {
            return;
        }
        let seconds = (spent - earned) / limit as f64;
        std::thread::sleep(Duration::from_secs_f64(seconds.min(1.0)));
    }

    fn excluded(&self, path: &[u8]) -> bool {
        self.excludes.iter().any(|exclude| is_within(exclude, path))
    }

    fn note_refusal(&mut self, path: &[u8], mount_id: u64, error: &io::Error) {
        match error.raw_os_error() {
            Some(libc::EXDEV) => {
                self.totals.excluded_mounts.push(path.to_vec());
                let message = match self.plan.decision(mount_id) {
                    Some(Decision::OtherFilesystem(kind)) => format!(
                        "Another filesystem ({}) is mounted here; the scan stays on one filesystem.",
                        String::from_utf8_lossy(kind)
                    ),
                    Some(Decision::Repeats) => "This mount shows a tree the scan already counts \
                         elsewhere, so it was not counted twice."
                        .to_owned(),
                    Some(Decision::Contains) => {
                        "This mount shows a wider tree that contains one the \
                         scan already counts, so it was not counted twice. Scan it on its own to \
                         see the rest."
                            .to_owned()
                    }
                    _ => "A mount point was not descended into.".to_owned(),
                };
                self.warn("crossed-filesystem-skipped", message, Some(path.to_vec()));
            }
            Some(libc::ELOOP) => {
                self.totals.complete = false;
                self.warn(
                    "symlink-not-followed",
                    "A symbolic link was not followed.".to_owned(),
                    Some(path.to_vec()),
                );
            }
            _ if moved(error) => self.note_churn(path, error),
            _ => self.note_error(path, "directory", error),
        }
    }

    fn note_churn(&mut self, path: &[u8], error: &io::Error) {
        self.totals.complete = false;
        self.warn(
            "changed-during-scan",
            format!("The directory changed while the scan was reading it: {error}"),
            Some(path.to_vec()),
        );
    }

    fn note_error(&mut self, path: &[u8], what: &str, error: &io::Error) {
        let message = format!("The {what} could not be read: {error}");
        if denied(error) {
            self.note_unread(path, message);
        } else {
            self.totals.complete = false;
            self.warn("unreadable-entry", message, Some(path.to_vec()));
        }
    }

    fn note_unread(&mut self, path: &[u8], message: String) {
        self.totals.complete = false;
        self.totals.inaccessible_directories += 1;
        self.warn("inaccessible-directory", message, Some(path.to_vec()));
    }
}

fn nested_first(roots: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let real: Vec<Vec<u8>> = roots.iter().map(|root| located(root)).collect();
    let mut order: Vec<usize> = (0..roots.len()).collect();
    order.sort_by_cached_key(|index| {
        let around = real.iter().filter(|other| is_within(other, &real[*index]));
        std::cmp::Reverse(around.count())
    });
    order
        .into_iter()
        .map(|index| roots[index].clone())
        .collect()
}

fn resolved(descriptor: RawFd, path: &[u8]) -> Vec<u8> {
    sys::descriptor_path(descriptor).unwrap_or_else(|_| path.to_vec())
}

fn located(path: &[u8]) -> Vec<u8> {
    std::fs::canonicalize(OsStr::from_bytes(path))
        .map_or_else(|_| path.to_vec(), |real| real.into_os_string().into_vec())
}

fn located_entry(path: &[u8]) -> Vec<u8> {
    match path.iter().rposition(|byte| *byte == b'/') {
        Some(slash) if slash > 0 => join(&located(&path[..slash]), &path[slash + 1..]),
        _ => path.to_vec(),
    }
}

fn refusal_reason(error: &io::Error) -> NotEntered {
    match error.raw_os_error() {
        Some(libc::EXDEV) => NotEntered::OtherFilesystem,
        _ if moved(error) => NotEntered::Changed,
        _ if denied(error) => NotEntered::Permission,
        _ => NotEntered::Error,
    }
}

fn moved(error: &io::Error) -> bool {
    error.raw_os_error().is_none_or(|code| {
        matches!(
            code,
            libc::ENOENT | libc::ENOTDIR | libc::ESTALE | libc::ELOOP
        )
    })
}

fn denied(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::EACCES | libc::EPERM))
}

fn unsearchable(directory: RawFd) -> bool {
    sys::metadata_at(directory, b".").is_err_and(|error| denied(&error))
}

fn unread(totals: &mut DirectoryTotals) {
    totals.child_entries = totals.child_entries.filter(|children| *children > 0);
}

pub fn join(parent: &[u8], name: &[u8]) -> Vec<u8> {
    let mut path = Vec::with_capacity(parent.len() + name.len() + 1);
    path.extend_from_slice(parent);
    if path.last() != Some(&b'/') {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    path
}

pub fn is_within(parent: &[u8], child: &[u8]) -> bool {
    if child.len() < parent.len() || !child.starts_with(parent) {
        return false;
    }
    child.len() == parent.len() || parent.last() == Some(&b'/') || child[parent.len()] == b'/'
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Sandbox;

    #[derive(Default)]
    struct Collector {
        rows: Vec<(Option<i64>, Vec<u8>, EntryKind, bool)>,
        finished: Vec<(i64, u64, u64)>,
        progress_calls: usize,
        broken: Vec<Vec<u8>>,
        children: std::collections::HashMap<i64, Option<u64>>,
        reasons: std::collections::HashMap<Vec<u8>, NotEntered>,
    }

    impl ScanSink for Collector {
        fn entry(&mut self, record: &EntryRecord<'_>) -> io::Result<i64> {
            if record.broken {
                self.broken.push(record.name.to_vec());
            }
            self.rows.push((
                record.parent,
                record.name.to_vec(),
                record.metadata.kind,
                record.shared || record.repeated,
            ));
            if let Some(reason) = record.not_entered {
                self.reasons.insert(record.name.to_vec(), reason);
            }
            Ok(self.rows.len() as i64)
        }

        fn finish_directory(&mut self, id: i64, totals: &DirectoryTotals) -> io::Result<()> {
            if let Some(reason) = totals.not_entered {
                let name = self.rows[id as usize - 1].1.clone();
                self.reasons.insert(name, reason);
            }
            self.children.insert(id, totals.child_entries);
            self.finished
                .push((id, totals.allocated_bytes, totals.entries));
            Ok(())
        }

        fn progress(&mut self, _snapshot: &Progress) {
            self.progress_calls += 1;
        }
    }

    fn options(root: &std::path::Path) -> ScanOptions {
        ScanOptions {
            roots: vec![root.as_os_str().as_bytes().to_vec()],
            cross_filesystems: false,
            excludes: Vec::new(),
            accounting: Accounting::Allocated,
            throttle_bytes_per_second: None,
            max_depth: None,
            administrator: false,
        }
    }

    #[test]
    fn an_index_write_failure_closes_the_scan_root_descriptor() {
        let sandbox = Sandbox::new("walk-index-error-fd");
        struct Fails;
        impl ScanSink for Fails {
            fn entry(&mut self, _: &EntryRecord<'_>) -> io::Result<i64> {
                Err(io::Error::other("index full"))
            }
            fn finish_directory(&mut self, _: i64, _: &DirectoryTotals) -> io::Result<()> {
                unreachable!()
            }
            fn progress(&mut self, _: &Progress) {
                unreachable!()
            }
        }
        for _ in 0..32 {
            assert!(
                walk(
                    &options(sandbox.path()),
                    &mut Fails,
                    &AtomicBool::new(false)
                )
                .is_err()
            );
        }
        let descriptors = std::fs::read_dir("/proc/self/fd").unwrap();
        for descriptor in descriptors.flatten() {
            assert_ne!(
                std::fs::read_link(descriptor.path()).ok().as_deref(),
                Some(sandbox.path()),
                "a failed scan retained an open root directory"
            );
        }
    }

    #[test]
    fn a_directory_replaced_after_it_was_indexed_is_read_through_the_one_indexed() {
        let sandbox = Sandbox::new("walk-replaced-directory");
        sandbox.directory(b"child");
        sandbox.file(b"child/reviewed", 1);
        struct Replaces<'a> {
            root: &'a std::path::Path,
            collector: Collector,
        }
        impl ScanSink for Replaces<'_> {
            fn entry(&mut self, record: &EntryRecord<'_>) -> io::Result<i64> {
                let id = self.collector.entry(record)?;
                if record.name == b"child" {
                    std::fs::rename(self.root.join("child"), self.root.join("old-child"))?;
                    std::fs::create_dir(self.root.join("child"))?;
                    std::fs::write(self.root.join("child/unreviewed"), b"new")?;
                }
                Ok(id)
            }
            fn finish_directory(&mut self, id: i64, totals: &DirectoryTotals) -> io::Result<()> {
                self.collector.finish_directory(id, totals)
            }
            fn progress(&mut self, snapshot: &Progress) {
                self.collector.progress(snapshot);
            }
        }
        let mut sink = Replaces {
            root: sandbox.path(),
            collector: Collector::default(),
        };
        let totals = walk(&options(sandbox.path()), &mut sink, &AtomicBool::new(false)).unwrap();
        assert!(totals.complete);
        assert!(sink.collector.rows.iter().any(|row| row.1 == b"reviewed"));
        assert!(!sink.collector.rows.iter().any(|row| row.1 == b"unreviewed"));
    }

    #[test]
    fn a_directory_replaced_between_its_stat_and_its_open_is_tried_once_more() {
        let sandbox = Sandbox::new("walk-retry");
        for name in [b"child".as_slice(), b"gone", b"file"] {
            sandbox.directory(name);
        }
        let options = options(sandbox.path());
        let cancelled = AtomicBool::new(false);
        let mut sink = Collector::default();
        let mut walk = Walk::new(&options, &mut sink, &cancelled);
        let root = Directory::from_descriptor(sys::open_root(&sandbox.bytes()).unwrap()).unwrap();
        let parent = root.descriptor();
        let before = |name: &[u8]| sys::metadata_at(parent, name).unwrap();

        let mut child = before(b"child");
        let old_inode = child.inode;
        std::fs::rename(sandbox.path().join("child"), sandbox.path().join("old")).unwrap();
        sandbox.directory(b"child");
        assert!(
            walk.open_child(parent, 1, b"child", b"/child", &mut child)
                .0
                .is_some()
        );
        assert_ne!(child.inode, old_inode);

        let mut file = before(b"file");
        std::fs::remove_dir(sandbox.path().join("file")).unwrap();
        sandbox.file(b"file", 1);
        assert!(
            walk.open_child(parent, 1, b"file", b"/file", &mut file)
                .0
                .is_none()
        );
        assert_eq!(file.kind, EntryKind::File);
        assert!(walk.totals.complete && walk.totals.warnings.is_empty());

        let mut gone = before(b"gone");
        std::fs::remove_dir(sandbox.path().join("gone")).unwrap();
        assert!(
            walk.open_child(parent, 1, b"gone", b"/gone", &mut gone)
                .0
                .is_none()
        );
        assert!(!walk.totals.complete);
        assert_eq!(walk.totals.warnings[0].code, "changed-during-scan");
        assert_eq!(walk.totals.inaccessible_directories, 0);
    }

    #[test]
    fn a_directory_that_lists_but_cannot_be_searched_is_unread_once_not_changed() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let sandbox = Sandbox::new("walk-unsearchable");
        sandbox.directory(b"listed");
        sandbox.file(b"listed/one", 10);
        sandbox.file(b"listed/two", 10);
        sandbox.chmod(b"listed", 0o444);
        for (root, id) in [
            (sandbox.path().to_path_buf(), 2),
            (sandbox.path().join("listed"), 1),
        ] {
            let mut sink = Collector::default();
            let totals = walk(&options(&root), &mut sink, &AtomicBool::new(false)).unwrap();
            assert!(!totals.complete);
            assert_eq!(totals.inaccessible_directories, 1);
            assert_eq!(totals.warnings.len(), 1);
            assert_eq!(totals.warnings[0].code, "inaccessible-directory");
            assert!(
                totals.warnings[0]
                    .path
                    .as_ref()
                    .unwrap()
                    .ends_with(b"/listed")
            );
            assert_eq!(sink.children[&id], None);
        }
        sandbox.chmod(b"listed", 0o700);
    }

    #[test]
    fn a_root_that_cannot_be_opened_still_has_a_row_of_unknown_contents() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let sandbox = Sandbox::new("walk-locked-root");
        sandbox.directory(b"locked");
        sandbox.chmod(b"locked", 0o000);
        let mut sink = Collector::default();
        let totals = walk(
            &options(&sandbox.path().join("locked")),
            &mut sink,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            (totals.scanned_entries, totals.inaccessible_directories),
            (1, 1)
        );
        assert_eq!(sink.rows[0].2, EntryKind::Directory);
        assert!(sink.finished.is_empty() && !totals.complete);
    }

    #[test]
    fn an_exclude_holds_when_the_scan_root_is_a_symlink() {
        let sandbox = Sandbox::new("walk-linked-root");
        sandbox.directory(b"real/skip");
        sandbox.file(b"real/skip/inside", 1);
        sandbox.symlink(b"real", b"link");
        let mut options = options(&sandbox.path().join("link"));
        options.excludes = vec![join(&sandbox.bytes(), b"real/skip")];
        let mut sink = Collector::default();
        let totals = walk(&options, &mut sink, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            totals.excluded_mounts,
            [join(&sandbox.bytes(), b"link/skip")]
        );
        assert_eq!(totals.scanned_entries, 1);
    }

    #[test]
    fn choosing_a_root_inside_an_exclude_scans_it() {
        let sandbox = Sandbox::new("walk-root-in-exclude");
        sandbox.directory(b"media/disk/skip");
        sandbox.file(b"media/disk/kept", 1);
        sandbox.symlink(b"media/disk", b"link");
        let at = |name: &[u8]| join(&sandbox.bytes(), name);
        for root in [&b"media/disk"[..], b"media", b"link"] {
            let mut options = options(&sandbox.path().join(OsStr::from_bytes(root)));
            options.excludes = vec![at(b"media"), at(b"media/disk/skip")];
            let mut sink = Collector::default();
            let totals = walk(&options, &mut sink, &AtomicBool::new(false)).unwrap();
            assert!(totals.complete && totals.warnings.is_empty());
            assert!(sink.rows.iter().any(|row| row.1 == b"kept"));
            assert_eq!(totals.excluded_mounts.len(), 1);
        }

        let mut options = options(sandbox.path());
        options.roots.push(at(b"media/disk"));
        options.excludes = vec![at(b"media")];
        let mut sink = Collector::default();
        let totals = walk(&options, &mut sink, &AtomicBool::new(false)).unwrap();
        assert_eq!(totals.excluded_mounts, [at(b"media")]);
        assert_eq!(sink.reasons[&b"media"[..]], NotEntered::Excluded);
        assert!(sink.rows.iter().any(|row| row.1 == b"kept"));
    }

    #[test]
    fn a_tree_reached_from_two_roots_is_counted_once_and_measured_under_both() {
        let sandbox = Sandbox::new("walk-nested-roots");
        sandbox.directory(b"inner");
        sandbox.file(b"inner/data", 100_000);
        sandbox.hardlink(b"inner/data", b"inner/again");
        sandbox.file(b"outer", 5_000);
        sandbox.symlink(b"inner", b"alias");
        let run = |roots: &[&[u8]]| {
            let mut options = options(sandbox.path());
            options.roots = roots
                .iter()
                .map(|root| join(&sandbox.bytes(), root))
                .collect();
            let mut sink = Collector::default();
            let totals = walk(&options, &mut sink, &AtomicBool::new(false)).unwrap();
            assert!(totals.complete);
            (totals, sink)
        };
        let (single, alone) = run(&[b"."]);
        let whole = *alone.finished.last().unwrap();
        for roots in [
            &[&b"."[..], b"inner"][..],
            &[b"inner", b"."],
            &[b".", b"inner", b"inner"],
            &[b".", b"alias"],
        ] {
            let (totals, sink) = run(roots);
            assert_eq!(totals.apparent_bytes, single.apparent_bytes, "{roots:?}");
            assert_eq!(totals.allocated_bytes, single.allocated_bytes);
            assert_eq!(totals.shared_bytes, single.shared_bytes);
            assert_eq!(totals.scanned_entries, single.scanned_entries);
            let mut trees: Vec<(u64, u64)> = sink
                .finished
                .iter()
                .filter(|(id, ..)| sink.rows[*id as usize - 1].0.is_none())
                .map(|(_, bytes, entries)| (*bytes, *entries))
                .collect();
            trees.sort_unstable();
            assert_eq!(trees.last(), Some(&(whole.1, whole.2)));
            assert!(trees[0].0 >= 100_000 && trees[0].1 == 3);
            let counted = sink
                .rows
                .iter()
                .filter(|row| row.2 == EntryKind::File && !row.3);
            assert_eq!(counted.count(), 2);
        }
    }

    #[test]
    fn an_outer_root_counts_a_file_linked_in_two_inner_roots_once() {
        let sandbox = Sandbox::new("walk-linked-roots");
        sandbox.directory(b"b");
        sandbox.directory(b"c");
        sandbox.file(b"b/big", 100_000);
        sandbox.hardlink(b"b/big", b"c/same");
        let mut options = options(sandbox.path());
        let measure = |options: &ScanOptions| {
            let mut sink = Collector::default();
            let totals = walk(options, &mut sink, &AtomicBool::new(false)).unwrap();
            let whole = *sink.finished.last().unwrap();
            (totals.allocated_bytes, whole.1, whole.2)
        };
        let alone = measure(&options);
        for inner in [b"b", b"c"] {
            options.roots.push(join(&sandbox.bytes(), inner));
        }
        assert_eq!(measure(&options), alone);
    }

    #[test]
    fn a_tree_shown_by_two_mounts_is_counted_once_from_any_roots_in_any_order() {
        const INSIDE: &str = "DISKTOP_TEST_MOUNTS";
        let unshare = |command: &std::path::Path, arguments: &[&str]| {
            std::process::Command::new("unshare")
                .args(["--user", "--map-root-user", "--mount"])
                .arg(command)
                .args(arguments)
                .env(INSIDE, "1")
                .status()
                .is_ok_and(|status| status.success())
        };
        if std::env::var_os(INSIDE).is_none() {
            if unshare(std::path::Path::new("true"), &[]) {
                let name = "walk::tests::a_tree_shown_by_two_mounts_is_counted_once_from_any_roots_in_any_order";
                let test = std::env::current_exe().unwrap();
                assert!(unshare(&test, &["--exact", name, "--nocapture"]));
            }
            return;
        }

        let sandbox = Sandbox::new("walk-mounts");
        let mount = |arguments: &[&str]| {
            let top = sandbox.path().to_str().unwrap();
            let (options, places) = arguments.split_at(arguments.len() - 2);
            let status = std::process::Command::new("mount")
                .args(options)
                .args(places.iter().map(|place| format!("{top}/{place}")))
                .status();
            assert!(status.unwrap().success());
        };
        mount(&["-t", "tmpfs", "tmpfs", ""]);
        for directory in [
            "pool/media",
            "srv/media",
            "home/data",
            "www/data",
            "one/x",
            "one/y",
            "one/usb",
            "hidden",
            "all/other",
            "all/pool",
        ] {
            sandbox.directory(directory.as_bytes());
        }
        sandbox.file(b"pool/media/film", 1_000_000);
        sandbox.file(b"home/data/mail", 2_000_000);
        sandbox.file(b"one/x/disk", 3_000_000);
        sandbox.file(b"one/list", 0);
        sandbox.file(b"hidden/vm", 5_000_000);
        mount(&["--bind", "pool/media", "srv/media"]);
        mount(&["--bind", "home/data", "www/data"]);
        mount(&["--bind", "one/x", "one/y"]);
        mount(&["--bind", "one/x/disk", "one/list"]);
        mount(&["-t", "tmpfs", "tmpfs", "all/other"]);
        sandbox.directory(b"all/other/back");
        sandbox.file(b"all/other/own", 7_000_000);
        mount(&["--bind", "hidden", "all/other/back"]);
        mount(&["--rbind", "pool", "all/pool"]);

        let run = |cross_filesystems, roots: &[&str]| {
            let options = ScanOptions {
                roots: roots
                    .iter()
                    .map(|root| join(&sandbox.bytes(), root.as_bytes()))
                    .collect(),
                cross_filesystems,
                ..options(sandbox.path())
            };
            let mut sink = Collector::default();
            let totals = walk(&options, &mut sink, &AtomicBool::new(false)).unwrap();
            let skipped = totals.excluded_mounts.iter().map(|path| {
                String::from_utf8_lossy(&path[sandbox.bytes().len() + 1..]).into_owned()
            });
            (
                totals.apparent_bytes / 1_000_000,
                skipped.collect::<Vec<_>>(),
            )
        };
        for cross in [false, true] {
            for (roots, megabytes, skipped) in [
                (&["pool", "srv/media"][..], 1, &[][..]),
                (&["srv/media", "pool"], 1, &[]),
                (&["pool/media", "all/pool"], 1, &[]),
                (&["all/pool", "pool/media"], 1, &[]),
                (&["home", "www"], 2, &["www/data"]),
                (&["www", "home"], 2, &["www/data"]),
                (&["one"], 3, &["one/y"]),
            ] {
                let (counted, left_out) = run(cross, roots);
                assert_eq!(
                    (counted, left_out.as_slice()),
                    (
                        megabytes,
                        skipped
                            .iter()
                            .map(|path| (*path).to_owned())
                            .collect::<Vec<_>>()
                            .as_slice()
                    ),
                    "{roots:?} {cross}"
                );
            }
        }
        assert_eq!(run(true, &["all"]), (13, Vec::new()));
        assert_eq!(
            run(false, &["all"]),
            (1, vec!["all/other".to_owned(), "all/other/back".to_owned()])
        );
        assert_eq!(run(false, &["all", "all/other", "all/other/back"]).0, 13);
        let unmount = std::process::Command::new("umount")
            .args(["--recursive", "--lazy"])
            .arg(sandbox.path())
            .status();
        assert!(unmount.unwrap().success());
    }

    #[test]
    fn a_directory_that_was_not_entered_says_why() {
        let sandbox = Sandbox::new("walk-reasons");
        sandbox.directory(b"deep/below");
        sandbox.directory(b"skip");
        sandbox.file(b"skip-file", 1);
        sandbox.directory(b"open");
        let mut options = options(sandbox.path());
        options.max_depth = Some(1);
        options.excludes = [&b"skip"[..], b"skip-file"]
            .map(|name| join(&sandbox.bytes(), name))
            .to_vec();
        let mut sink = Collector::default();
        let totals = walk(&options, &mut sink, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            sink.reasons,
            [
                (b"below".to_vec(), NotEntered::Depth),
                (b"skip".to_vec(), NotEntered::Excluded),
            ]
            .into()
        );
        assert_eq!(totals.scanned_entries, 4);
        assert!(!sink.rows.iter().any(|row| row.1 == b"skip-file"));

        for (code, reason) in [
            (libc::EXDEV, NotEntered::OtherFilesystem),
            (libc::EACCES, NotEntered::Permission),
            (libc::EPERM, NotEntered::Permission),
            (libc::ELOOP, NotEntered::Changed),
            (libc::ENOENT, NotEntered::Changed),
            (libc::EIO, NotEntered::Error),
        ] {
            assert_eq!(refusal_reason(&io::Error::from_raw_os_error(code)), reason);
        }
    }

    #[test]
    fn a_directory_whose_listing_fails_partway_has_no_child_count() {
        let sandbox = Sandbox::new("walk-half-read");
        sandbox.directory(b"half");
        sandbox.file(b"half/one", 1);
        let options = options(sandbox.path());
        let cancelled = AtomicBool::new(false);
        let mut sink = Collector::default();
        let metadata = sys::metadata_at(libc::AT_FDCWD, &sandbox.bytes()).unwrap();
        let mut walk = Walk::new(&options, &mut sink, &cancelled);
        let id = walk
            .sink
            .entry(&EntryRecord {
                parent: None,
                name: b"half",
                metadata: &metadata,
                shared: false,
                repeated: false,
                broken: false,
                not_entered: None,
            })
            .unwrap();
        let directory =
            Directory::from_descriptor(sys::open_root(&join(&sandbox.bytes(), b"half")).unwrap())
                .unwrap();
        let unreadable = unsafe { libc::open(c"/".as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        assert!(unsafe { libc::dup2(unreadable, directory.descriptor()) } >= 0);
        unsafe { libc::close(unreadable) };
        let mut stack = vec![Frame {
            directory,
            path: b"half".to_vec(),
            id,
            depth: 0,
            mount_id: metadata.mount_id,
            repeated: false,
            totals: DirectoryTotals {
                entries: 1,
                allocated_bytes: 0,
                apparent_bytes: 0,
                child_entries: Some(7),
                not_entered: None,
            },
        }];
        walk.descend(&mut stack).unwrap();
        assert!(!walk.totals.complete);
        assert_eq!(walk.totals.inaccessible_directories, 0);
        assert_eq!(walk.totals.warnings[0].code, "unreadable-entry");
        assert_eq!(sink.children[&id], None);
        assert_eq!(sink.reasons[&b"half"[..]], NotEntered::Error);
    }

    #[test]
    fn an_administrator_scan_lists_btrfs_snapshots_without_counting_them() {
        let beside = std::env::current_exe().unwrap();
        let home = beside.with_file_name(format!("disktop-subvolumes-{}", std::process::id()));
        let btrfs = |arguments: &[&str]| {
            std::process::Command::new("btrfs")
                .arg("subvolume")
                .args(arguments)
                .current_dir(&home)
                .output()
                .is_ok_and(|output| output.status.success())
        };
        std::fs::create_dir(&home).unwrap();
        if !btrfs(&["create", "ordinary"]) {
            std::fs::remove_dir_all(&home).unwrap();
            return;
        }
        std::fs::write(home.join("ordinary/data"), vec![b'x'; 9_000]).unwrap();
        assert!(btrfs(&["snapshot", "ordinary", "copy"]));

        let run = |administrator, roots: &[&str]| {
            let mut options = options(&home);
            options.administrator = administrator;
            options.roots.extend(
                roots
                    .iter()
                    .map(|root| join(home.as_os_str().as_bytes(), root.as_bytes())),
            );
            let mut sink = Collector::default();
            let totals = walk(&options, &mut sink, &AtomicBool::new(false)).unwrap();
            (totals, sink)
        };
        let skipped = run(true, &[]);
        let ordinary = run(false, &[]);
        let chosen = run(true, &["copy"]);
        std::fs::remove_dir_all(&home).unwrap();

        let files = |sink: &Collector| {
            let files = sink.rows.iter().filter(|row| row.1 == b"data");
            files.count()
        };
        assert_eq!(files(&skipped.1), 1);
        assert_eq!(skipped.1.reasons[&b"copy"[..]], NotEntered::Snapshot);
        assert!(skipped.0.complete);
        assert_eq!(skipped.0.excluded_mounts.len(), 1);
        assert_eq!(skipped.0.warnings.len(), 1);
        assert_eq!(skipped.0.warnings[0].code, "snapshot-not-counted");
        assert!(
            skipped.0.warnings[0]
                .message
                .starts_with("1 Btrfs snapshot was")
        );
        assert_eq!(files(&ordinary.1), 2);
        assert!(ordinary.0.warnings.is_empty());
        assert_eq!(files(&chosen.1), 3);
        assert!(chosen.0.warnings.is_empty());
    }

    #[test]
    fn only_a_refused_permission_counts_as_an_inaccessible_directory() {
        for (code, counted, warning) in [
            (libc::EACCES, 1, "inaccessible-directory"),
            (libc::EPERM, 1, "inaccessible-directory"),
            (libc::EINVAL, 0, "unreadable-entry"),
            (libc::EIO, 0, "unreadable-entry"),
        ] {
            let options = options(std::path::Path::new("/"));
            let mut sink = Collector::default();
            let cancelled = AtomicBool::new(false);
            let mut walk = Walk::new(&options, &mut sink, &cancelled);
            let error = io::Error::from_raw_os_error(code);
            walk.note_error(b"/a", "entry", &error);
            assert_eq!(walk.totals.inaccessible_directories, counted, "{error}");
            assert_eq!(walk.totals.warnings[0].code, warning);
            assert!(!walk.totals.complete);
        }
    }

    #[test]
    fn a_link_whose_target_cannot_be_checked_is_not_called_broken() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let sandbox = Sandbox::new("walk-unknown-target");
        sandbox.directory(b"locked");
        sandbox.symlink(b"locked/x", b"unknown");
        sandbox.symlink(b"missing", b"dangling");
        sandbox.symlink(b"loop", b"loop");
        sandbox.chmod(b"locked", 0o000);
        let mut sink = Collector::default();
        walk(&options(sandbox.path()), &mut sink, &AtomicBool::new(false)).unwrap();
        sandbox.chmod(b"locked", 0o700);
        sink.broken.sort();
        assert_eq!(sink.broken, [b"dangling".to_vec(), b"loop".to_vec()]);
    }

    #[test]
    fn a_mount_the_plan_refuses_is_never_opened() {
        let sandbox = Sandbox::new("walk-refused-mount");
        sandbox.directory(b"share");
        let options = options(sandbox.path());
        let cancelled = AtomicBool::new(false);
        let mut sink = Collector::default();
        let mut walk = Walk::new(&options, &mut sink, &cancelled);
        let root = Directory::from_descriptor(sys::open_root(&sandbox.bytes()).unwrap()).unwrap();
        let mut share = sys::metadata_at(root.descriptor(), b"share").unwrap();
        share.mount_id = u64::MAX;
        let table = format!(
            "1 0 0:1 / / rw - ext4 a rw\n{} 1 0:2 / /share rw - autofs b rw\n",
            u64::MAX
        );
        let table = mounts::parse(table.as_bytes());
        walk.plan = MountPlan::new(&table, &mut Vec::new(), b"/", 1, false);
        assert!(
            walk.open_child(root.descriptor(), 1, b"share", b"/share", &mut share)
                .0
                .is_none()
        );
        assert_eq!(walk.totals.excluded_mounts, [b"/share".to_vec()]);
        assert!(walk.totals.warnings[0].message.contains("(autofs)"));
    }

    #[test]
    fn counts_every_entry_once_and_never_follows_a_symlink() {
        let sandbox = Sandbox::new("walk-basic");
        sandbox.file(b"a.txt", 100);
        sandbox.directory(b"nested");
        sandbox.file(b"nested/b.txt", 200);
        sandbox.symlink(b"nested", b"link-to-nested");

        let mut sink = Collector::default();
        let totals = walk(&options(sandbox.path()), &mut sink, &AtomicBool::new(false)).unwrap();

        assert!(totals.complete);
        assert_eq!(totals.scanned_entries, 5);
        assert_eq!(
            sink.rows
                .iter()
                .filter(|row| row.2 == EntryKind::Symlink)
                .count(),
            1
        );
        assert_eq!(
            sink.rows
                .iter()
                .filter(|row| row.1 == b"b.txt".to_vec())
                .count(),
            1
        );
    }

    #[test]
    fn a_second_hardlink_is_listed_but_its_bytes_are_counted_once() {
        let sandbox = Sandbox::new("walk-hardlink");
        sandbox.file(b"original.bin", 8192);
        sandbox.hardlink(b"original.bin", b"copy.bin");

        let mut sink = Collector::default();
        let totals = walk(&options(sandbox.path()), &mut sink, &AtomicBool::new(false)).unwrap();

        assert_eq!(totals.scanned_entries, 3);
        assert_eq!(sink.rows.iter().filter(|row| row.3).count(), 1);
        assert!(totals.shared_bytes > 0);
        assert!((8192..2 * 8192).contains(&totals.apparent_bytes));
    }

    #[test]
    fn names_that_are_not_valid_utf8_survive_as_bytes() {
        let sandbox = Sandbox::new("walk-bytes");
        let name = [b'b', b'a', b'd', 0xff, 0xfe, b'.', b'b', b'i', b'n'];
        sandbox.file(&name, 10);

        let mut sink = Collector::default();
        walk(&options(sandbox.path()), &mut sink, &AtomicBool::new(false)).unwrap();

        assert!(sink.rows.iter().any(|row| row.1 == name.to_vec()));
    }

    #[test]
    fn an_unreadable_directory_is_counted_rather_than_treated_as_empty() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let sandbox = Sandbox::new("walk-denied");
        sandbox.directory(b"locked");
        sandbox.file(b"locked/hidden.txt", 64);
        sandbox.chmod(b"locked", 0o000);

        let mut sink = Collector::default();
        let totals = walk(&options(sandbox.path()), &mut sink, &AtomicBool::new(false)).unwrap();

        assert!(!totals.complete);
        assert_eq!(totals.inaccessible_directories, 1);
        assert!(
            totals
                .warnings
                .iter()
                .any(|warning| warning.code == "inaccessible-directory")
        );
        sandbox.chmod(b"locked", 0o700);
    }

    #[test]
    fn an_excluded_subtree_is_reported_and_not_entered() {
        let sandbox = Sandbox::new("walk-exclude");
        sandbox.directory(b"skip");
        sandbox.file(b"skip/inside.txt", 4096);
        sandbox.file(b"kept.txt", 4096);

        let mut options = options(sandbox.path());
        options.excludes = vec![join(options.roots[0].as_slice(), b"skip")];

        let mut sink = Collector::default();
        let totals = walk(&options, &mut sink, &AtomicBool::new(false)).unwrap();

        assert_eq!(totals.excluded_mounts.len(), 1);
        assert!(!sink.rows.iter().any(|row| row.1 == b"inside.txt".to_vec()));
    }

    #[test]
    fn a_cancelled_walk_reports_partial_rather_than_failing() {
        let sandbox = Sandbox::new("walk-cancel");
        sandbox.file(b"a.txt", 10);

        let mut sink = Collector::default();
        let totals = walk(&options(sandbox.path()), &mut sink, &AtomicBool::new(true)).unwrap();

        assert!(!totals.complete);
        assert!(
            totals
                .warnings
                .iter()
                .any(|warning| warning.code == "cancelled")
        );
        assert_eq!(sink.finished.len(), 1);
        assert_eq!(sink.children[&1], None, "unread is not empty");
    }

    #[test]
    fn a_directory_row_aggregates_its_whole_subtree() {
        let sandbox = Sandbox::new("walk-aggregate");
        sandbox.directory(b"outer");
        sandbox.directory(b"outer/inner");
        sandbox.file(b"outer/inner/big.bin", 65536);

        let mut sink = Collector::default();
        walk(&options(sandbox.path()), &mut sink, &AtomicBool::new(false)).unwrap();

        let root = sink
            .finished
            .iter()
            .find(|finished| finished.0 == 1)
            .expect("the root is finished last");
        assert!(root.1 >= 65536);
        assert_eq!(root.2, 4);
    }

    #[test]
    fn the_warning_list_is_capped_and_says_how_many_it_left_out() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let sandbox = Sandbox::new("walk-warning-cap");
        for index in 0..(MAX_WARNINGS + 40) {
            let name = format!("locked-{index}");
            sandbox.directory(name.as_bytes());
            sandbox.chmod(name.as_bytes(), 0o000);
        }

        let mut sink = Collector::default();
        let totals = walk(&options(sandbox.path()), &mut sink, &AtomicBool::new(false)).unwrap();

        for index in 0..(MAX_WARNINGS + 40) {
            sandbox.chmod(format!("locked-{index}").as_bytes(), 0o700);
        }

        assert_eq!(totals.inaccessible_directories as usize, MAX_WARNINGS + 40);
        assert!(totals.warnings.len() <= MAX_WARNINGS + 1);
        let summary = totals
            .warnings
            .iter()
            .find(|warning| warning.code == "warnings-truncated")
            .expect("the suppressed warnings are summarised");
        assert!(summary.message.contains("40"), "{}", summary.message);
    }

    #[test]
    fn shared_bytes_are_reported_in_the_unit_the_scan_was_asked_for() {
        let sandbox = Sandbox::new("walk-shared-unit");
        sandbox.file(b"original.bin", 100_000);
        sandbox.hardlink(b"original.bin", b"copy.bin");

        let mut allocated = options(sandbox.path());
        allocated.accounting = Accounting::Allocated;
        let mut sink = Collector::default();
        let by_blocks = walk(&allocated, &mut sink, &AtomicBool::new(false)).unwrap();

        let mut apparent = options(sandbox.path());
        apparent.accounting = Accounting::Apparent;
        let mut sink = Collector::default();
        let by_size = walk(&apparent, &mut sink, &AtomicBool::new(false)).unwrap();

        assert_eq!(by_size.shared_bytes, 100_000);
        assert!(by_blocks.shared_bytes >= 100_000);
        assert_eq!(by_blocks.shared_bytes % 512, 0);
    }

    fn chain(root: &std::path::Path, names: &[Vec<u8>]) {
        let root = std::ffi::CString::new(root.as_os_str().as_bytes()).unwrap();
        let mut parent = unsafe { libc::open(root.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
        assert!(parent >= 0);
        for name in names {
            let child = std::ffi::CString::new(name.clone()).unwrap();
            assert_eq!(unsafe { libc::mkdirat(parent, child.as_ptr(), 0o700) }, 0);
            let next =
                unsafe { libc::openat(parent, child.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
            assert!(next >= 0);
            unsafe { libc::close(parent) };
            parent = next;
        }
        let leaf = std::ffi::CString::new("leaf").unwrap();
        let file = unsafe {
            libc::openat(
                parent,
                leaf.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                0o600,
            )
        };
        assert!(file >= 0);
        unsafe {
            libc::close(file);
            libc::close(parent);
        }
    }

    fn remove_chain(root: &std::path::Path, names: &[Vec<u8>]) {
        let root = std::ffi::CString::new(root.as_os_str().as_bytes()).unwrap();
        let mut descriptors =
            vec![unsafe { libc::open(root.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) }];
        for name in names {
            let child = std::ffi::CString::new(name.clone()).unwrap();
            let parent = *descriptors.last().unwrap();
            descriptors.push(unsafe {
                libc::openat(parent, child.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY)
            });
        }
        let leaf = std::ffi::CString::new("leaf").unwrap();
        unsafe { libc::unlinkat(*descriptors.last().unwrap(), leaf.as_ptr(), 0) };
        for (index, name) in names.iter().enumerate().rev() {
            let child = std::ffi::CString::new(name.clone()).unwrap();
            unsafe {
                libc::close(descriptors[index + 1]);
                libc::unlinkat(descriptors[index], child.as_ptr(), libc::AT_REMOVEDIR);
            }
        }
        unsafe { libc::close(descriptors[0]) };
    }

    #[test]
    fn names_at_name_max_in_a_path_longer_than_path_max_are_walked_byte_for_byte() {
        let sandbox = Sandbox::new("walk-long-names");
        let names: Vec<Vec<u8>> = (0..40u8)
            .map(|level| {
                let mut name = vec![0xff, 0xfe, 0x01, b'\n'];
                name.extend_from_slice("🗂".as_bytes());
                name.push(b'0' + level % 10);
                name.resize(255, b'a' + level % 26);
                name
            })
            .collect();
        chain(sandbox.path(), &names);

        let mut sink = Collector::default();
        let totals = walk(&options(sandbox.path()), &mut sink, &AtomicBool::new(false))
            .expect("the walk completes");
        remove_chain(sandbox.path(), &names);

        assert!(
            totals.complete,
            "{:?}",
            totals
                .warnings
                .iter()
                .map(|w| &w.message)
                .collect::<Vec<_>>()
        );
        assert_eq!(totals.scanned_entries, 42);
        for name in &names {
            assert!(
                sink.rows.iter().any(|row| &row.1 == name),
                "a 255-byte name did not survive as bytes"
            );
        }
    }

    #[test]
    fn a_fast_walk_reports_progress_at_most_ten_times_a_second() {
        let sandbox = Sandbox::new("walk-progress-rate");
        for bucket in 0..40 {
            let directory = format!("bucket-{bucket}");
            sandbox.directory(directory.as_bytes());
            for file in 0..500 {
                std::fs::write(
                    sandbox.path().join(&directory).join(format!("f{file}")),
                    b"",
                )
                .expect("a sandbox file");
            }
        }

        let mut sink = Collector::default();
        let started = Instant::now();
        let totals = walk(&options(sandbox.path()), &mut sink, &AtomicBool::new(false)).unwrap();
        let elapsed = started.elapsed();

        assert_eq!(totals.scanned_entries, 1 + 40 + 40 * 500);
        let allowed = (elapsed.as_millis() / 100) as usize;
        assert!(
            sink.progress_calls <= allowed,
            "{} progress events in {elapsed:?}",
            sink.progress_calls
        );
    }

    #[test]
    fn a_tree_deeper_than_the_limit_stops_descending_and_says_so() {
        let sandbox = Sandbox::new("walk-deep");
        let names: Vec<Vec<u8>> = (0..(MAX_DEPTH + 40)).map(|_| b"d".to_vec()).collect();
        chain(sandbox.path(), &names);

        let mut sink = Collector::default();
        let totals = walk(&options(sandbox.path()), &mut sink, &AtomicBool::new(false))
            .expect("a deep tree never overflows or aborts the walk");
        remove_chain(sandbox.path(), &names);

        assert!(!totals.complete);
        assert!(
            totals
                .warnings
                .iter()
                .any(|warning| warning.code == "depth-limit-reached")
        );
        assert_eq!(totals.scanned_entries, 1 + u64::from(MAX_DEPTH) + 1);
        assert_eq!(sink.finished.len(), 1 + MAX_DEPTH as usize);
    }

    #[test]
    fn directories_vanishing_mid_walk_are_churn_not_unreadable_directories() {
        use std::sync::Arc;
        let sandbox = Sandbox::new("walk-churn");
        for slot in 0..64 {
            sandbox.directory(format!("slot-{slot}").as_bytes());
        }
        let root = sandbox.path().to_path_buf();
        let stop = Arc::new(AtomicBool::new(false));
        let churner = {
            let stop = Arc::clone(&stop);
            let root = root.clone();
            std::thread::spawn(move || {
                let mut round = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    for slot in 0..64 {
                        let directory = root.join(format!("slot-{slot}"));
                        let _ = std::fs::remove_file(directory.join("inside"));
                        let _ = std::fs::remove_dir(&directory);
                        if round.is_multiple_of(3) {
                            let _ = std::fs::write(&directory, b"now a file");
                            let _ = std::fs::remove_file(&directory);
                        }
                        let _ = std::fs::create_dir(&directory);
                        let _ = std::fs::write(directory.join("inside"), b"x");
                    }
                    round += 1;
                }
            })
        };

        let mut churned = 0;
        for _ in 0..200 {
            let mut sink = Collector::default();
            let totals = walk(&options(&root), &mut sink, &AtomicBool::new(false))
                .expect("churn never aborts a walk");
            assert_eq!(
                totals.inaccessible_directories,
                0,
                "a vanished directory was reported as unreadable: {:?}",
                totals
                    .warnings
                    .iter()
                    .map(|warning| &warning.message)
                    .collect::<Vec<_>>()
            );
            if totals
                .warnings
                .iter()
                .any(|warning| warning.code == "changed-during-scan")
            {
                churned += 1;
                assert!(!totals.complete, "a walk that saw churn claims to be whole");
            }
        }
        stop.store(true, Ordering::Relaxed);
        churner.join().expect("the churn thread");
        eprintln!("{churned} of 200 walks saw a directory change under them");
    }

    #[test]
    fn the_result_names_the_filesystems_the_walk_actually_read() {
        let sandbox = Sandbox::new("walk-filesystems");
        sandbox.file(b"a.txt", 16);

        let mut sink = Collector::default();
        let totals = walk(&options(sandbox.path()), &mut sink, &AtomicBool::new(false)).unwrap();

        assert_eq!(totals.filesystems.len(), 1);
        assert_ne!(totals.filesystems[0], 0);
    }

    #[test]
    fn segment_boundaries_decide_containment() {
        assert!(is_within(b"/home/user", b"/home/user"));
        assert!(is_within(b"/home/user", b"/home/user/notes"));
        assert!(!is_within(b"/home/user", b"/home/user2"));
        assert!(is_within(b"/", b"/anything"));
    }
}
