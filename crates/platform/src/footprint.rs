use std::sync::Arc;

use disktop_core::domain::findings::SizeBasis;
use disktop_core::domain::models::{EntryKind, RawPath, Warning};
use disktop_core::domain::paths::{is_within, scan_reaches};
use disktop_core::ports::providers::{
    FootprintMeasurement, FootprintPort, FootprintReading, IndexEntries, IndexSearch,
    IndexSearchPort, OwnerUsage, OwnerUsageReading,
};
use disktop_core::ports::scan::{
    Accounting, EntryFilter, EntryPage, EntryQuery, EntrySort, FileIndexPort, ScanEvent, ScanPort,
    ScanRequest, SortOrder,
};
use disktop_core::ports::snapshots::{SnapshotStore, SnapshotSummary};
use disktop_core::{CancelToken, Error, Result};

const OWNER_TOTALS_CAP: usize = 64;
const MAX_PAGE: usize = 1000;
const NO_RESULT: &str = "The measuring scan ended without a result.";
const NO_ROW: &str = "The scan index holds no row for this path.";
const LOWER_BOUND: &str = " Something inside could not be read or is excluded from scans, so the real size may be larger.";
const POLICY_WARNINGS: [&str; 2] = ["snapshot-not-counted", "crossed-filesystem-skipped"];
const WARNED_ONCE: &str = "depth-limit-reached";

pub trait MeasurementIndex: ScanPort + FileIndexPort {}
impl<T: ScanPort + FileIndexPort> MeasurementIndex for T {}

pub struct IndexFootprintOptions {
    pub measurement: Arc<dyn MeasurementIndex>,
    pub index: Arc<dyn FileIndexPort>,
    pub snapshots: Arc<dyn SnapshotStore>,
    pub home: Option<RawPath>,
    pub accounting: Accounting,
    pub cross_filesystems: bool,
    pub excludes: Vec<RawPath>,
}

pub struct IndexFootprint {
    options: IndexFootprintOptions,
}

struct Covering {
    scan_id: String,
    complete: bool,
}

impl IndexFootprint {
    pub fn new(options: IndexFootprintOptions) -> Self {
        Self { options }
    }

    fn first_held(
        &self,
        wanted: &RawPath,
        query: impl Fn(&str) -> EntryQuery,
        cancel: &CancelToken,
    ) -> Result<Option<(Covering, EntryPage)>> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        for covering in covering_scans(&self.options.snapshots.list()?, wanted) {
            if let Some(page) = self.page(&query(&covering.scan_id), cancel)? {
                return Ok(Some((covering, page)));
            }
        }
        Ok(None)
    }

    fn page(&self, query: &EntryQuery, cancel: &CancelToken) -> Result<Option<EntryPage>> {
        match self.options.index.query(query, cancel) {
            Ok(page) => Ok(Some(page)),
            Err(Error::CapabilityUnavailable(_) | Error::StaleScanIndex { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn read_row(
        &self,
        scan_id: &str,
        accounting: Accounting,
        path: &RawPath,
        missed: &dyn Fn(&RawPath) -> bool,
        cancel: &CancelToken,
    ) -> FootprintMeasurement {
        let filter = EntryFilter {
            at_path: Some(path.clone()),
            ..EntryFilter::default()
        };
        let mut query = largest(scan_id, filter, 1);
        if accounting == Accounting::Apparent {
            query.sort = EntrySort::Apparent;
        }
        let page = match self.options.measurement.query(&query, cancel) {
            Ok(page) => page,
            Err(Error::CapabilityUnavailable(capability)) => {
                return unmeasured(path, &capability.explanation);
            }
            Err(Error::Cancelled) => return unmeasured(path, "The measurement was cancelled."),
            Err(_) => return unmeasured(path, NO_ROW),
        };
        let Some(row) = page.entries.iter().find(|entry| entry.path == *path) else {
            return unmeasured(path, NO_ROW);
        };
        let (bytes, basis, explanation) = match accounting {
            Accounting::Apparent => (
                row.apparent_bytes,
                SizeBasis::MeasuredApparent,
                "The size the files claim, measured by the scan that covered this path.",
            ),
            Accounting::Allocated => (
                row.allocated_bytes,
                SizeBasis::MeasuredAllocated,
                "Blocks on disk, measured by the scan that covered this path.",
            ),
        };
        let partial = row.kind == EntryKind::Directory && missed(path);
        FootprintMeasurement {
            path: path.clone(),
            bytes: Some(bytes),
            basis,
            explanation: format!("{explanation}{}", if partial { LOWER_BOUND } else { "" }),
            partial,
        }
    }
}

impl FootprintPort for IndexFootprint {
    fn measure(&self, paths: &[RawPath], cancel: &CancelToken) -> Result<FootprintReading> {
        if paths.is_empty() {
            return Ok(FootprintReading {
                complete: true,
                ..FootprintReading::default()
            });
        }
        let request = ScanRequest {
            roots: paths.to_vec(),
            cross_filesystems: self.options.cross_filesystems,
            excludes: self.options.excludes.clone(),
            accounting: self.options.accounting,
            throttle_bytes_per_second: None,
            max_depth: None,
            admin: false,
        };
        let mut warnings = Vec::new();
        let mut finished = None;
        let outcome = self.options.measurement.run(
            &request,
            &mut |event| match event {
                ScanEvent::Progress { .. } => {}
                ScanEvent::Warning(warning) => warnings.push(warning),
                ScanEvent::Complete {
                    scan_id,
                    accounting,
                    completeness,
                    ..
                } => finished = Some((scan_id, accounting, completeness)),
            },
            cancel,
        );
        match outcome {
            Ok(()) => {}
            Err(Error::CapabilityUnavailable(capability)) => {
                let reason = &capability.explanation;
                return Ok(nothing_measured(
                    paths,
                    reason,
                    format!("Footprints could not be measured: {reason}"),
                ));
            }
            Err(error) => return Err(error),
        }
        let Some((scan_id, accounting, completeness)) = finished else {
            return Ok(nothing_measured(paths, NO_RESULT, NO_RESULT.into()));
        };

        warnings.extend(completeness.warnings);
        let missed = |path: &RawPath| {
            let below = |missed: &RawPath| is_within(path.bytes(), missed.bytes());
            completeness.excluded_mounts.iter().any(below)
                || !completeness.complete && may_have_missed(&warnings, below)
        };
        let measurements: Vec<_> = paths
            .iter()
            .map(|path| self.read_row(&scan_id, accounting, path, &missed, cancel))
            .collect();
        Ok(FootprintReading {
            complete: completeness.complete && !measurements.iter().any(|found| found.partial),
            measurements,
            warnings,
        })
    }
}

impl IndexSearchPort for IndexFootprint {
    fn entries_under(
        &self,
        root: &RawPath,
        filter: &EntryFilter,
        sort: EntrySort,
        limit: usize,
        cancel: &CancelToken,
    ) -> Result<IndexEntries> {
        let query = |scan_id: &str| {
            let filter = EntryFilter {
                under_path: Some(root.clone()),
                ..filter.clone()
            };
            EntryQuery {
                sort,
                ..largest(scan_id, filter, limit)
            }
        };
        let Some((covering, mut page)) = self.first_held(root, query, cancel)? else {
            return Ok(IndexEntries::default());
        };
        let mut entries = std::mem::take(&mut page.entries);
        while page.next_cursor.is_some() && entries.len() < limit {
            let next = EntryQuery {
                limit: (limit - entries.len()).min(MAX_PAGE),
                cursor: page.next_cursor.take(),
                ..query(&covering.scan_id)
            };
            let Some(following) = self.page(&next, cancel)? else {
                return Ok(IndexEntries::default());
            };
            page = following;
            entries.append(&mut page.entries);
        }
        Ok(IndexEntries {
            truncated: page.next_cursor.is_some(),
            entries,
            searched: true,
            complete: covering.complete,
        })
    }

    fn directories_named(
        &self,
        names: &[String],
        limit: usize,
        cancel: &CancelToken,
    ) -> Result<IndexSearch> {
        let Some((first, others)) = names.split_first() else {
            return Ok(IndexSearch {
                searched: true,
                complete: true,
                ..IndexSearch::default()
            });
        };
        let Some(home) = &self.options.home else {
            return Ok(IndexSearch::default());
        };
        let share = limit / names.len();
        let query = |scan_id: &str, name: &str| {
            let filter = EntryFilter {
                name_contains: Some(name.to_owned()),
                kinds: Some(vec![EntryKind::Directory]),
                ..under(home)
            };
            largest(scan_id, filter, share)
        };
        let Some((covering, page)) =
            self.first_held(home, |scan_id| query(scan_id, first), cancel)?
        else {
            return Ok(IndexSearch::default());
        };

        let mut paths = Vec::new();
        let mut truncated = false;
        let mut keep = |name: &str, page: EntryPage| {
            truncated |= page.next_cursor.is_some();
            paths.extend(
                page.entries
                    .into_iter()
                    .map(|entry| entry.path)
                    .filter(|path| {
                        path.bytes().rsplit(|byte| *byte == b'/').next() == Some(name.as_bytes())
                    }),
            );
        };
        keep(first, page);
        for name in others {
            let Some(page) = self.page(&query(&covering.scan_id, name), cancel)? else {
                return Ok(IndexSearch::default());
            };
            keep(name, page);
        }
        truncated |= paths.len() > limit;
        paths.truncate(limit);
        Ok(IndexSearch {
            paths,
            searched: true,
            truncated,
            complete: covering.complete,
        })
    }

    fn owner_totals(&self, limit: usize, cancel: &CancelToken) -> Result<OwnerUsageReading> {
        let Some(home) = &self.options.home else {
            return Ok(OwnerUsageReading::default());
        };
        let query = |scan_id: &str| EntryQuery {
            include_owner_totals: true,
            ..largest(scan_id, under(home), 1)
        };
        let Some((covering, page)) = self.first_held(home, query, cancel)? else {
            return Ok(OwnerUsageReading::default());
        };
        let owners = page.owner_totals.unwrap_or_default();
        Ok(OwnerUsageReading {
            truncated: owners.len() > limit || owners.len() >= OWNER_TOTALS_CAP,
            owners: owners
                .into_iter()
                .take(limit)
                .map(|total| OwnerUsage {
                    owner_id: total.owner_id,
                    entries: total.entries,
                    allocated_bytes: total.allocated_bytes,
                    apparent_bytes: total.apparent_bytes,
                })
                .collect(),
            searched: true,
            complete: covering.complete,
        })
    }
}

fn covering_scans(stored: &[SnapshotSummary], wanted: &RawPath) -> Vec<Covering> {
    let mut covering: Vec<&SnapshotSummary> = stored
        .iter()
        .filter(|snapshot| {
            scan_reaches(
                &snapshot.scope.roots,
                &snapshot.scope.excludes,
                &snapshot.completeness.excluded_mounts,
                wanted,
            )
        })
        .collect();
    covering.sort_by_key(|snapshot| was_cancelled(snapshot));
    covering
        .into_iter()
        .map(|snapshot| Covering {
            scan_id: snapshot.scan_id.clone(),
            complete: complete_at(snapshot, wanted),
        })
        .collect()
}

fn was_cancelled(snapshot: &SnapshotSummary) -> bool {
    let mut warnings = snapshot.completeness.warnings.iter();
    warnings.any(|warning| warning.code == "cancelled")
}

fn complete_at(snapshot: &SnapshotSummary, wanted: &RawPath) -> bool {
    let completeness = &snapshot.completeness;
    completeness.complete
        || !may_have_missed(&completeness.warnings, |missed| {
            is_within(wanted.bytes(), missed.bytes()) || is_within(missed.bytes(), wanted.bytes())
        })
}

fn may_have_missed(warnings: &[Warning], here: impl Fn(&RawPath) -> bool) -> bool {
    let mut misses = warnings
        .iter()
        .filter(|warning| !POLICY_WARNINGS.contains(&warning.code.as_str()))
        .peekable();
    misses.peek().is_none()
        || misses
            .any(|warning| warning.code == WARNED_ONCE || warning.path.as_ref().is_none_or(&here))
}

fn under(path: &RawPath) -> EntryFilter {
    EntryFilter {
        under_path: Some(path.clone()),
        ..EntryFilter::default()
    }
}

fn largest(scan_id: &str, filter: EntryFilter, limit: usize) -> EntryQuery {
    EntryQuery {
        scan_id: scan_id.to_owned(),
        filter,
        sort: EntrySort::Allocated,
        order: SortOrder::Descending,
        limit: limit.clamp(1, MAX_PAGE),
        cursor: None,
        include_type_totals: false,
        include_owner_totals: false,
    }
}

fn unmeasured(path: &RawPath, reason: &str) -> FootprintMeasurement {
    FootprintMeasurement {
        path: path.clone(),
        bytes: None,
        basis: SizeBasis::Unknown,
        explanation: reason.to_owned(),
        partial: false,
    }
}

fn nothing_measured(paths: &[RawPath], reason: &str, message: String) -> FootprintReading {
    FootprintReading {
        measurements: paths.iter().map(|path| unmeasured(path, reason)).collect(),
        warnings: vec![Warning::new("measurement-unavailable", message)],
        complete: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::models::{
        Capability, CapabilityStatus, IndexedEntry, ScanCompleteness,
    };
    use disktop_core::ports::scan::{OwnerTotal, ScanTotals};
    use disktop_core::ports::snapshots::{RetentionLimits, SnapshotScope};
    use std::sync::Mutex;

    type Answer = Box<dyn Fn(&EntryQuery) -> Result<EntryPage> + Send + Sync>;

    struct Engine {
        accounting: Accounting,
        completeness: ScanCompleteness,
        unavailable: bool,
        answer: Answer,
        requests: Mutex<Vec<ScanRequest>>,
        queries: Mutex<Vec<EntryQuery>>,
    }

    impl Engine {
        fn answering(
            answer: impl Fn(&EntryQuery) -> Result<EntryPage> + Send + Sync + 'static,
        ) -> Self {
            Self {
                accounting: Accounting::Allocated,
                completeness: ScanCompleteness {
                    complete: true,
                    ..ScanCompleteness::default()
                },
                unavailable: false,
                answer: Box::new(answer),
                requests: Mutex::default(),
                queries: Mutex::default(),
            }
        }

        fn holding(rows: Vec<IndexedEntry>) -> Self {
            Self::answering(move |query| {
                let wanted = query.filter.at_path.as_ref().unwrap();
                let found = rows.iter().filter(|row| row.path == *wanted);
                Ok(page(found.cloned().collect(), false))
            })
        }

        fn asked(&self) -> Vec<String> {
            let queries = self.queries.lock().unwrap();
            queries.iter().map(|query| query.scan_id.clone()).collect()
        }
    }

    impl ScanPort for Engine {
        fn run(
            &self,
            request: &ScanRequest,
            on_event: &mut dyn FnMut(ScanEvent),
            _cancel: &CancelToken,
        ) -> Result<()> {
            self.requests.lock().unwrap().push(request.clone());
            if self.unavailable {
                return Err(Error::CapabilityUnavailable(Capability {
                    status: CapabilityStatus::MissingTool,
                    explanation: "The helper binary is missing.".into(),
                }));
            }
            on_event(ScanEvent::Complete {
                scan_id: "measured".into(),
                accounting: self.accounting,
                roots: request.roots.clone(),
                completeness: self.completeness.clone(),
                totals: ScanTotals::default(),
                filesystems: vec!["1".into()],
            });
            Ok(())
        }
    }

    impl FileIndexPort for Engine {
        fn query(&self, query: &EntryQuery, _cancel: &CancelToken) -> Result<EntryPage> {
            self.queries.lock().unwrap().push(query.clone());
            (self.answer)(query)
        }
    }

    struct Stored(Vec<SnapshotSummary>);

    impl SnapshotStore for Stored {
        fn save(&self, _: &SnapshotSummary) -> Result<()> {
            unreachable!()
        }
        fn list(&self) -> Result<Vec<SnapshotSummary>> {
            Ok(self.0.clone())
        }
        fn get(&self, _: &str) -> Result<Option<SnapshotSummary>> {
            unreachable!()
        }
        fn prune(&self, _: &RetentionLimits) -> Result<usize> {
            unreachable!()
        }
    }

    fn at(path: &str) -> RawPath {
        RawPath::from_utf8(path)
    }

    fn directory(path: &str, allocated: u64) -> IndexedEntry {
        IndexedEntry {
            id: "1".into(),
            parent_id: None,
            path: at(path),
            kind: EntryKind::Directory,
            device: 1,
            inode: 10,
            mount_id: "29".into(),
            link_count: 2,
            apparent_bytes: allocated - 1,
            allocated_bytes: allocated,
            owner_id: 1000,
            modified_nanoseconds: 0,
            shared: false,
            child_entries: None,
            not_entered: None,
            broken: None,
        }
    }

    fn page(entries: Vec<IndexedEntry>, more: bool) -> EntryPage {
        EntryPage {
            entries,
            next_cursor: more.then(|| "more".into()),
            ..EntryPage::default()
        }
    }

    fn scan(id: &str, root: &str) -> SnapshotSummary {
        SnapshotSummary {
            version: 1,
            id: id.into(),
            scan_id: id.into(),
            scanned_at: "2026-09-30T08:00:00.000Z".into(),
            scope: SnapshotScope {
                roots: vec![at(root)],
                excludes: Vec::new(),
                accounting: Accounting::Allocated,
                cross_filesystems: false,
                max_depth: None,
                filesystems: Vec::new(),
                same_filesystem_mounts: None,
                administrator: false,
            },
            totals: ScanTotals::default(),
            completeness: ScanCompleteness {
                complete: true,
                ..ScanCompleteness::default()
            },
            directories: Vec::new(),
        }
    }

    fn partial(mut snapshot: SnapshotSummary, code: &str, path: Option<&str>) -> SnapshotSummary {
        snapshot.completeness.complete = false;
        snapshot.completeness.warnings.push(Warning {
            path: path.map(at),
            ..Warning::new(code, "missed")
        });
        snapshot
    }

    fn footprint(engine: &Arc<Engine>, stored: Vec<SnapshotSummary>) -> IndexFootprint {
        IndexFootprint::new(IndexFootprintOptions {
            measurement: engine.clone(),
            index: engine.clone(),
            snapshots: Arc::new(Stored(stored)),
            home: Some(at("/h")),
            accounting: Accounting::Allocated,
            cross_filesystems: false,
            excludes: Vec::new(),
        })
    }

    fn measure(engine: Engine, paths: &[&str]) -> (Arc<Engine>, FootprintReading) {
        let engine = Arc::new(engine);
        let paths: Vec<RawPath> = paths.iter().map(|path| at(path)).collect();
        let reading = footprint(&engine, Vec::new())
            .measure(&paths, &CancelToken::new())
            .unwrap();
        (engine, reading)
    }

    fn sizes(reading: &FootprintReading) -> Vec<(Option<u64>, SizeBasis)> {
        let measurements = reading.measurements.iter();
        measurements
            .map(|found| (found.bytes, found.basis))
            .collect()
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn one_scan_measures_every_path_and_an_absent_row_is_unknown() {
        let engine = Engine::holding(vec![directory("/h/a", 4096), directory("/h/b", 16)]);
        let (engine, reading) = measure(engine, &["/h/a", "/h/b", "/h/c"]);
        assert_eq!(engine.requests.lock().unwrap().len(), 1);
        assert_eq!(engine.requests.lock().unwrap()[0].roots.len(), 3);
        assert!(!engine.requests.lock().unwrap()[0].admin);
        assert_eq!(
            sizes(&reading),
            [
                (Some(4096), SizeBasis::MeasuredAllocated),
                (Some(16), SizeBasis::MeasuredAllocated),
                (None, SizeBasis::Unknown),
            ]
        );
        assert!(reading.measurements[2].explanation.contains("index"));
        assert!(reading.complete);
        let queries = engine.queries.lock().unwrap();
        assert!(
            queries
                .iter()
                .all(|query| query.limit == 1 && query.scan_id == "measured")
        );
    }

    #[test]
    fn a_row_for_another_path_is_not_this_path_s_size() {
        let engine = Engine::answering(|_| Ok(page(vec![directory("/h/other", 999)], false)));
        assert_eq!(
            sizes(&measure(engine, &["/h/a"]).1),
            [(None, SizeBasis::Unknown)]
        );
    }

    #[test]
    fn apparent_accounting_is_reported_as_what_it_is() {
        let mut engine = Engine::holding(vec![directory("/h/a", 4096)]);
        engine.accounting = Accounting::Apparent;
        let (_, reading) = measure(engine, &["/h/a"]);
        assert_eq!(sizes(&reading), [(Some(4095), SizeBasis::MeasuredApparent)]);
    }

    #[test]
    fn an_engine_that_cannot_start_leaves_every_size_unknown_and_says_so_once() {
        let mut engine = Engine::holding(Vec::new());
        engine.unavailable = true;
        let (_, reading) = measure(engine, &["/h/a", "/h/b"]);
        assert_eq!(sizes(&reading), [(None, SizeBasis::Unknown); 2]);
        assert_eq!(reading.warnings.len(), 1);
        assert_eq!(reading.warnings[0].code, "measurement-unavailable");
        assert!(
            reading.warnings[0]
                .message
                .contains("helper binary is missing")
        );
        assert!(!reading.complete);
    }

    #[test]
    fn measuring_nothing_starts_no_engine() {
        let (engine, reading) = measure(Engine::holding(Vec::new()), &[]);
        assert!(reading.complete && reading.measurements.is_empty());
        assert!(engine.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn a_size_over_something_unread_or_excluded_is_said_to_be_a_lower_bound() {
        let mut engine = Engine::holding(vec![
            directory("/h/a", 10),
            directory("/h/b", 20),
            directory("/h/c", 30),
        ]);
        engine.completeness = ScanCompleteness {
            complete: false,
            excluded_mounts: vec![at("/h/b/skipped")],
            warnings: vec![Warning {
                path: Some(at("/h/a/private")),
                ..Warning::new("inaccessible-directory", "One directory could not be read.")
            }],
            ..ScanCompleteness::default()
        };
        let (_, reading) = measure(engine, &["/h/a", "/h/b", "/h/c"]);
        assert!(!reading.complete);
        assert_eq!(reading.warnings[0].code, "inaccessible-directory");
        let bounded: Vec<bool> = reading
            .measurements
            .iter()
            .map(|found| found.explanation.ends_with(LOWER_BOUND))
            .collect();
        assert_eq!(bounded, [true, true, false]);
        assert_eq!(reading.measurements[0].bytes, Some(10));
    }

    #[test]
    fn a_measurement_that_left_something_out_is_never_complete() {
        let warned = |code: &str, path: Option<&str>| Warning {
            path: path.map(at),
            ..Warning::new(code, "missed")
        };
        for (complete, excluded, warning, partial) in [
            (true, vec![at("/h/a/skipped")], None, true),
            (true, vec![at("/h/other")], None, false),
            (
                false,
                vec![],
                Some(warned("warnings-truncated", None)),
                true,
            ),
            (
                false,
                vec![],
                Some(warned("depth-limit-reached", Some("/h/other"))),
                true,
            ),
            (
                true,
                vec![],
                Some(warned("snapshot-not-counted", None)),
                false,
            ),
        ] {
            let file = IndexedEntry {
                kind: EntryKind::File,
                ..directory("/h/file", 7)
            };
            let mut engine = Engine::holding(vec![directory("/h/a", 10), file]);
            engine.completeness = ScanCompleteness {
                complete,
                excluded_mounts: excluded,
                warnings: warning.into_iter().collect(),
                ..ScanCompleteness::default()
            };
            let (_, reading) = measure(engine, &["/h/a", "/h/file"]);
            let found: Vec<bool> = reading.measurements.iter().map(|one| one.partial).collect();
            assert_eq!(found, [partial, false], "{:?}", reading.warnings);
            assert_eq!(reading.complete, complete && !partial);
        }
    }

    #[test]
    fn a_warning_about_policy_says_nothing_about_what_was_missed() {
        for code in POLICY_WARNINGS {
            for (missed, complete) in [(Some("/var/changed"), true), (Some("/h/changed"), false)] {
                let mounted = (code != "snapshot-not-counted").then_some("/h/mnt");
                let stored = partial(scan("s", "/"), code, mounted);
                let stored = partial(stored, "changed-during-scan", missed);
                assert_eq!(covering_scans(&[stored], &at("/h"))[0].complete, complete);
            }
            let stored = partial(scan("s", "/"), code, None);
            assert!(!covering_scans(&[stored], &at("/h"))[0].complete);
        }
    }

    #[test]
    fn no_stored_scan_is_a_search_that_did_not_happen() {
        let engine = Arc::new(Engine::holding(Vec::new()));
        let search = footprint(&engine, vec![scan("elsewhere", "/var/log")]);
        let cancel = CancelToken::new();
        let found = search.directories_named(&names(&["target"]), 50, &cancel);
        assert_eq!(found.unwrap(), IndexSearch::default());
        assert!(engine.queries.lock().unwrap().is_empty());
    }

    #[test]
    fn the_newest_scan_that_reached_home_answers() {
        let mut refused = scan("root", "/");
        refused.completeness.excluded_mounts = vec![at("/h")];
        let mut excluded = scan("root-excluding", "/");
        excluded.scope.excludes = vec![at("/h")];
        let stored = vec![
            refused,
            excluded,
            partial(scan("stopped", "/h"), "cancelled", None),
            scan("newer", "/h"),
            scan("older", "/h"),
        ];
        let engine = Arc::new(Engine::answering(|_| {
            Ok(page(
                vec![directory("/h/p/target", 9), directory("/h/p/target-old", 8)],
                false,
            ))
        }));
        let found = footprint(&engine, stored)
            .directories_named(&names(&["target"]), 50, &CancelToken::new())
            .unwrap();
        assert_eq!(found.paths, [at("/h/p/target")]);
        assert!(found.searched && found.complete && !found.truncated);
        assert_eq!(engine.asked(), ["newer"]);
        let filter = engine.queries.lock().unwrap()[0].filter.clone();
        assert_eq!(filter.kinds, Some(vec![EntryKind::Directory]));
        assert_eq!(filter.under_path, Some(at("/h")));
    }

    #[test]
    fn a_pruned_scan_or_a_path_it_never_saw_falls_back_to_an_older_scan_or_no_search() {
        let stale = |query: &EntryQuery| {
            Err(Error::StaleScanIndex {
                scan_id: query.scan_id.clone(),
                message: "That scan is not in the index.".into(),
            })
        };
        let engine = Arc::new(Engine::answering(stale));
        let search = footprint(&engine, vec![scan("pruned", "/h")]);
        let cancel = CancelToken::new();
        let wanted = names(&["target"]);
        assert_eq!(
            search.directories_named(&wanted, 50, &cancel).unwrap(),
            IndexSearch::default()
        );
        assert_eq!(
            search.owner_totals(10, &cancel).unwrap(),
            OwnerUsageReading::default()
        );
        let entries = search.entries_under(
            &at("/h"),
            &EntryFilter::default(),
            EntrySort::Modified,
            10,
            &cancel,
        );
        assert_eq!(entries.unwrap(), IndexEntries::default());
        assert_eq!(engine.queries.lock().unwrap()[2].sort, EntrySort::Modified);

        let engine = Arc::new(Engine::answering(move |query| {
            match query.scan_id.as_str() {
                "held" => Ok(page(vec![directory("/h/target", 5)], false)),
                _ => stale(query),
            }
        }));
        let search = footprint(&engine, vec![scan("pruned", "/h"), scan("held", "/h")]);
        let found = search.directories_named(&wanted, 50, &cancel).unwrap();
        assert_eq!(found.paths, [at("/h/target")]);
        assert_eq!(engine.asked(), ["pruned", "held"]);
    }

    #[test]
    fn a_partial_scan_is_reported_as_one_only_when_it_missed_something_here() {
        for (code, missed, complete) in [
            ("inaccessible-directory", Some("/root"), true),
            ("inaccessible-directory", Some("/h/private"), false),
            ("nested-mount", Some("/"), false),
            ("warnings-truncated", None, false),
            ("cancelled", None, false),
            ("depth-limit-reached", Some("/elsewhere"), false),
        ] {
            let engine = Arc::new(Engine::answering(|_| Ok(page(Vec::new(), false))));
            let search = footprint(&engine, vec![partial(scan("s", "/"), code, missed)]);
            let cancel = CancelToken::new();
            let found = search
                .directories_named(&names(&["target"]), 50, &cancel)
                .unwrap();
            assert!(found.searched);
            assert_eq!(found.complete, complete, "{code} {missed:?}");
            let filter = EntryFilter::default();
            let entries = search
                .entries_under(&at("/h"), &filter, EntrySort::Allocated, 10, &cancel)
                .unwrap();
            assert_eq!(entries.complete, complete);
            assert_eq!(search.owner_totals(10, &cancel).unwrap().complete, complete);
        }
    }

    #[test]
    fn entries_are_paged_up_to_the_limit() {
        for (limit, count, truncated) in [(2500, 2500, true), (9000, 3000, false)] {
            let engine = Arc::new(Engine::answering(|query| {
                let read: usize = query.cursor.as_ref().map_or(0, |at| at.parse().unwrap());
                let end = (read + query.limit).min(3000);
                Ok(EntryPage {
                    entries: vec![directory("/h/d", 1); end - read],
                    next_cursor: (end < 3000).then(|| end.to_string()),
                    ..EntryPage::default()
                })
            }));
            let found = footprint(&engine, vec![scan("s", "/h")])
                .entries_under(
                    &at("/h"),
                    &EntryFilter::default(),
                    EntrySort::Allocated,
                    limit,
                    &CancelToken::new(),
                )
                .unwrap();
            assert_eq!((found.entries.len(), found.truncated), (count, truncated));
        }
    }

    #[test]
    fn each_name_has_its_own_budget() {
        let engine = Arc::new(Engine::answering(|query| {
            let name = query.filter.name_contains.clone().unwrap();
            let count = if name == "node_modules" { 200 } else { 1 };
            let rows = (0..count.min(query.limit))
                .map(|index| directory(&format!("/h/p{index}/{name}"), 1024))
                .collect();
            Ok(page(rows, count > query.limit))
        }));
        let found = footprint(&engine, vec![scan("s", "/h")])
            .directories_named(
                &names(&["node_modules", "target", "__pycache__"]),
                60,
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(found.paths.len(), 22);
        assert_eq!(
            found.paths[20..],
            [at("/h/p0/target"), at("/h/p0/__pycache__")]
        );
        assert!(found.truncated);
        let queries = engine.queries.lock().unwrap();
        assert!(queries.iter().all(|query| query.limit == 20));
    }

    #[test]
    fn owner_totals_are_cut_and_say_so() {
        let engine = Arc::new(Engine::answering(|_| {
            let owner = |owner_id| OwnerTotal {
                owner_id,
                entries: 1,
                allocated_bytes: 2,
                apparent_bytes: 3,
            };
            Ok(EntryPage {
                owner_totals: Some((0..3).map(owner).collect()),
                ..EntryPage::default()
            })
        }));
        let search = footprint(&engine, vec![scan("s", "/h")]);
        for (limit, kept, truncated) in [(2, 2, true), (3, 3, false)] {
            let found = search.owner_totals(limit, &CancelToken::new()).unwrap();
            assert_eq!((found.owners.len(), found.truncated), (kept, truncated));
        }
    }

    #[test]
    fn a_measurement_never_touches_the_index_a_persons_scans_live_in() {
        let measurement = Arc::new(Engine::holding(vec![directory("/h/a", 4096)]));
        let personal = Arc::new(Engine::holding(Vec::new()));
        let reading = IndexFootprint::new(IndexFootprintOptions {
            measurement: measurement.clone(),
            index: personal.clone(),
            snapshots: Arc::new(Stored(Vec::new())),
            home: None,
            accounting: Accounting::Allocated,
            cross_filesystems: false,
            excludes: Vec::new(),
        })
        .measure(&[at("/h/a")], &CancelToken::new())
        .unwrap();
        assert_eq!(reading.measurements[0].bytes, Some(4096));
        assert_eq!(measurement.asked(), ["measured"]);
        assert!(personal.asked().is_empty());
        assert!(personal.requests.lock().unwrap().is_empty());
    }
}
