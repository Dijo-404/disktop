use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use disktop_core::domain::models::{Bytes, RawPath};
use disktop_core::domain::paths::{is_within, scan_reaches};
use disktop_core::ports::duplicates::{DuplicatePort, DuplicateQuery, DuplicateReading};
use disktop_core::ports::scan::{
    EntryPage, EntryQuery, FileIndexPort, ScanEvent, ScanPort, ScanRequest,
};
use disktop_core::{CancelToken, Error, Result};
use serde_json::{Map, Value, json};

use crate::engine_client::{HelperEvent, NativeHelperClient, StartAdministrator, StartEngine};
use crate::engine_protocol::{
    parse_duplicate_result, parse_index_page, parse_progress, parse_scan_result,
};
use crate::inventory::mountinfo::{MountEntry, parse_mountinfo};
use crate::privilege::effective_user;

const FOREIGN_CURSOR: &str = "The page cursor is not one this index issued.";
const STOP_PATIENCE: Duration = Duration::from_secs(30);

pub struct NativeScannerOptions {
    pub index_directory: PathBuf,
    pub max_index_bytes: Option<Bytes>,
    pub keep_scans: Option<usize>,
    pub start: StartEngine,
    pub start_administrator: StartAdministrator,
}

pub struct NativeScanner {
    options: NativeScannerOptions,
    index_directory: String,
}

impl NativeScanner {
    pub fn new(options: NativeScannerOptions) -> Self {
        let index_directory =
            RawPath::from_bytes(options.index_directory.as_os_str().as_encoded_bytes()).base64();
        Self {
            options,
            index_directory,
        }
    }
}

impl ScanPort for NativeScanner {
    fn run(
        &self,
        request: &ScanRequest,
        on_event: &mut dyn FnMut(ScanEvent),
        cancel: &CancelToken,
    ) -> Result<()> {
        let mut arguments = Map::new();
        arguments.insert("roots".into(), paths(&request.roots));
        arguments.insert("crossFilesystems".into(), request.cross_filesystems.into());
        arguments.insert("excludes".into(), paths(&request.excludes));
        arguments.insert("accounting".into(), request.accounting.as_str().into());
        arguments.insert("indexDirectory".into(), self.index_directory.clone().into());
        if request.admin && effective_user() == 0 {
            arguments.insert("administrator".into(), true.into());
        }
        for (name, limit) in [
            ("throttleBytesPerSecond", request.throttle_bytes_per_second),
            ("maxDepth", request.max_depth),
            ("maxIndexBytes", self.options.max_index_bytes),
            (
                "keepScans",
                self.options.keep_scans.map(|count| count as u64),
            ),
        ] {
            insert(&mut arguments, name, limit.map(|limit| limit.to_string()));
        }

        let mut client = if request.admin {
            (self.options.start_administrator)(cancel)?
        } else {
            (self.options.start)()?
        };
        let event = client.read_only(
            "scan",
            arguments.into(),
            STOP_PATIENCE,
            &mut |event| {
                if event.kind() == "progress" {
                    on_event(parse_progress(event.field("progress"))?);
                }
                Ok(())
            },
            cancel,
        )?;
        refuse_error(&event, &client, None)?;
        let mut finished = parse_scan_result(event.field("result"))?;
        name_filesystems(&mut finished, request);
        on_event(finished);
        Ok(())
    }
}

impl FileIndexPort for NativeScanner {
    fn query(&self, query: &EntryQuery, cancel: &CancelToken) -> Result<EntryPage> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mut arguments = json!({
            "scanId": query.scan_id,
            "indexDirectory": self.index_directory,
            "filter": filter_arguments(query),
            "sort": query.sort.as_str(),
            "order": query.order.as_str(),
            "limit": query.limit.max(1).to_string(),
            "includeTypeTotals": query.include_type_totals,
            "includeOwnerTotals": query.include_owner_totals,
        });
        if let Some(cursor) = &query.cursor {
            arguments["cursor"] = cursor.clone().into();
        }
        let mut client = (self.options.start)()?;
        // The engine answers a page on the thread that reads requests, so it cannot hear a cancel.
        let event = client.read_only(
            "query-index",
            arguments,
            Duration::ZERO,
            &mut |_| Ok(()),
            cancel,
        )?;
        refuse_error(&event, &client, Some(&query.scan_id))?;
        parse_index_page(event.field("result"))
    }
}

impl DuplicatePort for NativeScanner {
    fn groups(&self, query: &DuplicateQuery, cancel: &CancelToken) -> Result<DuplicateReading> {
        let mut arguments = json!({
            "scanId": query.scan_id,
            "indexDirectory": self.index_directory,
            "underPath": query.under_path.base64(),
            "minimumBytes": query.minimum_bytes.to_string(),
        });
        for (name, limit) in [
            ("maximumGroups", query.maximum_groups),
            ("maximumFilesPerGroup", query.maximum_files_per_group),
        ] {
            if let Some(limit) = limit {
                arguments[name] = limit.into();
            }
        }
        let mut client = (self.options.start)()?;
        let event = client.read_only(
            "hash-candidates",
            arguments,
            STOP_PATIENCE,
            &mut |_| Ok(()),
            cancel,
        )?;
        refuse_error(&event, &client, Some(&query.scan_id))?;
        parse_duplicate_result(event.field("result"))
    }
}

fn name_filesystems(finished: &mut ScanEvent, request: &ScanRequest) {
    let ScanEvent::Complete {
        roots,
        completeness,
        filesystems,
        ..
    } = finished
    else {
        return;
    };
    let mounts = parse_mountinfo(&fs::read("/proc/self/mountinfo").unwrap_or_default()).mounts;
    let entered = |mount: &RawPath| {
        request.cross_filesystems
            && scan_reaches(
                roots,
                &request.excludes,
                &completeness.excluded_mounts,
                mount,
            )
    };
    if let Some(names) = lasting_names(&mounts, roots, entered, &filesystem_uuids()) {
        *filesystems = names.into_iter().collect();
    }
}

fn lasting_names(
    mounts: &[MountEntry],
    roots: &[RawPath],
    entered: impl Fn(&RawPath) -> bool,
    uuids: &BTreeMap<PathBuf, String>,
) -> Option<BTreeSet<String>> {
    let name = |mount: &MountEntry| {
        let source = mount.source.as_path();
        let device = fs::canonicalize(source).unwrap_or_else(|_| source.to_owned());
        Some(format!("{}:{}", mount.filesystem_type, uuids.get(&device)?))
    };
    let mut names = roots
        .iter()
        .map(|root| {
            let holding = mounts
                .iter()
                .filter(|mount| is_within(mount.mount_point.bytes(), root.bytes()))
                .max_by_key(|mount| mount.mount_point.bytes().len())?;
            name(holding)
        })
        .collect::<Option<BTreeSet<_>>>()?;
    let below = mounts.iter().filter(|mount| entered(&mount.mount_point));
    names.extend(below.filter_map(name));
    Some(names)
}

fn filesystem_uuids() -> BTreeMap<PathBuf, String> {
    let links = fs::read_dir("/dev/disk/by-uuid").into_iter().flatten();
    links
        .flatten()
        .filter_map(|link| {
            Some((
                fs::canonicalize(link.path()).ok()?,
                link.file_name().into_string().ok()?,
            ))
        })
        .collect()
}

fn refuse_error(
    event: &HelperEvent,
    client: &NativeHelperClient,
    scan_id: Option<&str>,
) -> Result<()> {
    let Some(failure) = event.failure() else {
        return Ok(());
    };
    if let Some(error) = client.missing_capability(&failure) {
        return Err(error);
    }
    if failure.message.ends_with(FOREIGN_CURSOR) {
        return Err(Error::Invalid(
            "That cursor belongs to an earlier scan or another listing. Start the listing again without it."
                .into(),
        ));
    }
    let unheld = failure.code == "unknown-request"
        || failure.code == "invalid-arguments"
            && failure
                .message
                .starts_with("That path is not in this scan.");
    Err(match scan_id {
        Some(scan_id) if unheld => Error::StaleScanIndex {
            scan_id: scan_id.to_owned(),
            message: failure.message,
        },
        _ => Error::Internal(client.explain(&failure.message)),
    })
}

fn filter_arguments(query: &EntryQuery) -> Value {
    let filter = &query.filter;
    let path = |path: &Option<RawPath>| path.as_ref().map(RawPath::base64);
    let number = |number: Option<u64>| number.map(|number| number.to_string());
    let mut arguments = Map::new();
    insert(&mut arguments, "underPath", path(&filter.under_path));
    insert(&mut arguments, "atPath", path(&filter.at_path));
    insert(&mut arguments, "parentId", filter.parent_id.clone());
    insert(&mut arguments, "nameContains", filter.name_contains.clone());
    insert(&mut arguments, "extension", filter.extension.clone());
    insert(
        &mut arguments,
        "minAllocatedBytes",
        number(filter.min_allocated_bytes),
    );
    insert(
        &mut arguments,
        "maxAllocatedBytes",
        number(filter.max_allocated_bytes),
    );
    insert(
        &mut arguments,
        "modifiedBeforeNanoseconds",
        filter
            .modified_before_nanoseconds
            .map(|time| time.to_string()),
    );
    insert(&mut arguments, "ownerId", number(filter.owner_id));
    insert(
        &mut arguments,
        "kinds",
        filter
            .kinds
            .as_ref()
            .map(|kinds| kinds.iter().map(|kind| kind.as_str()).collect::<Vec<_>>()),
    );
    insert(
        &mut arguments,
        "maxChildEntries",
        number(filter.max_child_entries),
    );
    insert(&mut arguments, "broken", filter.broken);
    insert(&mut arguments, "unentered", filter.unentered);
    arguments.into()
}

fn insert(arguments: &mut Map<String, Value>, name: &str, value: Option<impl Into<Value>>) {
    if let Some(value) = value {
        arguments.insert(name.into(), value.into());
    }
}

fn paths(paths: &[RawPath]) -> Value {
    paths.iter().map(RawPath::base64).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine_client::testing::{complete, error, scripted};
    use disktop_core::domain::models::{CapabilityStatus, EntryKind};
    use disktop_core::ports::scan::{Accounting, EntryFilter, EntrySort, SortOrder};
    use std::sync::{Arc, Mutex};

    type Sent = Arc<Mutex<Vec<(String, Value)>>>;

    fn scanner(
        answer: impl Fn(&str) -> Vec<Value> + Send + Sync + 'static,
    ) -> (NativeScanner, Sent) {
        let sent = Sent::default();
        let recorded = Arc::clone(&sent);
        let start = scripted(move |operation, arguments| {
            recorded
                .lock()
                .unwrap()
                .push((operation.to_owned(), arguments.clone()));
            answer(operation)
        });
        let refused = |_: &CancelToken| {
            Err(Error::CapabilityUnavailable(
                disktop_core::domain::models::Capability {
                    status: CapabilityStatus::PermissionDenied,
                    explanation: "no sudo".into(),
                },
            ))
        };
        let options = NativeScannerOptions {
            index_directory: "/h/.cache/disktop".into(),
            max_index_bytes: Some(1024),
            keep_scans: Some(3),
            start,
            start_administrator: Arc::new(refused),
        };
        (NativeScanner::new(options), sent)
    }

    fn query(filter: EntryFilter) -> EntryQuery {
        EntryQuery {
            scan_id: "scan-1790000000".into(),
            filter,
            sort: EntrySort::Allocated,
            order: SortOrder::Descending,
            limit: 0,
            cursor: Some("c".into()),
            include_type_totals: true,
            include_owner_totals: false,
        }
    }

    fn duplicates() -> DuplicateQuery {
        DuplicateQuery {
            scan_id: "scan-1790000000".into(),
            under_path: RawPath::from_utf8("/h"),
            minimum_bytes: 1,
            maximum_groups: Some(5),
            maximum_files_per_group: None,
        }
    }

    fn request(admin: bool) -> ScanRequest {
        ScanRequest {
            roots: vec![RawPath::from_utf8("/h")],
            cross_filesystems: false,
            excludes: Vec::new(),
            accounting: Accounting::Allocated,
            throttle_bytes_per_second: None,
            max_depth: Some(2),
            admin,
        }
    }

    #[test]
    fn a_scan_that_no_longer_answers_for_a_path_is_a_stale_index() {
        for (code, message) in [
            (
                "unknown-request",
                "That scan is not in the index. It may have been pruned; run a new scan.",
            ),
            (
                "invalid-arguments",
                "That path is not in this scan. Scan it before exploring it.",
            ),
        ] {
            let (scanner, _) = scanner(move |_| error(code, message));
            let expected = Error::StaleScanIndex {
                scan_id: "scan-1790000000".into(),
                message: message.into(),
            };
            let cancel = CancelToken::new();
            assert_eq!(
                scanner.query(&query(EntryFilter::default()), &cancel),
                Err(expected.clone())
            );
            assert_eq!(scanner.groups(&duplicates(), &cancel), Err(expected));
        }
    }

    #[test]
    fn a_cursor_from_another_scan_is_bad_input() {
        let (scanner, _) = scanner(|_| {
            error(
                "invalid-arguments",
                "The index query failed: The page cursor is not one this index issued.",
            )
        });
        let refused = scanner.query(&query(EntryFilter::default()), &CancelToken::new());
        assert!(matches!(refused, Err(Error::Invalid(message)) if message.contains("cursor")));
    }

    #[test]
    fn other_refusals_keep_their_meaning() {
        for (code, status) in [
            (
                "permission-denied",
                Some(CapabilityStatus::PermissionDenied),
            ),
            (
                "unsupported-kernel",
                Some(CapabilityStatus::UnsupportedKernel),
            ),
            (
                "unsupported-filesystem",
                Some(CapabilityStatus::UnsupportedFilesystem),
            ),
            ("invalid-arguments", None),
            ("internal-error", None),
        ] {
            let (scanner, _) = scanner(move |_| error(code, "No."));
            match (
                scanner.query(&query(EntryFilter::default()), &CancelToken::new()),
                status,
            ) {
                (Err(Error::CapabilityUnavailable(found)), Some(status)) => {
                    assert_eq!((found.status, found.explanation.as_str()), (status, "No."));
                }
                (Err(Error::Internal(message)), None) => assert_eq!(message, "No."),
                (other, _) => panic!("{code}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_query_sends_bytes_and_only_the_filters_it_was_given() {
        let (scanner, sent) = scanner(|_| complete(json!({ "scanId": "s", "entries": [] })));
        let at = RawPath::from_bytes(b"/h/\xff".to_vec());
        let filter = EntryFilter {
            at_path: Some(at.clone()),
            kinds: Some(vec![EntryKind::File, EntryKind::Symlink]),
            broken: Some(false),
            max_child_entries: Some(0),
            ..EntryFilter::default()
        };
        scanner.query(&query(filter), &CancelToken::new()).unwrap();
        let sent = sent.lock().unwrap();
        assert_eq!(sent[0].0, "query-index");
        assert_eq!(
            sent[0].1,
            json!({
                "scanId": "scan-1790000000",
                "indexDirectory": RawPath::from_utf8("/h/.cache/disktop").base64(),
                "filter": {
                    "atPath": at.base64(), "kinds": ["file", "symlink"], "maxChildEntries": "0", "broken": false,
                },
                "sort": "allocated", "order": "descending", "limit": "1", "cursor": "c",
                "includeTypeTotals": true, "includeOwnerTotals": false,
            })
        );
    }

    #[test]
    fn a_cancelled_query_starts_nothing() {
        let (scanner, sent) = scanner(|_| Vec::new());
        let cancel = CancelToken::new();
        cancel.cancel();
        assert_eq!(
            scanner.query(&query(EntryFilter::default()), &cancel),
            Err(Error::Cancelled)
        );
        assert!(sent.lock().unwrap().is_empty());
    }

    #[test]
    fn a_blocked_query_ends_when_it_is_cancelled() {
        let (scanner, sent) = scanner(|_| Vec::new());
        let cancel = CancelToken::new();
        let outcome = std::thread::scope(|scope| {
            scope.spawn(|| {
                while sent.lock().unwrap().is_empty() {
                    std::thread::yield_now();
                }
                cancel.cancel();
            });
            scanner.query(&query(EntryFilter::default()), &cancel)
        });
        assert_eq!(outcome, Err(Error::Cancelled));
    }

    #[test]
    fn a_scan_reports_progress_and_then_its_result() {
        let (scanner, sent) = scanner(|_| {
            vec![
                json!({ "event": "accepted" }),
                json!({ "event": "progress", "progress": { "scannedEntries": "4" } }),
                json!({ "event": "complete", "result": {
                    "scanId": "scan-2", "complete": true, "roots": ["L2g="], "accounting": "allocated",
                    "scannedEntries": "5", "inaccessibleDirectories": "0", "allocatedBytes": "1",
                    "apparentBytes": "1", "sharedBytes": "0", "excludedMounts": [], "warnings": [],
                    "filesystems": ["1"],
                } }),
            ]
        });
        let mut events = Vec::new();
        let run = scanner.run(
            &request(false),
            &mut |event| events.push(event),
            &CancelToken::new(),
        );
        run.unwrap();
        assert!(matches!(
            events[0],
            ScanEvent::Progress {
                scanned_entries: 4,
                ..
            }
        ));
        assert!(matches!(&events[1], ScanEvent::Complete { scan_id, .. } if scan_id == "scan-2"));
        assert_eq!(events.len(), 2);
        let arguments = sent.lock().unwrap()[0].1.clone();
        assert_eq!(arguments["roots"], json!(["L2g="]));
        assert_eq!(arguments["maxDepth"], "2");
        assert_eq!(arguments["maxIndexBytes"], "1024");
        assert_eq!(arguments["keepScans"], "3");
        assert_eq!(arguments.get("throttleBytesPerSecond"), None);
    }

    #[test]
    fn a_scan_names_the_filesystems_it_read_by_their_uuid() {
        let mounts = parse_mountinfo(
            b"30 1 0:28 /@ / rw - btrfs /dev/vault rw
49 30 0:28 /@home /home rw - btrfs /dev/vault rw
54 30 0:49 / /tmp rw - tmpfs tmpfs rw
60 30 8:17 / /media/stick rw - vfat /dev/stick rw",
        )
        .mounts;
        let uuids = BTreeMap::from([
            (PathBuf::from("/dev/vault"), "7461".to_owned()),
            (PathBuf::from("/dev/stick"), "4A8C-0C41".to_owned()),
        ]);
        for (roots, crossing, expected) in [
            (&["/home/me", "/"][..], false, Some(&["btrfs:7461"][..])),
            (&["/media/stick"], false, Some(&["vfat:4A8C-0C41"])),
            (&["/"], true, Some(&["btrfs:7461", "vfat:4A8C-0C41"])),
            (&["/tmp"], false, None),
            (&["/", "/tmp"], false, None),
        ] {
            let paths: Vec<_> = roots.iter().map(|root| RawPath::from_utf8(root)).collect();
            assert_eq!(
                lasting_names(&mounts, &paths, |_| crossing, &uuids),
                expected.map(|names| names.iter().map(|name| (*name).into()).collect()),
                "{roots:?}"
            );
        }
    }

    #[test]
    fn only_an_engine_started_as_root_is_told_that_the_scan_is_an_administrators() {
        let (mut scanner, sent) = scanner(|_| error("internal-error", "stop here"));
        let start = scanner.options.start.clone();
        scanner.options.start_administrator = Arc::new(move |_| start());
        for admin in [false, true] {
            let _ = scanner.run(&request(admin), &mut |_| {}, &CancelToken::new());
            let told = sent.lock().unwrap().pop().unwrap().1["administrator"] == true;
            assert_eq!(told, admin && effective_user() == 0);
        }
    }

    #[test]
    fn an_administrator_scan_never_falls_back_by_itself() {
        let (scanner, sent) = scanner(|_| Vec::new());
        let run = scanner.run(&request(true), &mut |_| {}, &CancelToken::new());
        assert!(
            matches!(run, Err(Error::CapabilityUnavailable(found)) if found.explanation == "no sudo")
        );
        assert!(sent.lock().unwrap().is_empty());
    }

    #[test]
    fn a_duplicate_search_sends_only_the_limits_it_was_given() {
        let (scanner, sent) = scanner(|_| {
            complete(json!({
                "groups": [], "complete": true, "warnings": [], "candidatesRead": "7", "filesHashed": "3",
            }))
        });
        let reading = scanner.groups(&duplicates(), &CancelToken::new()).unwrap();
        assert_eq!((reading.candidates_read, reading.files_hashed), (7, 3));
        let sent = sent.lock().unwrap();
        assert_eq!(sent[0].0, "hash-candidates");
        assert_eq!(sent[0].1["maximumGroups"], 5);
        assert_eq!(sent[0].1.get("maximumFilesPerGroup"), None);
    }
}
