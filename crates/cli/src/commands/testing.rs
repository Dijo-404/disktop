use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use disktop_app::alerts::AlertThresholds;
use disktop_app::apply_action::{ApplyOutcome, ApplyRequest};
use disktop_app::dashboard::{DashboardService, DashboardSettings};
use disktop_app::explore::ExploreService;
use disktop_app::find::{FindOutcome, FindRequest};
use disktop_app::footprint::FootprintService;
use disktop_app::plan_action::{PlanOutcome, PlanRequest};
use disktop_app::report::{ReportDependencies, ReportService};
use disktop_app::scan::{ScanService, ScanSettings};
use disktop_app::snapshots::SnapshotService;
use disktop_app::undo::UndoOutcome;
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::findings::{
    Finding, FindingCategory, FindingConfidence, FindingSize, SizeBasis,
};
use disktop_core::domain::models::{
    Capability, CapabilityStatus, EntryKind, Filesystem, IndexedEntry, RawPath, ScanCompleteness,
    Warning,
};
use disktop_core::domain::sizes::Units;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::accounts::AccountNamesPort;
use disktop_core::ports::actions::JournalPage;
use disktop_core::ports::admin::AdminAccess;
use disktop_core::ports::inventory::{InventoryPort, InventoryResult};
use disktop_core::ports::providers::{
    DiscoveryEnvironment, DiscoveryResult, FindingProvider, FootprintPort, FootprintReading,
    IndexEntries, IndexSearch, IndexSearchPort, OwnerUsageReading, PathFacts, PathProbe,
    ToolOutput, ToolPort,
};
use disktop_core::ports::reports::{ReportFilePort, ReportTargetCheck, ReportWriteOutcome};
use disktop_core::ports::scan::{
    Accounting, EntryFilter, EntryPage, EntryQuery, EntrySort, FileIndexPort, ScanEvent, ScanPort,
    ScanRequest, ScanTotals,
};
use disktop_core::ports::snapshots::{
    RetentionLimits, SNAPSHOT_VERSION, SnapshotScope, SnapshotStore, SnapshotSummary,
};
use disktop_core::{CancelToken, Error, Result};
use serde_json::Value;

use crate::context::{
    ActionServices, CliContext, FindDefaults, InterruptSource, ScanDefaults, StorageServices,
};
use crate::parser::CliOutput;
use crate::run::run_cli;

pub const PROJECTS: &str = "/home/example/projects";

type Reply<Q, A> = Mutex<Box<dyn Fn(&Q) -> Result<A> + Send + Sync>>;

pub fn path(text: &str) -> RawPath {
    RawPath::from_utf8(text)
}

pub fn capability(status: CapabilityStatus, explanation: &str) -> Capability {
    Capability {
        status,
        explanation: explanation.into(),
    }
}

pub fn failure(code: OperationFailureCode, message: &str) -> OperationFailure {
    OperationFailure::new(code, message)
}

pub fn entry(id: &str, at: &str) -> IndexedEntry {
    IndexedEntry {
        id: id.into(),
        parent_id: Some("41".into()),
        path: path(at),
        kind: EntryKind::Directory,
        device: 2049,
        inode: 1_442_113,
        mount_id: "29".into(),
        link_count: 14,
        apparent_bytes: 19_756_775_424,
        allocated_bytes: 19_757_268_992,
        owner_id: 1000,
        modified_nanoseconds: 1_759_190_400_123_456_789,
        shared: false,
        child_entries: None,
        broken: None,
        not_entered: None,
    }
}

pub fn snapshot(id: &str) -> SnapshotSummary {
    SnapshotSummary {
        version: SNAPSHOT_VERSION,
        id: id.into(),
        scan_id: "scan-1".into(),
        scanned_at: "2026-09-29T08:15:04.117Z".into(),
        scope: SnapshotScope {
            roots: vec![path(PROJECTS)],
            excludes: vec![path("/proc")],
            accounting: Accounting::Allocated,
            cross_filesystems: false,
            max_depth: None,
            filesystems: vec!["fs-259-2".into()],
            same_filesystem_mounts: Some(true),
            administrator: false,
        },
        totals: ScanTotals {
            allocated_bytes: 91_268_055_040,
            apparent_bytes: 90_993_422_336,
            shared_bytes: 2_097_152,
        },
        completeness: complete(431_204),
        directories: Vec::new(),
    }
}

pub fn complete(scanned_entries: u64) -> ScanCompleteness {
    ScanCompleteness {
        complete: true,
        scanned_entries,
        ..ScanCompleteness::default()
    }
}

pub fn incomplete(unread: u64, code: &str) -> ScanCompleteness {
    ScanCompleteness {
        complete: false,
        scanned_entries: 12,
        inaccessible_directories: unread,
        excluded_mounts: Vec::new(),
        warnings: vec![Warning::new(code, "Something was missed.")],
    }
}

pub fn finding(id: &str, title: &str, bytes: Option<u64>) -> Finding {
    Finding {
        id: id.into(),
        provider_id: "cache.language".into(),
        provider_version: 1,
        category: FindingCategory::LanguageCache,
        title: title.into(),
        evidence: vec!["Downloaded crate sources and their index.".into()],
        paths: Vec::new(),
        part_of: None,
        manager_scope: None,
        manager_action: None,
        size: FindingSize {
            bytes,
            basis: match bytes {
                Some(_) => SizeBasis::MeasuredAllocated,
                None => SizeBasis::Unknown,
            },
            explanation: "From the scan index.".into(),
        },
        confidence: FindingConfidence::Observed,
        capability: capability(CapabilityStatus::Available, "The directory was read."),
        available_action_ids: Vec::new(),
        regeneration_cost: None,
        active: bytes.is_none(),
    }
}

#[derive(Default)]
pub struct Capture {
    out: Mutex<String>,
    err: Mutex<String>,
}

impl CliOutput for Capture {
    fn stdout(&self, message: &str) {
        self.out.lock().unwrap().push_str(message);
    }

    fn stderr(&self, message: &str) {
        self.err.lock().unwrap().push_str(message);
    }
}

#[derive(Default)]
pub struct Interrupts(Mutex<Option<CancelToken>>);

impl Interrupts {
    pub fn interrupt(&self) {
        self.0.lock().unwrap().as_ref().unwrap().cancel();
    }
}

impl InterruptSource for Interrupts {
    fn listen(&self, cancel: &CancelToken) {
        *self.0.lock().unwrap() = Some(cancel.clone());
    }

    fn stop(&self) {
        *self.0.lock().unwrap() = None;
    }
}

pub struct Scanner {
    pub requests: Mutex<Vec<ScanRequest>>,
    pub reply: Reply<ScanRequest, ScanCompleteness>,
}

impl ScanPort for Scanner {
    fn run(
        &self,
        request: &ScanRequest,
        on_event: &mut dyn FnMut(ScanEvent),
        _cancel: &CancelToken,
    ) -> Result<()> {
        self.requests.lock().unwrap().push(request.clone());
        let completeness = (self.reply.lock().unwrap())(request)?;
        on_event(ScanEvent::Progress {
            scanned_entries: 1000,
            processed_bytes: 4096,
            inaccessible_directories: 0,
            current_path: None,
        });
        on_event(ScanEvent::Complete {
            scan_id: "scan-1".into(),
            accounting: request.accounting,
            roots: request.roots.clone(),
            completeness,
            totals: snapshot("").totals,
            filesystems: vec!["fs-259-2".into()],
        });
        Ok(())
    }
}

pub struct Index {
    pub queries: Mutex<Vec<EntryQuery>>,
    pub reply: Reply<EntryQuery, EntryPage>,
}

impl FileIndexPort for Index {
    fn query(&self, query: &EntryQuery, _cancel: &CancelToken) -> Result<EntryPage> {
        self.queries.lock().unwrap().push(query.clone());
        (self.reply.lock().unwrap())(query)
    }
}

#[derive(Default)]
pub struct Store(pub Mutex<Vec<SnapshotSummary>>);

impl SnapshotStore for Store {
    fn save(&self, snapshot: &SnapshotSummary) -> Result<()> {
        self.0.lock().unwrap().insert(0, snapshot.clone());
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

pub struct Inventory(pub Mutex<InventoryResult>);

impl InventoryPort for Inventory {
    fn list(&self) -> InventoryResult {
        self.0.lock().unwrap().clone()
    }

    fn mount_options_for(&self, _path: &RawPath) -> Option<Vec<String>> {
        None
    }
}

struct Names;

impl AccountNamesPort for Names {
    fn names(&self) -> BTreeMap<u64, String> {
        BTreeMap::from([(1000, "alice".into())])
    }
}

pub struct Nothing;

impl PathProbe for Nothing {
    fn facts(&self, _path: &RawPath) -> Result<Option<PathFacts>> {
        Ok(None)
    }

    fn list(&self, _path: &RawPath) -> Result<Vec<RawPath>> {
        Ok(Vec::new())
    }

    fn read_text(&self, _path: &RawPath, _max_bytes: usize) -> Result<Option<String>> {
        Ok(None)
    }
}

impl ToolPort for Nothing {
    fn run(&self, name: &str, _arguments: &[&str], _cancel: &CancelToken) -> ToolOutput {
        ToolOutput {
            capability: capability(CapabilityStatus::MissingTool, name),
            stdout: String::new(),
            stderr: String::new(),
            exit_code: None,
        }
    }
}

impl IndexSearchPort for Nothing {
    fn directories_named(
        &self,
        _names: &[String],
        _limit: usize,
        _cancel: &CancelToken,
    ) -> Result<IndexSearch> {
        Ok(IndexSearch::default())
    }

    fn owner_totals(&self, _limit: usize, _cancel: &CancelToken) -> Result<OwnerUsageReading> {
        Ok(OwnerUsageReading::default())
    }

    fn entries_under(
        &self,
        _root: &RawPath,
        _filter: &EntryFilter,
        _sort: EntrySort,
        _limit: usize,
        _cancel: &CancelToken,
    ) -> Result<IndexEntries> {
        Ok(IndexEntries::default())
    }
}

#[derive(Default)]
pub struct Footprints(pub Mutex<usize>);

impl FootprintPort for Footprints {
    fn measure(&self, _paths: &[RawPath], _cancel: &CancelToken) -> Result<FootprintReading> {
        *self.0.lock().unwrap() += 1;
        Ok(FootprintReading::default())
    }
}

pub struct Detector {
    pub id: &'static str,
    pub status: CapabilityStatus,
    pub found: Mutex<Vec<Finding>>,
    pub asked: Mutex<usize>,
    pub during: Reply<(), ()>,
}

impl Detector {
    fn new(id: &'static str, status: CapabilityStatus, found: Vec<Finding>) -> Arc<Self> {
        Arc::new(Self {
            id,
            status,
            found: Mutex::new(found),
            asked: Mutex::new(0),
            during: Mutex::new(Box::new(|()| Ok(()))),
        })
    }
}

impl Detector {
    pub fn deny(&self) {
        *self.during.lock().unwrap() = Box::new(|()| {
            Err(Error::CapabilityUnavailable(capability(
                CapabilityStatus::PermissionDenied,
                "This user may not read it.",
            )))
        });
    }
}

impl FindingProvider for Detector {
    fn id(&self) -> &str {
        self.id
    }

    fn version(&self) -> u32 {
        1
    }

    fn categories(&self) -> &[FindingCategory] {
        if self.status == CapabilityStatus::Available {
            &[FindingCategory::LanguageCache]
        } else {
            &[FindingCategory::Diagnostic]
        }
    }

    fn probe(
        &self,
        _environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        Ok(capability(
            self.status,
            "lsof could not be run by this user.",
        ))
    }

    fn discover(
        &self,
        _environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        *self.asked.lock().unwrap() += 1;
        (self.during.lock().unwrap())(&())?;
        Ok(DiscoveryResult {
            findings: self.found.lock().unwrap().clone(),
            warnings: Vec::new(),
            complete: true,
        })
    }
}

#[derive(Default)]
pub struct ReportFiles(pub Mutex<Vec<(RawPath, String)>>);

impl ReportFilePort for ReportFiles {
    fn check(&self, target: &RawPath) -> ReportTargetCheck {
        if self.0.lock().unwrap().iter().any(|(at, _)| at == target) {
            let message = format!("{} already exists.", target.display());
            return ReportTargetCheck::Refused(failure(
                OperationFailureCode::InvalidInput,
                &message,
            ));
        }
        ReportTargetCheck::Clear
    }

    fn create_exclusive(&self, target: &RawPath, content: &[u8]) -> ReportWriteOutcome {
        let text = String::from_utf8(content.to_vec()).unwrap();
        self.0.lock().unwrap().push((target.clone(), text));
        ReportWriteOutcome::Written {
            bytes_written: content.len() as u64,
            warnings: Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct ActionCalls {
    pub plan: Option<PlanRequest>,
    pub apply: Option<ApplyRequest>,
    pub history: Option<(Option<String>, Option<usize>)>,
    pub restore: Option<String>,
    pub find: Option<FindRequest>,
}

pub struct Actions {
    pub calls: Mutex<ActionCalls>,
    pub interrupt_with: Mutex<Option<Arc<Interrupts>>>,
    pub plan: Reply<(), PlanOutcome>,
    pub apply: Reply<(), ApplyOutcome>,
    pub history: Reply<(), JournalPage>,
    pub restore: Reply<(), UndoOutcome>,
    pub find: Reply<(), FindOutcome>,
}

impl Actions {
    fn answer<T>(&self, reply: &Reply<(), T>, cancel: &CancelToken) -> Result<T> {
        if let Some(signals) = &*self.interrupt_with.lock().unwrap() {
            signals.interrupt();
            assert!(cancel.is_cancelled());
        }
        (reply.lock().unwrap())(&())
    }
}

impl ActionServices for Actions {
    fn plan(&self, request: &PlanRequest, cancel: &CancelToken) -> Result<PlanOutcome> {
        self.calls.lock().unwrap().plan = Some(request.clone());
        self.answer(&self.plan, cancel)
    }

    fn apply(&self, request: &ApplyRequest, cancel: &CancelToken) -> Result<ApplyOutcome> {
        self.calls.lock().unwrap().apply = Some(request.clone());
        self.answer(&self.apply, cancel)
    }

    fn history(&self, cursor: Option<&str>, limit: Option<usize>) -> Result<JournalPage> {
        self.calls.lock().unwrap().history = Some((cursor.map(str::to_owned), limit));
        (self.history.lock().unwrap())(&())
    }

    fn restore(&self, journal_id: &str, cancel: &CancelToken) -> Result<UndoOutcome> {
        self.calls.lock().unwrap().restore = Some(journal_id.to_owned());
        self.answer(&self.restore, cancel)
    }

    fn find(&self, request: &FindRequest, cancel: &CancelToken) -> Result<FindOutcome> {
        self.calls.lock().unwrap().find = Some(request.clone());
        self.answer(&self.find, cancel)
    }
}

fn unanswered<Q, A: 'static>() -> Reply<Q, A> {
    Mutex::new(Box::new(|_| Err(Error::Internal("not answered".into()))))
}

pub struct Fake {
    pub context: CliContext,
    pub captured: Arc<Capture>,
    pub signals: Arc<Interrupts>,
    pub scanner: Arc<Scanner>,
    pub index: Arc<Index>,
    pub store: Arc<Store>,
    pub inventory: Arc<Inventory>,
    pub footprints: Arc<Footprints>,
    pub detector: Arc<Detector>,
    pub files: Arc<ReportFiles>,
    pub actions: Arc<Actions>,
    pub admin: Arc<Mutex<Vec<AdminAccess>>>,
}

pub struct Ran {
    pub status: i32,
    pub out: String,
    pub err: String,
}

impl Ran {
    pub fn envelope(&self) -> Value {
        let envelope: Value = serde_json::from_str(&self.out).expect(&self.out);
        assert_eq!(envelope["exitCode"], self.status);
        envelope
    }

    pub fn error(&self) -> (String, String) {
        let envelope = self.envelope();
        assert_eq!(envelope["status"], "error");
        let text = |key: &str| envelope["error"][key].as_str().unwrap().to_owned();
        (text("code"), text("message"))
    }

    pub fn warning_codes(&self) -> Vec<String> {
        let envelope = self.envelope();
        let warnings = envelope["warnings"].as_array().cloned().unwrap_or_default();
        warnings
            .iter()
            .map(|warning| warning["code"].as_str().unwrap().to_owned())
            .collect()
    }
}

impl Default for Fake {
    fn default() -> Self {
        Self::with_user(1000)
    }
}

impl Fake {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_user(effective_user_id: u32) -> Self {
        let captured = Arc::new(Capture::default());
        let signals = Arc::new(Interrupts::default());
        let scanner = Arc::new(Scanner {
            requests: Mutex::default(),
            reply: Mutex::new(Box::new(|_| Ok(complete(431_204)))),
        });
        let index = Arc::new(Index {
            queries: Mutex::default(),
            reply: Mutex::new(Box::new(|_| {
                Ok(EntryPage {
                    entries: vec![entry("9182", "/home/example/projects/node_modules")],
                    ..EntryPage::default()
                })
            })),
        });
        let store = Arc::new(Store(Mutex::new(vec![snapshot("snap-1")])));
        let inventory = Arc::new(Inventory(Mutex::new(InventoryResult {
            devices: Vec::new(),
            volumes: Vec::new(),
            filesystems: vec![Filesystem {
                id: "fs-259-2".into(),
                r#type: "ext4".into(),
                source: "/dev/nvme0n1p2".into(),
                mounts: vec![path("/"), path("/home")],
                total_bytes: 1_000_000_000_000,
                free_bytes: 500_000_000_000,
                available_bytes: 450_000_000_000,
                ..Filesystem::default()
            }],
            mount_points: vec![path("/"), path("/home")],
            unmounted: Vec::new(),
            warnings: Vec::new(),
            capability: capability(CapabilityStatus::Available, "Everything responded."),
        })));
        let footprints = Arc::new(Footprints::default());
        let detector = Detector::new(
            "cache.language",
            CapabilityStatus::Available,
            vec![
                finding(
                    "cache.language:cargo-registry",
                    "Cargo registry cache",
                    Some(7_314_112_512),
                ),
                finding(
                    "cache.language:firefox-profile",
                    "Firefox profile default-release",
                    None,
                ),
            ],
        );
        let missing = Detector::new(
            "diagnostic.open-deleted",
            CapabilityStatus::MissingTool,
            Vec::new(),
        );
        let files = Arc::new(ReportFiles::default());
        let actions = Arc::new(Actions {
            calls: Mutex::default(),
            interrupt_with: Mutex::default(),
            plan: unanswered(),
            apply: unanswered(),
            history: unanswered(),
            restore: unanswered(),
            find: unanswered(),
        });
        let admin = Arc::new(Mutex::new(Vec::new()));
        let settings = DashboardSettings {
            thresholds: AlertThresholds {
                space_percent: 90.0,
                inode_percent: 90.0,
            },
            units: Units::Iec,
        };
        let now = Timestamp::parse_iso("2026-09-29T08:15:04.117Z").unwrap();
        let dashboard = Arc::new(DashboardService::new(
            inventory.clone(),
            settings,
            Vec::new(),
        ));
        let explore = Arc::new(ExploreService::new(index.clone(), Some(Arc::new(Names))));
        let snapshots = Arc::new(SnapshotService::new(store.clone(), index.clone()));
        let footprint = Arc::new(FootprintService::new(
            vec![detector.clone(), missing],
            DiscoveryEnvironment {
                home: path("/home/example"),
                variables: BTreeMap::new(),
                user_id: 1000,
                now,
                stale_after_days: 180,
                app_image_roots: Vec::new(),
                artifact_directories: Vec::new(),
                large_log_bytes: 0,
                max_findings_per_provider: 100,
                rules: Vec::new(),
                paths: Arc::new(Nothing),
                tools: Arc::new(Nothing),
                index: Arc::new(Nothing),
            },
            footprints.clone(),
        ));
        let report = Arc::new(ReportService::new(ReportDependencies {
            dashboard: dashboard.clone(),
            snapshots: snapshots.clone(),
            explore: explore.clone(),
            footprint: footprint.clone(),
            files: files.clone(),
            effective_user_id,
        }));
        let excludes = vec![path("/proc")];
        let answers = admin.clone();
        let context = CliContext {
            version: "1.2.3".into(),
            output: captured.clone(),
            settings,
            dashboard,
            storage: StorageServices {
                scan: Arc::new(ScanService::new(
                    scanner.clone(),
                    ScanSettings {
                        cross_filesystems: false,
                        accounting: Accounting::Allocated,
                        excludes: excludes.clone(),
                        throttle_bytes_per_second: None,
                    },
                )),
                explore,
                snapshots,
                defaults: ScanDefaults {
                    accounting: Accounting::Allocated,
                    cross_filesystems: false,
                    excludes,
                    retention: RetentionLimits {
                        keep_latest: 20,
                        max_bytes: None,
                    },
                    ask_administrator: true,
                },
                find: FindDefaults {
                    stale_after_days: 180,
                },
            },
            footprint,
            actions: actions.clone(),
            report,
            signals: signals.clone(),
            notifications: None,
            timer: None,
            startup_warnings: Vec::new(),
            now: Arc::new(move || now),
            resolve_path: Arc::new(|given| path(if given == "." { PROJECTS } else { given })),
            interactive: false,
            progress: false,
            promptable: false,
            ask_admin: Arc::new(move |_, _| answers.lock().unwrap().remove(0)),
            launch_tui: Arc::new(|settings| Ok(if settings.units == Units::Si { 41 } else { 40 })),
        };
        Self {
            context,
            captured,
            signals,
            scanner,
            index,
            store,
            inventory,
            footprints,
            detector,
            files,
            actions,
            admin,
        }
    }

    pub fn try_run(&self, args: &[&str]) -> Result<Ran> {
        let args: Vec<String> = args.iter().map(|argument| (*argument).into()).collect();
        let status = run_cli(&args, &self.context);
        assert!(self.signals.0.lock().unwrap().is_none());
        let take = |text: &Mutex<String>| std::mem::take(&mut *text.lock().unwrap());
        Ok(Ran {
            out: take(&self.captured.out),
            err: take(&self.captured.err),
            status: status?,
        })
    }

    pub fn run(&self, args: &[&str]) -> Ran {
        self.try_run(args).unwrap()
    }

    pub fn store_only(&self, snapshots: Vec<SnapshotSummary>) {
        *self.store.0.lock().unwrap() = snapshots;
    }

    pub fn index_replies(
        &self,
        reply: impl Fn(&EntryQuery) -> Result<EntryPage> + Send + Sync + 'static,
    ) {
        *self.index.reply.lock().unwrap() = Box::new(reply);
    }

    pub fn last_query(&self) -> EntryQuery {
        self.index.queries.lock().unwrap().last().cloned().unwrap()
    }
}
