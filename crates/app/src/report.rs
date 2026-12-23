use std::sync::Arc;

use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::models::{EntryKind, IndexedEntry, RawPath, Warning};
use disktop_core::domain::paths::scan_reaches;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::reports::{ReportFilePort, ReportTargetCheck, ReportWriteOutcome};
use disktop_core::ports::scan::{EntryFilter, EntrySort, SortOrder, TypeTotal};
use disktop_core::ports::snapshots::SnapshotSummary;
use disktop_core::{CancelToken, Error, Result};

use crate::dashboard::{DashboardService, InventoryView};
use crate::explore::{ExploreOutcome, ExplorePage, ExploreRequest, ExploreService};
use crate::footprint::{FootprintRequest, FootprintService, FootprintSummary};
use crate::snapshots::SnapshotService;

pub const DEFAULT_REPORT_ENTRIES: usize = 50;
pub const MAX_REPORT_ENTRIES: usize = 1000;

disktop_core::string_enum!(ReportSectionName {
    Capacity => "capacity",
    Scan => "scan",
    Findings => "findings",
});

#[derive(Clone, Debug, PartialEq)]
pub enum Section<T> {
    Included(T),
    Omitted { reason: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct LargestEntries {
    pub limit: usize,
    pub entries: Vec<IndexedEntry>,
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScanSection {
    pub complete: bool,
    pub warnings: Vec<Warning>,
    pub subject: RawPath,
    pub snapshot: SnapshotSummary,
    pub largest: Option<LargestEntries>,
    pub children: Option<LargestEntries>,
    pub largest_files: Option<LargestEntries>,
    pub type_totals: Option<Vec<TypeTotal>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FindingsSection {
    pub complete: bool,
    pub warnings: Vec<Warning>,
    pub summary: FootprintSummary,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub generated_at: Timestamp,
    pub version: String,
    pub complete: bool,
    pub capacity: InventoryView,
    pub scan: Section<ScanSection>,
    pub findings: Section<FindingsSection>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReportRequest {
    pub subject: Option<RawPath>,
    pub limit: usize,
    pub findings: bool,
    pub generated_at: Timestamp,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReportOutcome {
    Report(Box<Report>),
    Refused(OperationFailure),
}

pub struct ReportDependencies {
    pub dashboard: Arc<DashboardService>,
    pub snapshots: Arc<SnapshotService>,
    pub explore: Arc<ExploreService>,
    pub footprint: Arc<FootprintService>,
    pub files: Arc<dyn ReportFilePort>,
    pub effective_user_id: u32,
}

pub struct ReportService(ReportDependencies);

pub fn included_sections(report: &Report) -> Vec<ReportSectionName> {
    let mut sections = vec![ReportSectionName::Capacity];
    if matches!(report.scan, Section::Included(_)) {
        sections.push(ReportSectionName::Scan);
    }
    if matches!(report.findings, Section::Included(_)) {
        sections.push(ReportSectionName::Findings);
    }
    sections
}

pub fn report_warnings(report: &Report) -> Vec<Warning> {
    let mut warnings = report.capacity.warnings.clone();
    if let Section::Included(scan) = &report.scan {
        warnings.extend_from_slice(&scan.warnings);
    }
    if let Section::Included(findings) = &report.findings {
        warnings.extend_from_slice(&findings.warnings);
    }
    warnings
}

impl ReportService {
    pub fn new(dependencies: ReportDependencies) -> Self {
        Self(dependencies)
    }

    pub fn gather(&self, request: &ReportRequest, cancel: &CancelToken) -> Result<ReportOutcome> {
        let outcome = self.gather_sections(request, cancel);
        if cancel.is_cancelled() || matches!(outcome, Err(Error::Cancelled)) {
            return Ok(refuse(
                OperationFailureCode::Cancelled,
                "The report was interrupted, so nothing was written.",
            ));
        }
        outcome
    }

    pub fn check(&self, target: &RawPath) -> ReportTargetCheck {
        match self.root_refusal() {
            Some(failure) => ReportTargetCheck::Refused(failure),
            None => self.0.files.check(target),
        }
    }

    pub fn publish(&self, target: &RawPath, content: &[u8]) -> ReportWriteOutcome {
        match self.root_refusal() {
            Some(failure) => ReportWriteOutcome::Refused(failure),
            None => self.0.files.create_exclusive(target, content),
        }
    }

    fn root_refusal(&self) -> Option<OperationFailure> {
        (self.0.effective_user_id == 0).then(|| {
            OperationFailure::new(
                OperationFailureCode::PermissionDenied,
                "Run as root, Disktop writes no file itself. Leave out --output and redirect standard output instead, for example 'disktop report --format html > report.html'.",
            )
        })
    }

    fn gather_sections(
        &self,
        request: &ReportRequest,
        cancel: &CancelToken,
    ) -> Result<ReportOutcome> {
        if !(1..=MAX_REPORT_ENTRIES).contains(&request.limit) {
            return Ok(refuse(
                OperationFailureCode::InvalidInput,
                format!("A report lists from 1 to {MAX_REPORT_ENTRIES} entries."),
            ));
        }
        let capacity = self.0.dashboard.inventory()?;

        let scan = match &request.subject {
            None => Section::Omitted {
                reason: "No --path was given, so no scan is included. Add --path PATH to include the newest stored scan that covers it.".into(),
            },
            Some(subject) => {
                let Some(snapshot) = self.newest_covering(subject)? else {
                    let shown = subject.display();
                    return Ok(refuse(
                        OperationFailureCode::InvalidInput,
                        format!("No stored scan covers {shown}. Run 'disktop scan {shown}' first, or leave out --path."),
                    ));
                };
                Section::Included(self.scan_section(subject, snapshot, request.limit, cancel)?)
            }
        };

        let findings = if request.findings {
            let request = FootprintRequest {
                categories: None,
                measure_sizes: true,
            };
            let summary = self.0.footprint.discover(&request, cancel)?;
            Section::Included(FindingsSection {
                complete: summary.complete,
                warnings: summary.warnings.clone(),
                summary,
            })
        } else {
            Section::Omitted {
                reason: "Detectors were not run. Add --findings to include what they found.".into(),
            }
        };

        let complete = capacity.complete
            && !matches!(&scan, Section::Included(scan) if !scan.complete)
            && !matches!(&findings, Section::Included(findings) if !findings.complete);
        Ok(ReportOutcome::Report(Box::new(Report {
            generated_at: request.generated_at,
            version: request.version.clone(),
            complete,
            capacity,
            scan,
            findings,
        })))
    }

    fn newest_covering(&self, subject: &RawPath) -> Result<Option<SnapshotSummary>> {
        Ok(self.0.snapshots.list()?.into_iter().find(|snapshot| {
            scan_reaches(
                &snapshot.scope.roots,
                &snapshot.scope.excludes,
                &snapshot.completeness.excluded_mounts,
                subject,
            )
        }))
    }

    fn scan_section(
        &self,
        subject: &RawPath,
        snapshot: SnapshotSummary,
        limit: usize,
        cancel: &CancelToken,
    ) -> Result<ScanSection> {
        let scan_id = snapshot.scan_id.clone();
        let mut section = ScanSection {
            complete: snapshot.completeness.complete,
            warnings: Vec::new(),
            subject: subject.clone(),
            largest: None,
            children: None,
            largest_files: None,
            type_totals: None,
            snapshot,
        };
        if !section.complete {
            section
                .warnings
                .clone_from(&section.snapshot.completeness.warnings);
            if section.warnings.is_empty() {
                section.warnings.push(Warning::new(
                    "incomplete-scan",
                    format!("Scan {scan_id} did not finish reading its tree."),
                ));
            }
        }
        let query = |filter, limit| ExploreRequest {
            scan_id: scan_id.clone(),
            filter: Some(filter),
            sort: Some(EntrySort::Allocated),
            order: Some(SortOrder::Descending),
            limit: Some(limit),
            ..ExploreRequest::default()
        };
        let under = EntryFilter {
            under_path: Some(subject.clone()),
            ..EntryFilter::default()
        };

        let largest = ExploreRequest {
            include_type_totals: true,
            ..query(under.clone(), limit)
        };
        let page = match self.0.explore.page(&largest, cancel) {
            Ok(ExploreOutcome::Page(page)) => page,
            Ok(ExploreOutcome::Unavailable(capability)) => {
                section.unanswered(format!(
                    "The index could not be read, so the largest entries and type totals are missing. {}",
                    capability.explanation
                ));
                return Ok(section);
            }
            Err(Error::StaleScanIndex { message, .. }) => {
                section.unanswered(format!(
                    "The largest entries and type totals are missing. {message} Run 'disktop scan {}' again to include them.",
                    subject.display()
                ));
                return Ok(section);
            }
            Err(error) => return Err(error),
        };
        section.type_totals = Some(page.type_totals.clone().unwrap_or_default());
        section.largest = Some(LargestEntries::new(limit, page));

        let at_subject = EntryFilter {
            at_path: Some(subject.clone()),
            ..EntryFilter::default()
        };
        let own = self.breakdown(
            &query(at_subject, 1),
            "The subject's index row",
            &mut section,
            cancel,
        )?;
        let row = own.and_then(|page| page.entries.into_iter().find(|row| row.path == *subject));
        if let Some(row) = row {
            let inside = EntryFilter {
                parent_id: Some(row.id),
                ..EntryFilter::default()
            };
            section.children = self
                .breakdown(
                    &query(inside, limit),
                    "The direct-child breakdown",
                    &mut section,
                    cancel,
                )?
                .map(|page| LargestEntries::new(limit, page));
        }
        let files = EntryFilter {
            kinds: Some(vec![EntryKind::File]),
            ..under
        };
        section.largest_files = self
            .breakdown(
                &query(files, limit),
                "The largest-file breakdown",
                &mut section,
                cancel,
            )?
            .map(|page| LargestEntries::new(limit, page));
        Ok(section)
    }

    fn breakdown(
        &self,
        request: &ExploreRequest,
        name: &str,
        section: &mut ScanSection,
        cancel: &CancelToken,
    ) -> Result<Option<ExplorePage>> {
        let reason = match self.0.explore.page(request, cancel) {
            Ok(ExploreOutcome::Page(page)) => return Ok(Some(page)),
            Ok(ExploreOutcome::Unavailable(capability)) => capability.explanation,
            Err(Error::StaleScanIndex { message, .. }) => message,
            Err(error) => return Err(error),
        };
        section.unanswered(format!("{name} could not be read: {reason}"));
        Ok(None)
    }
}

impl LargestEntries {
    fn new(limit: usize, page: ExplorePage) -> Self {
        Self {
            limit,
            entries: page.entries,
            more: page.next_cursor.is_some(),
        }
    }
}

impl ScanSection {
    fn unanswered(&mut self, message: String) {
        self.complete = false;
        self.warnings
            .push(Warning::new("index-unavailable", message));
    }
}

fn refuse(code: OperationFailureCode, message: impl Into<String>) -> ReportOutcome {
    ReportOutcome::Refused(OperationFailure::new(code, message))
}

#[cfg(test)]
pub(crate) mod fixture {
    use super::*;
    use crate::footprint::ProviderReport;
    use disktop_core::domain::actions::ActionOperation;
    use disktop_core::domain::findings::{
        CategoryTotal, Finding, FindingCategory, FindingConfidence, FindingSize, SizeBasis,
    };
    use disktop_core::domain::models::{
        Alert, AlertKind, Capability, CapabilityStatus, DeviceKind, Filesystem, ScanCompleteness,
        StorageDevice, StorageVolume, UnmountedVolume, UnmountedVolumeState, VolumeState,
    };
    use disktop_core::ports::scan::{Accounting, ScanTotals};
    use disktop_core::ports::snapshots::SnapshotScope;
    use std::collections::BTreeMap;

    pub const BEYOND_DOUBLE: u64 = 9_007_199_254_740_993;
    pub const HOSTILE_EXTENSIONS: [&str; 6] = ["=1+1", "+1", "-2+3", "@sum(a1)", "'quoted", "log"];
    const LONG: [u8; 255] = [b'l'; 255];
    const HOSTILE_NAMES: [(&str, &[u8]); 12] = [
        ("formula", b"=cmd|' /C calc'!A0"),
        ("script", b"<script>alert(1)</script>"),
        ("quoted", b"\"quoted\", with a comma"),
        ("newline", b"first\nsecond\r\nthird"),
        ("escape", "\u{1b}[31mred\u{1b}[0m and \u{9b}2J".as_bytes()),
        ("invalid-utf8", b"bad-\xff\xfe.bin"),
        ("emoji", "report \u{1F4C4}\u{200D}\u{1F525}.txt".as_bytes()),
        ("long", &LONG),
        ("bidi", "invoice\u{202E}txt.exe".as_bytes()),
        ("ampersand", b"a&b<c>d'e&amp;"),
        ("at", b"@SUM(1+1)"),
        ("tab", b"\t=1+1"),
    ];

    pub fn path(text: &str) -> RawPath {
        RawPath::from_utf8(text)
    }

    pub fn available(explanation: &str) -> Capability {
        Capability {
            status: CapabilityStatus::Available,
            explanation: explanation.into(),
        }
    }

    fn hostile(name: &[u8]) -> RawPath {
        RawPath::from_bytes([b"/home/example/projects/", name].concat())
    }

    pub fn hostile_paths() -> BTreeMap<&'static str, RawPath> {
        HOSTILE_NAMES
            .into_iter()
            .map(|(name, bytes)| (name, hostile(bytes)))
            .collect()
    }

    pub fn entry(id: &str, path: RawPath) -> IndexedEntry {
        IndexedEntry {
            id: id.into(),
            parent_id: Some("41".into()),
            path,
            kind: EntryKind::File,
            device: 2049,
            inode: 1_442_113,
            mount_id: "29".into(),
            link_count: 1,
            apparent_bytes: 4096,
            allocated_bytes: 4096,
            owner_id: 1000,
            modified_nanoseconds: 1_759_190_400_123_456_789,
            shared: false,
            child_entries: None,
            not_entered: None,
            broken: None,
        }
    }

    pub fn snapshot() -> SnapshotSummary {
        SnapshotSummary {
            version: 1,
            id: "snap-2026-09-29T08-15-04-117Z-0a1b2c3d".into(),
            scan_id: "scan-1759190400-0a1b2c3d".into(),
            scanned_at: "2026-09-29T08:15:04.117Z".into(),
            scope: SnapshotScope {
                roots: vec![path("/home/example/projects")],
                excludes: vec![path("/proc")],
                accounting: Accounting::Allocated,
                cross_filesystems: false,
                max_depth: None,
                filesystems: vec!["fs-259-2".into()],
                same_filesystem_mounts: None,
                administrator: false,
            },
            totals: ScanTotals {
                allocated_bytes: 91_268_055_040,
                apparent_bytes: 90_993_422_336,
                shared_bytes: 2_097_152,
            },
            completeness: ScanCompleteness {
                complete: true,
                scanned_entries: 431_204,
                ..ScanCompleteness::default()
            },
            directories: Vec::new(),
        }
    }

    fn finding(id: &str, category: FindingCategory, size: FindingSize) -> Finding {
        Finding {
            id: id.into(),
            provider_id: id.split(':').next().unwrap().into(),
            provider_version: 1,
            category,
            title: "Cargo registry cache".into(),
            evidence: vec!["Downloaded crate sources and their index.".into()],
            paths: vec![path("/home/example/.cargo/registry")],
            part_of: None,
            manager_scope: None,
            manager_action: None,
            size,
            confidence: FindingConfidence::Observed,
            capability: available("The directory was read."),
            available_action_ids: vec![ActionOperation::Trash],
            regeneration_cost: None,
            active: false,
        }
    }

    fn summary() -> FootprintSummary {
        let measured = finding(
            "cache.language:cargo-registry",
            FindingCategory::LanguageCache,
            FindingSize {
                bytes: Some(BEYOND_DOUBLE),
                basis: SizeBasis::MeasuredAllocated,
                explanation: "Blocks on disk, from the scan index.".into(),
            },
        );
        let unknown = Finding {
            title: "=HYPERLINK(\"http://example.invalid\",\"click\")".into(),
            evidence: vec!["A rule somebody wrote.".into()],
            paths: HOSTILE_NAMES[..2]
                .iter()
                .map(|(_, name)| hostile(name))
                .collect(),
            ..finding(
                "rules:formula",
                FindingCategory::Temporary,
                FindingSize {
                    bytes: None,
                    basis: SizeBasis::Unknown,
                    explanation: "No stored scan covers this path.".into(),
                },
            )
        };
        let provider = |id: &str, explanation| ProviderReport {
            provider_id: id.into(),
            version: 1,
            capability: available(explanation),
            findings: 1,
            complete: true,
            ran: true,
        };
        let total = |category, bytes, unmeasured| CategoryTotal {
            category,
            findings: 1,
            bytes,
            unmeasured,
            nested: 0,
        };
        FootprintSummary {
            findings: vec![measured, unknown],
            providers: vec![
                provider("cache.language", "8 cache roots exist."),
                provider("rules", "<b>one</b> rule"),
            ],
            warnings: Vec::new(),
            complete: true,
            category_totals: vec![
                total(FindingCategory::LanguageCache, BEYOND_DOUBLE, 0),
                total(FindingCategory::Temporary, 0, 1),
            ],
            measured: true,
            capability: available("2 of 2 detectors ran."),
        }
    }

    pub fn inventory() -> InventoryView {
        let root = Filesystem {
            id: "fs-259-2".into(),
            r#type: "ext4".into(),
            source: "/dev/nvme0n1p2".into(),
            mounts: vec![path("/"), path("/home")],
            total_bytes: 1_000_000_000_000,
            free_bytes: 500_000_000_000,
            available_bytes: 450_000_000_000,
            total_inodes: Some(61_054_976),
            free_inodes: Some(58_120_993),
            network: false,
            removable: false,
            read_only: Some(false),
            device_id: Some("nvme0n1".into()),
        };
        let removable = Filesystem {
            id: "fs-8-17".into(),
            r#type: "exfat".into(),
            source: "/dev/sdb1".into(),
            mounts: vec![path("/media/usb")],
            total_bytes: 31_020_023_808,
            free_bytes: 9_932_111_872,
            available_bytes: 9_932_111_872,
            total_inodes: None,
            free_inodes: None,
            removable: true,
            device_id: Some("sdb".into()),
            ..root.clone()
        };
        let hostile_mount = Filesystem {
            id: "fs-0-99".into(),
            r#type: "fuse.sshfs".into(),
            source: "=cmd|' /C calc'!A0<script>".into(),
            mounts: vec![hostile(HOSTILE_NAMES[1].1)],
            total_inodes: None,
            free_inodes: None,
            ..root.clone()
        };
        let mounted = |id: &str, filesystem: &Filesystem| StorageVolume {
            id: id.into(),
            device_path: filesystem.source.clone(),
            device_id: filesystem.device_id.clone().unwrap(),
            device_ids: filesystem.device_id.clone().into_iter().collect(),
            r#type: "part".into(),
            size_bytes: filesystem.total_bytes,
            filesystem_type: Some(filesystem.r#type.clone()),
            label: None,
            mounts: filesystem.mounts.clone(),
            state: VolumeState::Mounted,
        };
        let windows = UnmountedVolume {
            id: "nvme0n1p3".into(),
            device_path: "/dev/nvme0n1p3".into(),
            device_id: "nvme0n1".into(),
            size_bytes: 547_094_528_000,
            filesystem_type: "ntfs".into(),
            label: Some("Windows-SSD".into()),
            state: UnmountedVolumeState::Unmounted,
        };
        InventoryView {
            capability: available("lsblk, mountinfo, and statfs all responded."),
            devices: vec![
                StorageDevice {
                    id: "nvme0n1".into(),
                    name: "nvme0n1".into(),
                    kind: DeviceKind::Unknown,
                    removable: false,
                    size_bytes: 1_000_204_886_016,
                    model: Some("Example NVMe 1TB".into()),
                    transport: Some("nvme".into()),
                    partitions: vec!["nvme0n1p1".into(), "nvme0n1p2".into()],
                },
                StorageDevice {
                    id: "sdb".into(),
                    name: "sdb".into(),
                    kind: DeviceKind::Hdd,
                    removable: true,
                    size_bytes: 31_029_460_992,
                    model: None,
                    transport: Some("usb".into()),
                    partitions: vec!["sdb1".into()],
                },
            ],
            volumes: vec![
                mounted("nvme0n1p2", &root),
                mounted("sdb1", &removable),
                StorageVolume {
                    mounts: Vec::new(),
                    device_path: windows.device_path.clone(),
                    size_bytes: windows.size_bytes,
                    filesystem_type: Some("ntfs".into()),
                    label: windows.label.clone(),
                    state: VolumeState::Unmounted,
                    ..mounted("nvme0n1p3", &root)
                },
            ],
            unmounted: vec![windows],
            filesystems: vec![root, removable, hostile_mount],
            alerts: vec![Alert {
                filesystem_id: "fs-259-2".into(),
                kind: AlertKind::LowSpace,
                used_percent: 95.0,
                threshold_percent: 90.0,
                message: "/ is 95% full <b>now</b>.".into(),
            }],
            warnings: Vec::new(),
            complete: true,
        }
    }

    pub fn hostile_report() -> Report {
        let mut entries = vec![IndexedEntry {
            kind: EntryKind::Directory,
            link_count: 14,
            allocated_bytes: BEYOND_DOUBLE,
            apparent_bytes: BEYOND_DOUBLE,
            child_entries: Some(14),
            ..entry("9182", path("/home/example/projects"))
        }];
        for (index, (_, name)) in HOSTILE_NAMES.iter().enumerate() {
            entries.push(entry(&(9300 + index).to_string(), hostile(name)));
        }
        entries.push(IndexedEntry {
            shared: true,
            ..entry("9400", path("/home/example/projects/second-name"))
        });
        let ranked = Some(LargestEntries {
            limit: 50,
            entries,
            more: true,
        });
        let total = |extension: &str, entries, allocated_bytes, apparent_bytes| TypeTotal {
            extension: extension.into(),
            entries,
            allocated_bytes,
            apparent_bytes,
        };
        let mut type_totals: Vec<_> = (1..)
            .zip(HOSTILE_EXTENSIONS)
            .map(|(count, extension)| total(extension, count, 4096 * count, 4000 * count))
            .collect();
        type_totals.push(total("", 2, 8192, 100));
        Report {
            generated_at: Timestamp::parse_iso("2026-09-29T08:15:04.117Z").unwrap(),
            version: "1.2.3".into(),
            complete: true,
            capacity: inventory(),
            scan: Section::Included(ScanSection {
                complete: true,
                warnings: Vec::new(),
                subject: path("/home/example/projects"),
                snapshot: snapshot(),
                largest: ranked.clone(),
                children: ranked.clone(),
                largest_files: ranked,
                type_totals: Some(type_totals),
            }),
            findings: Section::Included(FindingsSection {
                complete: true,
                warnings: Vec::new(),
                summary: summary(),
            }),
        }
    }

    pub fn scan_of(report: &mut Report) -> &mut ScanSection {
        match &mut report.scan {
            Section::Included(scan) => scan,
            Section::Omitted { reason } => panic!("{reason}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{available, entry, inventory, path, scan_of, snapshot};
    use super::*;
    use crate::alerts::AlertThresholds;
    use crate::dashboard::DashboardSettings;
    use disktop_core::domain::findings::FindingCategory;
    use disktop_core::domain::models::{Capability, CapabilityStatus, EntryKind};
    use disktop_core::domain::sizes::Units;
    use disktop_core::ports::inventory::{InventoryPort, InventoryResult};
    use disktop_core::ports::providers::{
        DiscoveryEnvironment, DiscoveryResult, FindingProvider, FootprintPort, FootprintReading,
        IndexEntries, IndexSearch, IndexSearchPort, OwnerUsageReading, PathFacts, PathProbe,
        ToolOutput, ToolPort,
    };
    use disktop_core::ports::scan::{EntryPage, EntryQuery, FileIndexPort};
    use disktop_core::ports::snapshots::{RetentionLimits, SnapshotStore};
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    const PROJECTS: &str = "/home/example/projects";
    type Answer = Box<dyn Fn(&EntryQuery, &CancelToken) -> Result<EntryPage> + Send + Sync>;
    type Detector = Box<dyn Fn(&CancelToken) -> Vec<Warning> + Send + Sync>;

    struct Ports {
        inventory_warnings: Vec<Warning>,
        snapshots: Vec<SnapshotSummary>,
        answer: Answer,
        detector: Detector,
        queries: Mutex<Vec<EntryQuery>>,
        discovered: Mutex<usize>,
        written: Mutex<Vec<Vec<u8>>>,
    }

    impl Default for Ports {
        fn default() -> Self {
            Self {
                inventory_warnings: Vec::new(),
                snapshots: vec![snapshot()],
                answer: Box::new(|_, _| Ok(page())),
                detector: Box::new(|_| Vec::new()),
                queries: Mutex::default(),
                discovered: Mutex::default(),
                written: Mutex::default(),
            }
        }
    }

    fn page() -> EntryPage {
        EntryPage {
            entries: vec![entry("9182", path(PROJECTS))],
            next_cursor: Some("next".into()),
            type_totals: Some(Vec::new()),
            owner_totals: None,
        }
    }

    impl InventoryPort for Ports {
        fn list(&self) -> InventoryResult {
            let view = inventory();
            InventoryResult {
                devices: view.devices,
                volumes: view.volumes,
                filesystems: view.filesystems,
                mount_points: Vec::new(),
                unmounted: view.unmounted,
                warnings: self.inventory_warnings.clone(),
                capability: view.capability,
            }
        }

        fn mount_options_for(&self, _: &RawPath) -> Option<Vec<String>> {
            None
        }
    }

    impl SnapshotStore for Ports {
        fn save(&self, _: &SnapshotSummary) -> Result<()> {
            unreachable!()
        }

        fn list(&self) -> Result<Vec<SnapshotSummary>> {
            Ok(self.snapshots.clone())
        }

        fn get(&self, _: &str) -> Result<Option<SnapshotSummary>> {
            unreachable!()
        }

        fn prune(&self, _: &RetentionLimits) -> Result<usize> {
            unreachable!()
        }
    }

    impl FileIndexPort for Ports {
        fn query(&self, query: &EntryQuery, cancel: &CancelToken) -> Result<EntryPage> {
            self.queries.lock().unwrap().push(query.clone());
            (self.answer)(query, cancel)
        }
    }

    impl FindingProvider for Ports {
        fn id(&self) -> &str {
            "rules"
        }

        fn version(&self) -> u32 {
            1
        }

        fn categories(&self) -> &[FindingCategory] {
            &[FindingCategory::Temporary]
        }

        fn probe(&self, _: &DiscoveryEnvironment, _: &CancelToken) -> Result<Capability> {
            Ok(available("ready"))
        }

        fn discover(
            &self,
            _: &DiscoveryEnvironment,
            cancel: &CancelToken,
        ) -> Result<DiscoveryResult> {
            *self.discovered.lock().unwrap() += 1;
            let warnings = (self.detector)(cancel);
            Ok(DiscoveryResult {
                findings: Vec::new(),
                complete: warnings.is_empty(),
                warnings,
            })
        }
    }

    impl FootprintPort for Ports {
        fn measure(&self, _: &[RawPath], _: &CancelToken) -> Result<FootprintReading> {
            Ok(FootprintReading::default())
        }
    }

    impl PathProbe for Ports {
        fn facts(&self, _: &RawPath) -> Result<Option<PathFacts>> {
            unreachable!()
        }

        fn list(&self, _: &RawPath) -> Result<Vec<RawPath>> {
            unreachable!()
        }

        fn read_text(&self, _: &RawPath, _: usize) -> Result<Option<String>> {
            unreachable!()
        }
    }

    impl ToolPort for Ports {
        fn run(&self, _: &str, _: &[&str], _: &CancelToken) -> ToolOutput {
            unreachable!()
        }
    }

    impl IndexSearchPort for Ports {
        fn directories_named(
            &self,
            _: &[String],
            _: usize,
            _: &CancelToken,
        ) -> Result<IndexSearch> {
            unreachable!()
        }

        fn owner_totals(&self, _: usize, _: &CancelToken) -> Result<OwnerUsageReading> {
            unreachable!()
        }

        fn entries_under(
            &self,
            _: &RawPath,
            _: &EntryFilter,
            _: EntrySort,
            _: usize,
            _: &CancelToken,
        ) -> Result<IndexEntries> {
            unreachable!()
        }
    }

    impl ReportFilePort for Ports {
        fn check(&self, _: &RawPath) -> ReportTargetCheck {
            ReportTargetCheck::Clear
        }

        fn create_exclusive(&self, _: &RawPath, content: &[u8]) -> ReportWriteOutcome {
            self.written.lock().unwrap().push(content.to_vec());
            ReportWriteOutcome::Written {
                bytes_written: content.len() as u64,
                warnings: Vec::new(),
            }
        }
    }

    fn service_for(ports: Ports, effective_user_id: u32) -> (ReportService, Arc<Ports>) {
        let ports = Arc::new(ports);
        let settings = DashboardSettings {
            thresholds: AlertThresholds {
                space_percent: 90.0,
                inode_percent: 90.0,
            },
            units: Units::Iec,
        };
        let environment = DiscoveryEnvironment {
            home: path("/home/example"),
            variables: BTreeMap::new(),
            user_id: 1000,
            now: Timestamp::from_millis(0),
            stale_after_days: 180,
            app_image_roots: Vec::new(),
            artifact_directories: Vec::new(),
            large_log_bytes: 0,
            max_findings_per_provider: 100,
            rules: Vec::new(),
            paths: ports.clone(),
            tools: ports.clone(),
            index: ports.clone(),
        };
        let service = ReportService::new(ReportDependencies {
            dashboard: Arc::new(DashboardService::new(ports.clone(), settings, Vec::new())),
            snapshots: Arc::new(SnapshotService::new(ports.clone(), ports.clone())),
            explore: Arc::new(ExploreService::new(ports.clone(), None)),
            footprint: Arc::new(FootprintService::new(
                vec![ports.clone()],
                environment,
                ports.clone(),
            )),
            files: ports.clone(),
            effective_user_id,
        });
        (service, ports)
    }

    fn request(subject: Option<&str>) -> ReportRequest {
        ReportRequest {
            subject: subject.map(path),
            limit: 50,
            findings: false,
            generated_at: Timestamp::from_millis(0),
            version: "1.2.3".into(),
        }
    }

    fn gathered(ports: Ports, request: &ReportRequest) -> (Report, Arc<Ports>) {
        let (service, ports) = service_for(ports, 1000);
        match service.gather(request, &CancelToken::new()) {
            Ok(ReportOutcome::Report(report)) => (*report, ports),
            other => panic!("{other:?}"),
        }
    }

    fn refused(ports: Ports, request: &ReportRequest, cancel: &CancelToken) -> OperationFailure {
        match service_for(ports, 1000).0.gather(request, cancel) {
            Ok(ReportOutcome::Refused(failure)) => failure,
            other => panic!("{other:?}"),
        }
    }

    fn stale() -> Error {
        Error::StaleScanIndex {
            scan_id: snapshot().scan_id,
            message: "The index was pruned during the report.".into(),
        }
    }

    fn missing() -> Error {
        Error::CapabilityUnavailable(Capability {
            status: CapabilityStatus::MissingTool,
            explanation: "The index could not be opened.".into(),
        })
    }

    #[test]
    fn a_plain_report_is_the_capacity_view_and_says_what_it_left_out() {
        let (report, ports) = gathered(Ports::default(), &request(None));
        assert!(report.complete);
        assert_eq!(included_sections(&report), [ReportSectionName::Capacity]);
        assert_eq!(report.capacity.devices.len(), 2);
        assert!(
            matches!(&report.scan, Section::Omitted { reason } if reason.contains("--path PATH"))
        );
        assert!(
            matches!(&report.findings, Section::Omitted { reason } if reason.contains("--findings"))
        );
        assert!(ports.queries.lock().unwrap().is_empty());
        assert_eq!(*ports.discovered.lock().unwrap(), 0);
    }

    #[test]
    fn a_path_selects_the_newest_covering_scan_and_ranks_what_is_under_it() {
        let mut elsewhere = snapshot();
        elsewhere.scope.roots = vec![path("/srv")];
        let mut around = snapshot();
        around.completeness.excluded_mounts = vec![path(PROJECTS)];
        around.scope.roots = vec![path("/home")];
        let older = SnapshotSummary {
            id: "older".into(),
            ..snapshot()
        };
        let ports = Ports {
            snapshots: vec![elsewhere, around, snapshot(), older],
            ..Ports::default()
        };
        let mut asked = request(Some(PROJECTS));
        asked.limit = 7;
        let (mut report, ports) = gathered(ports, &asked);
        let scan = scan_of(&mut report);
        assert!(scan.complete);
        assert_eq!(scan.snapshot.id, snapshot().id);
        assert_eq!(scan.subject, path(PROJECTS));
        for ranked in [&scan.largest, &scan.children, &scan.largest_files] {
            let ranked = ranked.as_ref().unwrap();
            assert_eq!((ranked.limit, ranked.more), (7, true));
        }
        assert_eq!(scan.type_totals, Some(Vec::new()));

        let queries = ports.queries.lock().unwrap();
        let under = EntryFilter {
            under_path: Some(path(PROJECTS)),
            ..EntryFilter::default()
        };
        let filters = [
            under.clone(),
            EntryFilter {
                at_path: Some(path(PROJECTS)),
                ..EntryFilter::default()
            },
            EntryFilter {
                parent_id: Some("9182".into()),
                ..EntryFilter::default()
            },
            EntryFilter {
                kinds: Some(vec![EntryKind::File]),
                ..under
            },
        ];
        assert_eq!(queries.len(), filters.len());
        for (query, filter) in queries.iter().zip(filters) {
            assert_eq!(query.scan_id, snapshot().scan_id);
            assert_eq!(query.filter, filter);
            assert_eq!(query.sort, EntrySort::Allocated);
            assert_eq!(query.order, SortOrder::Descending);
        }
        assert_eq!(queries[0].limit, 7);
        assert!(queries[0].include_type_totals);
    }

    #[test]
    fn a_path_no_scan_covers_is_refused_with_the_command_that_would_cover_it() {
        for subject in ["/srv/data", "/home/example/projects-old"] {
            let failure = refused(
                Ports::default(),
                &request(Some(subject)),
                &CancelToken::new(),
            );
            assert_eq!(failure.code, OperationFailureCode::InvalidInput);
            assert_eq!(
                failure.message,
                format!(
                    "No stored scan covers {subject}. Run 'disktop scan {subject}' first, or leave out --path."
                )
            );
        }
    }

    #[test]
    fn a_partial_scan_carries_its_own_warnings_or_says_it_is_partial() {
        let denied = Warning {
            path: Some(path("/home/example/projects/private")),
            ..Warning::new("inaccessible-directory", "Permission denied.")
        };
        for (stored, code) in [
            (vec![denied], "inaccessible-directory"),
            (Vec::new(), "incomplete-scan"),
        ] {
            let mut partial = snapshot();
            partial.completeness.complete = false;
            partial.completeness.warnings = stored;
            let ports = Ports {
                snapshots: vec![partial],
                ..Ports::default()
            };
            let (mut report, _) = gathered(ports, &request(Some(PROJECTS)));
            assert!(!report.complete);
            let warnings = report_warnings(&report);
            assert_eq!(warnings.len(), 1);
            assert_eq!(warnings[0].code, code);
            assert_eq!(scan_of(&mut report).warnings, warnings);
        }
    }

    #[test]
    fn an_index_that_cannot_answer_leaves_the_summary_and_says_what_is_missing() {
        let cases = [
            (missing as fn() -> Error, "The index could not be opened."),
            (
                stale,
                "The index was pruned during the report. Run 'disktop scan /home/example/projects' again",
            ),
        ];
        for (failure, said) in cases {
            let ports = Ports {
                answer: Box::new(move |_, _| Err(failure())),
                ..Ports::default()
            };
            let (mut report, _) = gathered(ports, &request(Some(PROJECTS)));
            assert!(!report.complete);
            let scan = scan_of(&mut report);
            assert!(!scan.complete);
            assert_eq!((&scan.largest, &scan.type_totals), (&None, &None));
            assert_eq!(scan.snapshot, snapshot());
            assert_eq!(scan.warnings.len(), 1);
            assert_eq!(scan.warnings[0].code, "index-unavailable");
            assert!(scan.warnings[0].message.contains(said));
        }

        let ports = Ports {
            answer: Box::new(|_, _| Err(Error::Internal("the engine crashed".into()))),
            ..Ports::default()
        };
        let outcome = service_for(ports, 1000)
            .0
            .gather(&request(Some(PROJECTS)), &CancelToken::new());
        assert_eq!(outcome, Err(Error::Internal("the engine crashed".into())));
    }

    #[test]
    fn a_failed_breakdown_keeps_the_report_and_makes_it_incomplete() {
        for failure in [missing as fn() -> Error, stale] {
            let ports = Ports {
                answer: Box::new(move |query, _| match query.filter.kinds {
                    Some(_) => Err(failure()),
                    None => Ok(page()),
                }),
                ..Ports::default()
            };
            let (mut report, _) = gathered(ports, &request(Some(PROJECTS)));
            assert!(!report.complete);
            let scan = scan_of(&mut report);
            assert!(!scan.complete);
            assert_eq!(scan.largest.as_ref().unwrap().entries.len(), 1);
            assert_eq!(scan.largest_files, None);
            assert_eq!(
                scan.warnings,
                [Warning::new(
                    "index-unavailable",
                    format!(
                        "The largest-file breakdown could not be read: {}",
                        failure()
                    )
                )]
            );
        }
    }

    #[test]
    fn findings_run_every_detector_and_their_completeness_counts() {
        let asked = ReportRequest {
            findings: true,
            ..request(None)
        };
        let (report, ports) = gathered(Ports::default(), &asked);
        assert!(report.complete);
        assert_eq!(*ports.discovered.lock().unwrap(), 1);
        assert_eq!(
            included_sections(&report),
            [ReportSectionName::Capacity, ReportSectionName::Findings]
        );
        assert!(matches!(&report.findings, Section::Included(found) if found.summary.measured));

        let denied = Warning::new("provider-denied", "The detector was denied.");
        let said = denied.clone();
        let ports = Ports {
            detector: Box::new(move |_| vec![said.clone()]),
            ..Ports::default()
        };
        let (report, _) = gathered(ports, &asked);
        assert!(!report.complete);
        assert_eq!(report_warnings(&report), [denied]);
    }

    #[test]
    fn an_incomplete_inventory_makes_the_report_incomplete() {
        let warning = Warning::new("statfs-unreadable", "One mount could not be measured.");
        let ports = Ports {
            inventory_warnings: vec![warning.clone()],
            ..Ports::default()
        };
        let (report, _) = gathered(ports, &request(None));
        assert!(!report.complete);
        assert_eq!(report_warnings(&report), [warning]);
    }

    #[test]
    fn a_report_interrupted_anywhere_is_refused_as_cancelled() {
        let while_reading_the_index = Ports {
            answer: Box::new(|_, cancel| {
                cancel.cancel();
                Err(Error::Cancelled)
            }),
            ..Ports::default()
        };
        let when_the_engine_dies_of_it = Ports {
            answer: Box::new(|_, cancel| {
                cancel.cancel();
                Err(Error::Internal("the engine stopped".into()))
            }),
            ..Ports::default()
        };
        let while_detecting = Ports {
            detector: Box::new(|cancel| {
                cancel.cancel();
                Vec::new()
            }),
            ..Ports::default()
        };
        for ports in [
            while_reading_the_index,
            when_the_engine_dies_of_it,
            while_detecting,
        ] {
            let asked = ReportRequest {
                findings: true,
                ..request(Some(PROJECTS))
            };
            let failure = refused(ports, &asked, &CancelToken::new());
            assert_eq!(failure.code, OperationFailureCode::Cancelled);
        }
    }

    #[test]
    fn a_limit_outside_1_to_1000_is_refused_rather_than_clamped() {
        for limit in [0, 1001] {
            let asked = ReportRequest {
                limit,
                ..request(None)
            };
            let failure = refused(Ports::default(), &asked, &CancelToken::new());
            assert_eq!(failure.code, OperationFailureCode::InvalidInput);
        }
    }

    #[test]
    fn root_reads_a_report_but_never_writes_one() {
        let target = path("/root/report.html");
        let (service, ports) = service_for(Ports::default(), 0);
        let ReportTargetCheck::Refused(check) = service.check(&target) else {
            panic!("root was allowed to name a file");
        };
        let ReportWriteOutcome::Refused(publish) = service.publish(&target, b"x") else {
            panic!("root wrote a file");
        };
        for failure in [check, publish] {
            assert_eq!(failure.code, OperationFailureCode::PermissionDenied);
            assert!(failure.message.contains("redirect standard output"));
        }
        assert!(ports.written.lock().unwrap().is_empty());
        let gathered = service.gather(&request(None), &CancelToken::new());
        assert!(matches!(gathered, Ok(ReportOutcome::Report(_))));

        let (service, ports) = service_for(Ports::default(), 1000);
        assert_eq!(service.check(&target), ReportTargetCheck::Clear);
        assert_eq!(
            service.publish(&target, b"a,b\r\n"),
            ReportWriteOutcome::Written {
                bytes_written: 5,
                warnings: Vec::new()
            }
        );
        assert_eq!(*ports.written.lock().unwrap(), [b"a,b\r\n"]);
    }
}
