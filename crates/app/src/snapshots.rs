use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use disktop_core::domain::models::{Bytes, EntryKind, RawPath};
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::scan::{
    Accounting, EntryFilter, EntryQuery, EntrySort, FileIndexPort, SortOrder,
};
use disktop_core::ports::snapshots::{
    DirectorySummary, RetentionLimits, SnapshotScope, SnapshotStore, SnapshotSummary,
};
use disktop_core::{CancelToken, Result};

use crate::scan::{ScanSummary, applicable_excludes};

pub const SNAPSHOT_DIRECTORIES: usize = 200;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecordedScope {
    pub excludes: Vec<RawPath>,
}

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum DiffOutcome {
    Diff(SnapshotDiff),
    Missing { id: String },
    Incomparable { reasons: Vec<String> },
}

disktop_core::string_enum!(ChangeKind {
    Grew => "grew",
    Shrank => "shrank",
    Added => "added",
    Removed => "removed",
    Unchanged => "unchanged",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryChange {
    pub path: RawPath,
    pub kind: ChangeKind,
    pub earlier_bytes: Bytes,
    pub later_bytes: Bytes,
    pub delta_bytes: i128,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotDiff {
    pub earlier: SnapshotSummary,
    pub later: SnapshotSummary,
    pub total_delta_bytes: i128,
    pub directories: Vec<DirectoryChange>,
    pub uncertain: bool,
    pub uncertainty: Vec<String>,
}

pub struct SnapshotService {
    store: Arc<dyn SnapshotStore>,
    index: Arc<dyn FileIndexPort>,
}

impl SnapshotService {
    pub fn new(store: Arc<dyn SnapshotStore>, index: Arc<dyn FileIndexPort>) -> Self {
        Self { store, index }
    }

    pub fn record(
        &self,
        summary: &ScanSummary,
        scope: &RecordedScope,
        now: Timestamp,
    ) -> Result<SnapshotSummary> {
        let scanned_at = now.to_iso();
        let scan_id = &summary.scan_id;
        let suffix: String = scan_id
            .chars()
            .skip(scan_id.chars().count().saturating_sub(8))
            .collect();
        let snapshot = SnapshotSummary {
            id: format!("snap-{}-{suffix}", scanned_at.replace([':', '.'], "-")),
            scan_id: scan_id.clone(),
            scanned_at,
            scope: SnapshotScope {
                roots: summary.roots.clone(),
                excludes: applicable_excludes(&scope.excludes, &summary.roots),
                accounting: summary.accounting,
                cross_filesystems: summary.cross_filesystems,
                max_depth: summary.max_depth.map(|depth| depth.to_string()),
                filesystems: summary.filesystems.clone(),
                same_filesystem_mounts: Some(true),
                administrator: summary.administrator,
            },
            totals: summary.totals,
            completeness: summary.completeness.clone(),
            directories: self.top_directories(scan_id, summary.accounting)?,
        };
        self.store.save(&snapshot)?;
        Ok(snapshot)
    }

    pub fn list(&self) -> Result<Vec<SnapshotSummary>> {
        self.store.list()
    }

    pub fn diff(&self, earlier_id: &str, later_id: &str) -> Result<DiffOutcome> {
        let missing = |id: &str| Ok(DiffOutcome::Missing { id: id.to_owned() });
        let Some(earlier) = self.store.get(earlier_id)? else {
            return missing(earlier_id);
        };
        let Some(later) = self.store.get(later_id)? else {
            return missing(later_id);
        };
        let reasons = incompatibilities(&earlier.scope, &later.scope);
        Ok(if reasons.is_empty() {
            DiffOutcome::Diff(compare(earlier, later))
        } else {
            DiffOutcome::Incomparable { reasons }
        })
    }

    pub fn prune(&self, limits: &RetentionLimits) -> Result<usize> {
        self.store.prune(limits)
    }

    fn top_directories(
        &self,
        scan_id: &str,
        accounting: Accounting,
    ) -> Result<Vec<DirectorySummary>> {
        let query = EntryQuery {
            scan_id: scan_id.to_owned(),
            filter: EntryFilter {
                kinds: Some(vec![EntryKind::Directory]),
                ..EntryFilter::default()
            },
            sort: match accounting {
                Accounting::Allocated => EntrySort::Allocated,
                Accounting::Apparent => EntrySort::Apparent,
            },
            order: SortOrder::Descending,
            limit: SNAPSHOT_DIRECTORIES,
            cursor: None,
            include_type_totals: false,
            include_owner_totals: false,
        };
        let page = self.index.query(&query, &CancelToken::new())?;
        Ok(page
            .entries
            .into_iter()
            .map(|entry| DirectorySummary {
                path: entry.path,
                allocated_bytes: entry.allocated_bytes,
                apparent_bytes: entry.apparent_bytes,
                entries: 0,
            })
            .collect())
    }
}

pub fn incompatibilities(earlier: &SnapshotScope, later: &SnapshotScope) -> Vec<String> {
    let mut reasons = Vec::new();
    if earlier.accounting != later.accounting {
        reasons.push(format!(
            "One scan counted {} bytes and the other counted {} bytes.",
            earlier.accounting.as_str(),
            later.accounting.as_str()
        ));
    }
    if earlier.administrator != later.administrator {
        reasons.push(
            "One scan ran with administrator access and the other did not, so they could not read the same directories."
                .into(),
        );
    }
    let same_filesystem_mounts = |scope: &SnapshotScope| scope.same_filesystem_mounts == Some(true);
    if earlier.cross_filesystems != later.cross_filesystems {
        reasons.push("One scan crossed filesystem boundaries and the other did not.".into());
    } else if !earlier.cross_filesystems
        && same_filesystem_mounts(earlier) != same_filesystem_mounts(later)
    {
        reasons.push("One scan stopped at every mount and the other also walked the filesystem's other mounts, such as Btrfs subvolumes.".into());
    }
    if earlier.max_depth != later.max_depth {
        let depth = |scope: &SnapshotScope| {
            scope
                .max_depth
                .clone()
                .unwrap_or_else(|| "unlimited".into())
        };
        reasons.push(format!(
            "One scan stopped at depth {} and the other at depth {}.",
            depth(earlier),
            depth(later)
        ));
    }
    if !same_set(&earlier.roots, &later.roots) {
        reasons.push("The two scans covered different roots.".into());
    }
    if !same_set(&earlier.excludes, &later.excludes) {
        reasons.push("The two scans excluded different paths.".into());
    }
    let (before, after) = (lasting_filesystems(earlier), lasting_filesystems(later));
    if !before.is_empty() && !after.is_empty() && before != after {
        reasons.push("The two scans touched different filesystems.".into());
    }
    reasons
}

// A bare number is a device number, which the kernel may assign differently after a reboot or remount.
fn lasting_filesystems(scope: &SnapshotScope) -> BTreeSet<&str> {
    scope
        .filesystems
        .iter()
        .map(String::as_str)
        .filter(|id| !id.bytes().all(|byte| byte.is_ascii_digit()))
        .collect()
}

fn compare(earlier: SnapshotSummary, later: SnapshotSummary) -> SnapshotDiff {
    let apparent = later.scope.accounting == Accounting::Apparent;
    let measured = |entry: &DirectorySummary| {
        if apparent {
            entry.apparent_bytes
        } else {
            entry.allocated_bytes
        }
    };
    let total = |snapshot: &SnapshotSummary| {
        i128::from(if apparent {
            snapshot.totals.apparent_bytes
        } else {
            snapshot.totals.allocated_bytes
        })
    };
    let change = |path: &RawPath, before: Option<Bytes>, after: Option<Bytes>| {
        let (earlier_bytes, later_bytes) = (before.unwrap_or(0), after.unwrap_or(0));
        let delta_bytes = i128::from(later_bytes) - i128::from(earlier_bytes);
        DirectoryChange {
            path: path.clone(),
            kind: match (before, after) {
                (None, _) => ChangeKind::Added,
                (_, None) => ChangeKind::Removed,
                _ if delta_bytes > 0 => ChangeKind::Grew,
                _ if delta_bytes < 0 => ChangeKind::Shrank,
                _ => ChangeKind::Unchanged,
            },
            earlier_bytes,
            later_bytes,
            delta_bytes,
        }
    };

    let by_path = |snapshot: &SnapshotSummary| -> BTreeMap<RawPath, Bytes> {
        snapshot
            .directories
            .iter()
            .map(|entry| (entry.path.clone(), measured(entry)))
            .collect()
    };
    let (before, after) = (by_path(&earlier), by_path(&later));
    let present = later.directories.iter().map(|entry| {
        change(
            &entry.path,
            before.get(&entry.path).copied(),
            Some(measured(entry)),
        )
    });
    let gone = earlier
        .directories
        .iter()
        .filter(|entry| !after.contains_key(&entry.path))
        .map(|entry| change(&entry.path, Some(measured(entry)), None));
    let mut directories: Vec<_> = present.chain(gone).collect();
    directories.sort_by_key(|change| std::cmp::Reverse(change.delta_bytes.unsigned_abs()));

    let mut uncertainty = Vec::new();
    for (name, snapshot) in [("earlier", &earlier), ("later", &later)] {
        if !snapshot.completeness.complete {
            uncertainty.push(format!(
                "The {name} scan was incomplete, so part of the tree it reports was never measured."
            ));
        }
    }
    let named = |scope: &SnapshotScope| !lasting_filesystems(scope).is_empty();
    if named(&earlier.scope) != named(&later.scope) {
        uncertainty.push("One scan recorded filesystem names and the other only device numbers, as Disktop 1.0.0 did, so whether they covered the same filesystems cannot be checked.".into());
    } else if !same_set(&earlier.scope.filesystems, &later.scope.filesystems) {
        uncertainty.push("The scans recorded different device numbers, which can change after a reboot or remount, so they may not have covered the same filesystems.".into());
    }
    if directories
        .iter()
        .any(|change| matches!(change.kind, ChangeKind::Added | ChangeKind::Removed))
    {
        uncertainty.push("A directory present on only one side may have been created, removed, renamed, or simply pushed out of the snapshot's top entries.".into());
    }

    SnapshotDiff {
        total_delta_bytes: total(&later) - total(&earlier),
        earlier,
        later,
        directories,
        uncertain: !uncertainty.is_empty(),
        uncertainty,
    }
}

fn same_set<T: Ord>(left: &[T], right: &[T]) -> bool {
    left.iter().collect::<BTreeSet<_>>() == right.iter().collect::<BTreeSet<_>>()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use disktop_core::domain::models::{IndexedEntry, ScanCompleteness};
    use disktop_core::ports::scan::{EntryPage, ScanTotals};

    use super::*;

    #[derive(Default)]
    struct Store(Mutex<Vec<SnapshotSummary>>);

    impl SnapshotStore for Store {
        fn save(&self, snapshot: &SnapshotSummary) -> Result<()> {
            self.0.lock().unwrap().push(snapshot.clone());
            Ok(())
        }

        fn list(&self) -> Result<Vec<SnapshotSummary>> {
            Ok(self.0.lock().unwrap().clone())
        }

        fn get(&self, id: &str) -> Result<Option<SnapshotSummary>> {
            let stored = self.0.lock().unwrap();
            Ok(stored.iter().find(|snapshot| snapshot.id == id).cloned())
        }

        fn prune(&self, _limits: &RetentionLimits) -> Result<usize> {
            Ok(0)
        }
    }

    #[derive(Default)]
    struct Index(Mutex<Vec<EntryQuery>>);

    impl FileIndexPort for Index {
        fn query(&self, query: &EntryQuery, _cancel: &CancelToken) -> Result<EntryPage> {
            self.0.lock().unwrap().push(query.clone());
            Ok(EntryPage {
                entries: vec![IndexedEntry {
                    id: "1".into(),
                    parent_id: None,
                    path: RawPath::from_utf8("/home/example/projects"),
                    kind: EntryKind::Directory,
                    device: 2049,
                    inode: 7,
                    mount_id: "29".into(),
                    link_count: 3,
                    apparent_bytes: 900,
                    allocated_bytes: 1000,
                    owner_id: 1000,
                    modified_nanoseconds: 1,
                    shared: false,
                    child_entries: Some(2),
                    not_entered: None,
                    broken: None,
                }],
                ..EntryPage::default()
            })
        }
    }

    fn paths(texts: &[&str]) -> Vec<RawPath> {
        texts.iter().map(|text| RawPath::from_utf8(text)).collect()
    }

    fn scope() -> SnapshotScope {
        SnapshotScope {
            roots: paths(&["/home/example"]),
            excludes: paths(&["/proc"]),
            accounting: Accounting::Allocated,
            cross_filesystems: false,
            max_depth: None,
            filesystems: vec!["btrfs:aaaa".into()],
            same_filesystem_mounts: Some(true),
            administrator: false,
        }
    }

    fn on(filesystems: &[&str]) -> SnapshotScope {
        SnapshotScope {
            filesystems: filesystems.iter().map(|&id| id.into()).collect(),
            ..scope()
        }
    }

    fn snapshot(id: &str, scope: SnapshotScope, directories: &[(&str, u64)]) -> SnapshotSummary {
        SnapshotSummary {
            id: id.into(),
            scan_id: format!("scan-{id}"),
            scanned_at: "2026-09-01T00:00:00.000Z".into(),
            scope,
            totals: ScanTotals {
                allocated_bytes: 1000,
                apparent_bytes: 900,
                shared_bytes: 0,
            },
            completeness: ScanCompleteness {
                complete: true,
                ..ScanCompleteness::default()
            },
            directories: directories
                .iter()
                .map(|(path, bytes)| DirectorySummary {
                    path: RawPath::from_utf8(path),
                    allocated_bytes: *bytes,
                    apparent_bytes: *bytes,
                    entries: 0,
                })
                .collect(),
        }
    }

    fn diff(earlier: SnapshotSummary, later: SnapshotSummary) -> DiffOutcome {
        let ids = (earlier.id.clone(), later.id.clone());
        let store = Arc::new(Store(Mutex::new(vec![earlier, later])));
        SnapshotService::new(store, Arc::new(Index::default()))
            .diff(&ids.0, &ids.1)
            .unwrap()
    }

    fn compared(earlier: SnapshotSummary, later: SnapshotSummary) -> SnapshotDiff {
        match diff(earlier, later) {
            DiffOutcome::Diff(diff) => diff,
            other => panic!("{other:?}"),
        }
    }

    fn summary() -> ScanSummary {
        ScanSummary {
            scan_id: "scan-abcdef12".into(),
            accounting: Accounting::Apparent,
            roots: paths(&["/run/media/me/disk"]),
            completeness: ScanCompleteness {
                complete: true,
                ..ScanCompleteness::default()
            },
            totals: ScanTotals::default(),
            filesystems: vec!["btrfs:aaaa".into(), "xfs:bbbb".into()],
            cross_filesystems: true,
            max_depth: Some(6),
            administrator: true,
        }
    }

    #[test]
    fn every_way_two_scans_can_differ_is_named() {
        let limited = SnapshotScope {
            max_depth: Some("3".into()),
            administrator: true,
            ..scope()
        };
        for same in [scope(), limited] {
            assert!(incompatibilities(&same, &same).is_empty());
        }
        for (later, reason) in [
            (
                SnapshotScope {
                    accounting: Accounting::Apparent,
                    ..scope()
                },
                "apparent bytes",
            ),
            (
                SnapshotScope {
                    administrator: true,
                    ..scope()
                },
                "administrator access",
            ),
            (
                SnapshotScope {
                    cross_filesystems: true,
                    ..scope()
                },
                "crossed filesystem",
            ),
            (
                SnapshotScope {
                    same_filesystem_mounts: None,
                    ..scope()
                },
                "stopped at every mount",
            ),
            (
                SnapshotScope {
                    max_depth: Some("1".into()),
                    ..scope()
                },
                "at depth",
            ),
            (
                SnapshotScope {
                    roots: paths(&["/var"]),
                    ..scope()
                },
                "different roots",
            ),
            (
                SnapshotScope {
                    excludes: Vec::new(),
                    ..scope()
                },
                "excluded different",
            ),
            (on(&["xfs:bbbb"]), "different filesystems"),
        ] {
            for (earlier, later) in [(scope(), later.clone()), (later, scope())] {
                let reasons = incompatibilities(&earlier, &later);
                assert_eq!(reasons.len(), 1, "{reasons:?}");
                assert!(reasons[0].contains(reason), "{}", reasons[0]);
            }
        }
    }

    #[test]
    fn crossing_every_mount_means_the_same_with_and_without_a_recorded_mount_policy() {
        let crossing = |same_filesystem_mounts| SnapshotScope {
            cross_filesystems: true,
            same_filesystem_mounts,
            ..scope()
        };
        assert!(incompatibilities(&crossing(None), &crossing(Some(true))).is_empty());
    }

    #[test]
    fn device_numbers_that_moved_make_growth_uncertain_and_not_incomparable() {
        for (earlier, later, uncertain) in [
            (&["30", "48", "49"][..], &["30", "48", "50", "61"][..], true),
            (&["30", "48"], &["48", "30"], false),
            (&["30"], &["btrfs:aaaa"], true),
            (&["btrfs:aaaa", "51"], &["btrfs:aaaa", "50"], true),
            (&["btrfs:aaaa"], &["btrfs:aaaa"], false),
        ] {
            let diff = compared(
                snapshot("a", on(earlier), &[]),
                snapshot("b", on(later), &[]),
            );
            assert_eq!(diff.uncertain, uncertain, "{earlier:?} {later:?}");
            assert_eq!(diff.uncertainty.len(), usize::from(uncertain));
        }
    }

    #[test]
    fn a_scan_that_only_kept_device_numbers_is_not_said_to_have_other_ones() {
        let diff = compared(
            snapshot("a", on(&["30"]), &[]),
            snapshot("b", on(&["btrfs:aaaa"]), &[]),
        );
        assert!(diff.uncertainty[0].contains("only device numbers"));
        assert!(!diff.uncertainty[0].contains("different"));
    }

    #[test]
    fn a_diff_ranks_the_largest_movement_first() {
        let diff = compared(
            snapshot("a", scope(), &[("/p", 1000), ("/gone", 500), ("/same", 7)]),
            snapshot("b", scope(), &[("/new", 100), ("/same", 7), ("/p", 9000)]),
        );
        let changes: Vec<_> = diff
            .directories
            .iter()
            .map(|change| (change.path.display(), change.kind, change.delta_bytes))
            .collect();
        assert_eq!(
            changes,
            [
                ("/p".into(), ChangeKind::Grew, 8000),
                ("/gone".into(), ChangeKind::Removed, -500),
                ("/new".into(), ChangeKind::Added, 100),
                ("/same".into(), ChangeKind::Unchanged, 0),
            ]
        );
        assert_eq!(diff.directories[1].later_bytes, 0);
        assert!(diff.uncertain);
        let back = compared(
            snapshot("a", scope(), &[("/p", 9000)]),
            snapshot("b", scope(), &[("/p", 1000)]),
        );
        assert_eq!(back.directories[0].kind, ChangeKind::Shrank);
    }

    #[test]
    fn a_missing_or_incomparable_snapshot_is_an_answer() {
        let stored = snapshot("a", scope(), &[]);
        let service = SnapshotService::new(
            Arc::new(Store(Mutex::new(vec![stored.clone()]))),
            Arc::new(Index::default()),
        );
        for (earlier, later) in [("a", "none"), ("none", "a")] {
            assert_eq!(
                service.diff(earlier, later).unwrap(),
                DiffOutcome::Missing { id: "none".into() }
            );
        }
        let administrator = SnapshotScope {
            administrator: true,
            ..scope()
        };
        let outcome = diff(stored, snapshot("b", administrator, &[]));
        assert!(matches!(outcome, DiffOutcome::Incomparable { reasons } if reasons.len() == 1));
    }

    #[test]
    fn an_incomplete_scan_on_either_side_makes_the_diff_uncertain() {
        let whole = snapshot("a", scope(), &[]);
        let mut partial = snapshot("b", scope(), &[]);
        partial.completeness.complete = false;
        for (earlier, later, side) in [
            (partial.clone(), whole.clone(), "earlier"),
            (whole, partial, "later"),
        ] {
            let diff = compared(earlier, later);
            assert!(diff.uncertain);
            assert!(diff.uncertainty[0].contains(&format!("{side} scan was incomplete")));
        }
    }

    #[test]
    fn an_apparent_history_reports_apparent_bytes() {
        let sparse = |id: &str, apparent_bytes| {
            let apparent = SnapshotScope {
                accounting: Accounting::Apparent,
                ..scope()
            };
            let mut stored = snapshot(id, apparent, &[("/vm.qcow2", 4096)]);
            stored.directories[0].apparent_bytes = apparent_bytes;
            stored.totals.apparent_bytes = apparent_bytes;
            stored
        };
        let diff = compared(sparse("a", 10_000_000_000), sparse("b", 210_000_000_000));
        assert_eq!(diff.total_delta_bytes, 200_000_000_000);
        assert_eq!(diff.directories[0].delta_bytes, 200_000_000_000);
        assert_eq!(diff.directories[0].later_bytes, 210_000_000_000);
    }

    #[test]
    fn recording_keeps_the_scope_the_scan_used_and_its_largest_directories() {
        let (store, index) = (Arc::new(Store::default()), Arc::new(Index::default()));
        let service = SnapshotService::new(store.clone(), index.clone());
        let configured = RecordedScope {
            excludes: paths(&["/proc", "/run"]),
        };
        let now = Timestamp::parse_iso("2026-09-30T12:00:00.000Z").unwrap();
        let recorded = service.record(&summary(), &configured, now).unwrap();

        assert_eq!(recorded.id, "snap-2026-09-30T12-00-00-000Z-abcdef12");
        assert_eq!(recorded.scanned_at, "2026-09-30T12:00:00.000Z");
        assert_eq!(
            recorded.scope,
            SnapshotScope {
                roots: paths(&["/run/media/me/disk"]),
                excludes: paths(&["/proc"]),
                accounting: Accounting::Apparent,
                cross_filesystems: true,
                max_depth: Some("6".into()),
                filesystems: vec!["btrfs:aaaa".into(), "xfs:bbbb".into()],
                same_filesystem_mounts: Some(true),
                administrator: true,
            }
        );
        assert_eq!(recorded.directories[0].allocated_bytes, 1000);
        assert_eq!(*store.0.lock().unwrap(), [recorded]);
        let queries = index.0.lock().unwrap();
        assert_eq!(queries[0].filter.kinds, Some(vec![EntryKind::Directory]));
        assert_eq!(queries[0].sort, EntrySort::Apparent);
        assert_eq!(queries[0].limit, SNAPSHOT_DIRECTORIES);
    }
}
