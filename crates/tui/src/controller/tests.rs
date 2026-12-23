use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use crossterm::event::{Event as Terminal, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use disktop_app::apply_action::{ApplyOutcome, ApplyRequest};
use disktop_app::dashboard::InventoryView;
use disktop_app::duplicates::{DecidedGroup, DuplicateOutcome};
use disktop_app::explore::{ExploreOutcome, ExplorePage, ExploreRequest};
use disktop_app::find::{FindKind, FindOutcome, FindRequest};
use disktop_app::footprint::{FootprintRequest, FootprintSummary};
use disktop_app::plan_action::{PlanOutcome, PlanRequest};
use disktop_app::scan::{ScanOutcome, ScanOverrides, ScanProgress, ScanSummary};
use disktop_app::snapshots::{
    ChangeKind, DiffOutcome, DirectoryChange, RecordedScope, SNAPSHOT_DIRECTORIES, SnapshotDiff,
};
use disktop_app::undo::UndoOutcome;
use disktop_core::domain::actions::{
    ActionOperation, ActionPermission, ActionState, Reversibility, SourceDisposition,
};
use disktop_core::domain::duplicates::{DuplicateFile, DuplicateGroup, KeepDecision};
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::findings::FindingCategory;
use disktop_core::domain::models::{
    Capability, CapabilityStatus, EntryKind, Filesystem, IndexedEntry, NotEntered,
    ScanCompleteness, StorageVolume, VolumeState, Warning,
};
use disktop_core::domain::paths::RawPath;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::JournalPage;
use disktop_core::ports::admin::{AdminAccess, AdminPort, AdminVerdict, Secret};
use disktop_core::ports::scan::{Accounting, EntrySort, ScanTotals, TypeTotal};
use disktop_core::ports::snapshots::{
    DirectorySummary, RetentionLimits, SnapshotScope, SnapshotSummary,
};
use disktop_core::{CancelToken, Error, Result};

use super::*;
use crate::services::Defaults;
use crate::state::{ExploreRow, PasswordPurpose, disk_rows};
use crate::theme::ColorDepth;
use crate::theme::Theme;
use crate::views::fixtures::{
    self, HOME, finding, findings, plan, records, render, result, state, summary,
};

const PATIENCE: Duration = Duration::from_secs(20);
const PROJECTS: &str = "/home/example/projects";

fn path(text: &str) -> RawPath {
    RawPath::from_utf8(text)
}

fn entry(name: &str, kind: EntryKind, bytes: u64) -> IndexedEntry {
    IndexedEntry {
        id: name.into(),
        parent_id: Some("41".into()),
        path: path(name),
        kind,
        device: 1,
        inode: 1,
        mount_id: "29".into(),
        link_count: 1,
        apparent_bytes: bytes,
        allocated_bytes: bytes,
        owner_id: 1000,
        modified_nanoseconds: 1,
        shared: false,
        child_entries: (kind == EntryKind::Directory).then_some(12),
        not_entered: None,
        broken: None,
    }
}

fn root_entry() -> IndexedEntry {
    IndexedEntry {
        id: "41".into(),
        parent_id: None,
        ..entry(PROJECTS, EntryKind::Directory, 90 << 30)
    }
}

fn children() -> Vec<IndexedEntry> {
    let below = |name: &str| format!("{PROJECTS}/{name}");
    vec![
        entry(&below("node_modules"), EntryKind::Directory, 18 << 30),
        entry(&below("android-sdk"), EntryKind::Directory, 12 << 30),
        entry(&below("disk.img"), EntryKind::File, 4 << 30),
        entry(&below("notes.txt"), EntryKind::File, 8192),
    ]
}

fn page(entries: Vec<IndexedEntry>) -> Result<ExploreOutcome> {
    Ok(ExploreOutcome::Page(ExplorePage {
        entries,
        ..ExplorePage::default()
    }))
}

fn answer(request: &ExploreRequest) -> Result<ExploreOutcome> {
    let filter = request.filter.clone().unwrap_or_default();
    if let Some(at) = filter.at_path {
        return page(vec![if at == path(PROJECTS) {
            root_entry()
        } else {
            entry(&at.display(), EntryKind::Directory, 1000)
        }]);
    }
    if request.include_type_totals {
        return Ok(ExploreOutcome::Page(ExplorePage {
            type_totals: Some(vec![TypeTotal {
                extension: "img".into(),
                entries: 1,
                allocated_bytes: 4 << 30,
                apparent_bytes: 4 << 30,
            }]),
            ..ExplorePage::default()
        }));
    }
    match filter.parent_id.as_deref() {
        Some("41") => page(children()),
        Some(_) => page(Vec::new()),
        None => page(children().split_off(2)),
    }
}

fn snapshot(id: &str, scanned_at: &str, bytes: u64) -> SnapshotSummary {
    SnapshotSummary {
        version: 1,
        id: id.into(),
        scan_id: format!("scan-{id}"),
        scanned_at: scanned_at.into(),
        scope: SnapshotScope {
            roots: vec![path(PROJECTS)],
            excludes: Vec::new(),
            accounting: Accounting::Allocated,
            cross_filesystems: false,
            max_depth: None,
            filesystems: vec!["fs".into()],
            same_filesystem_mounts: Some(true),
            administrator: false,
        },
        totals: ScanTotals {
            allocated_bytes: bytes,
            apparent_bytes: bytes,
            shared_bytes: 0,
        },
        completeness: complete(),
        directories: Vec::new(),
    }
}

fn complete() -> ScanCompleteness {
    ScanCompleteness {
        complete: true,
        scanned_entries: 1000,
        ..ScanCompleteness::default()
    }
}

fn cancelled() -> ScanCompleteness {
    ScanCompleteness {
        complete: false,
        warnings: vec![Warning::new("cancelled", "The scan was cancelled.")],
        ..complete()
    }
}

fn with_gaps() -> ScanCompleteness {
    ScanCompleteness {
        complete: false,
        inaccessible_directories: 7,
        warnings: vec![Warning::new(
            "unreadable",
            "7 directories could not be read.",
        )],
        ..complete()
    }
}

fn scanned(roots: &[RawPath], completeness: ScanCompleteness) -> Result<ScanOutcome> {
    Ok(ScanOutcome::Scanned(ScanSummary {
        scan_id: "scan-new".into(),
        accounting: Accounting::Allocated,
        roots: roots.to_vec(),
        completeness,
        totals: ScanTotals::default(),
        filesystems: Vec::new(),
        cross_filesystems: false,
        max_depth: None,
        administrator: false,
    }))
}

fn view() -> InventoryView {
    let mut view = state(Tab::Disks).disks.view;
    view.filesystems.push(Filesystem {
        source: "/dev/sdb1".into(),
        mounts: vec![path("/media/usb")],
        removable: true,
        ..Filesystem::default()
    });
    view.volumes.push(StorageVolume {
        id: "v".into(),
        device_path: "/dev/sdc2".into(),
        device_id: "sdc".into(),
        device_ids: vec!["sdc".into()],
        r#type: "part".into(),
        size_bytes: 1,
        filesystem_type: None,
        label: None,
        mounts: Vec::new(),
        state: VolumeState::Locked,
    });
    view
}

type Calls = Arc<Mutex<Vec<String>>>;
type Answer<Request, Reply> = Box<dyn Fn(&Request, &CancelToken) -> Result<Reply> + Send + Sync>;
type Progress<'a> = &'a mut dyn FnMut(ScanProgress);
type Scan =
    Box<dyn Fn(&[RawPath], Progress<'_>, &CancelToken) -> Result<ScanOutcome> + Send + Sync>;

struct Admin {
    calls: Calls,
    scan: AdminAccess,
    change: AdminAccess,
    gate: Option<CancelToken>,
}

impl Admin {
    fn verdict(&self, secret: &Secret, cancel: &CancelToken) -> AdminVerdict {
        if let Some(gate) = &self.gate {
            while !gate.is_cancelled() && !cancel.wait_timeout(Duration::from_millis(2)) {}
        }
        if cancel.is_cancelled() {
            AdminVerdict::Cancelled
        } else if secret.as_bytes() == b"secret" {
            AdminVerdict::Granted
        } else {
            AdminVerdict::Rejected("Wrong password. Try again.".into())
        }
    }

    fn call(&self, name: &str) {
        self.calls.lock().unwrap().push(name.into());
    }
}

impl AdminPort for Admin {
    fn access(&self, _: &CancelToken) -> AdminAccess {
        self.call("access");
        self.scan.clone()
    }

    fn unlock(&self, secret: &Secret, cancel: &CancelToken) -> AdminVerdict {
        self.call("unlock");
        self.verdict(secret, cancel)
    }

    fn confirm_access(&self, _: &CancelToken) -> AdminAccess {
        self.call("confirm-access");
        self.change.clone()
    }

    fn confirm(&self, secret: &Secret, cancel: &CancelToken) -> AdminVerdict {
        self.call("confirm");
        self.verdict(secret, cancel)
    }

    fn release(&self) {
        self.call("release");
    }
}

pub(crate) struct Fake {
    calls: Calls,
    defaults: Defaults,
    home: RawPath,
    admin: Arc<Admin>,
    snapshots: Vec<SnapshotSummary>,
    findings: FootprintSummary,
    inventory: Answer<(), InventoryView>,
    scan: Scan,
    page: Answer<ExploreRequest, ExploreOutcome>,
    find: Answer<FindRequest, FindOutcome>,
    diff: Answer<(String, String), DiffOutcome>,
    discover: Answer<(), ()>,
    plan: Answer<PlanRequest, PlanOutcome>,
    apply: Answer<ApplyRequest, ApplyOutcome>,
    now: fn() -> Timestamp,
}

pub(crate) fn panicking() -> Fake {
    Fake {
        now: || panic!("a fixture panics here"),
        ..fake()
    }
}

pub(crate) fn changing(done: CancelToken) -> (Controller, Sender<Event>, Receiver<Event>) {
    let mut bench = Bench::new(Fake {
        apply: Box::new(move |_, _| {
            hold(&done);
            Ok(applied())
        }),
        ..fake()
    });
    bench.press("4 c y").write("secret").tap("Enter");
    bench.until_called("apply");
    let sender = bench.controller.events.clone();
    (bench.controller, sender, bench.events)
}

pub(crate) fn fake() -> Fake {
    let calls = Calls::default();
    Fake {
        defaults: Defaults {
            excludes: Vec::new(),
            retention: RetentionLimits {
                keep_latest: 20,
                max_bytes: None,
            },
            stale_after_days: 183,
            ask_administrator: true,
        },
        home: path(HOME),
        admin: Arc::new(Admin {
            calls: calls.clone(),
            scan: AdminAccess::Ready,
            change: AdminAccess::NeedsPassword,
            gate: None,
        }),
        calls,
        snapshots: vec![snapshot("1", "2026-10-03T08:00:00.000Z", 90 << 30)],
        findings: summary(findings()),
        inventory: Box::new(|(), _| Ok(view())),
        scan: Box::new(|roots, on_progress, _| {
            on_progress(ScanProgress {
                scanned_entries: 1000,
                ..ScanProgress::default()
            });
            scanned(roots, complete())
        }),
        page: Box::new(|request, _| answer(request)),
        find: Box::new(|request, _| {
            Ok(if request.kind == FindKind::Duplicates {
                duplicates(Vec::new())
            } else {
                FindOutcome::Found {
                    entries: Vec::new(),
                    next_cursor: None,
                }
            })
        }),
        diff: Box::new(|_, _| Ok(DiffOutcome::Missing { id: "x".into() })),
        discover: Box::new(|(), _| Ok(())),
        plan: Box::new(|request, _| Ok(PlanOutcome::Planned(planned(request)))),
        apply: Box::new(|_, _| Ok(applied())),
        now: fixtures::now,
    }
}

fn duplicates(groups: Vec<DecidedGroup>) -> FindOutcome {
    FindOutcome::Duplicates(DuplicateOutcome::Found {
        groups,
        reclaimable_bytes: 0,
        complete: true,
        warnings: Vec::new(),
        candidates_read: 0,
        files_hashed: 0,
    })
}

fn applied() -> ApplyOutcome {
    ApplyOutcome::Applied {
        plan: plan(),
        result: result(ActionState::Complete),
        observed_free_space_change: Some(0),
        notes: Vec::new(),
    }
}

fn planned(request: &PlanRequest) -> disktop_core::domain::actions::ActionPlan {
    let subject = match (&request.finding_id, &request.path) {
        (Some(id), _) => id.clone(),
        (None, path) => path.as_ref().unwrap().display(),
    };
    let reversible = match request.source_disposition {
        None => request.operation == ActionOperation::Trash,
        Some(disposition) => disposition == SourceDisposition::Trash,
    };
    disktop_core::domain::actions::ActionPlan {
        id: format!("{}:{subject}", request.operation.as_str()),
        operation: request.operation,
        scope_summary: subject,
        reversibility: if reversible {
            Reversibility::UndoFromTrash
        } else {
            Reversibility::Irreversible
        },
        destination: request.destination.clone(),
        source_disposition: request.source_disposition,
        ..plan()
    }
}

impl Fake {
    fn call(&self, text: impl Into<String>) {
        self.calls.lock().unwrap().push(text.into());
    }
}

impl Services for Fake {
    fn inventory(&self, cancel: &CancelToken) -> Result<InventoryView> {
        self.call("inventory");
        (self.inventory)(&(), cancel)
    }

    fn scan(
        &self,
        roots: &[RawPath],
        overrides: &ScanOverrides,
        on_progress: &mut dyn FnMut(ScanProgress),
        cancel: &CancelToken,
    ) -> Result<ScanOutcome> {
        let names: Vec<String> = roots.iter().map(RawPath::display).collect();
        let access = if overrides.admin { "admin" } else { "user" };
        self.call(format!("scan {access} {}", names.join(" ")));
        let mut outcome = (self.scan)(roots, on_progress, cancel)?;
        if let ScanOutcome::Scanned(summary) = &mut outcome {
            summary.administrator = overrides.admin;
        }
        Ok(outcome)
    }

    fn record(
        &self,
        summary: &ScanSummary,
        _: &RecordedScope,
        cancel: &CancelToken,
    ) -> Result<SnapshotSummary> {
        assert!(!cancel.is_cancelled(), "a stopped scan is still recorded");
        self.call(format!("record {}", summary.scan_id));
        Ok(snapshot("new", "2026-10-03T10:00:00.000Z", 1))
    }

    fn snapshots(&self, _: &CancelToken) -> Result<Vec<SnapshotSummary>> {
        Ok(self.snapshots.clone())
    }

    fn diff(&self, earlier: &str, later: &str, cancel: &CancelToken) -> Result<DiffOutcome> {
        self.call(format!("diff {earlier} {later}"));
        (self.diff)(&(earlier.into(), later.into()), cancel)
    }

    fn prune(&self, _: &RetentionLimits) -> Result<usize> {
        Ok(0)
    }

    fn page(&self, request: &ExploreRequest, cancel: &CancelToken) -> Result<ExploreOutcome> {
        let filter = request.filter.clone().unwrap_or_default();
        self.call(
            match (&filter.at_path, &filter.parent_id, &filter.under_path) {
                (Some(at), ..) => format!("page at {}", at.display()),
                (_, Some(parent), _) => {
                    let sort = request.sort.map_or("", EntrySort::as_str);
                    let cursor = request.cursor.as_deref().unwrap_or("start");
                    format!("page in {parent} {sort} {cursor}")
                }
                (_, _, Some(_)) if request.include_type_totals => "page types".into(),
                _ => format!(
                    "page under {:?} {:?} {:?} {:?}",
                    filter.kinds,
                    filter.name_contains,
                    filter.extension,
                    filter.min_allocated_bytes
                ),
            },
        );
        (self.page)(request, cancel)
    }

    fn find(&self, request: &FindRequest, cancel: &CancelToken) -> Result<FindOutcome> {
        self.call(format!("find {}", request.kind.as_str()));
        (self.find)(request, cancel)
    }

    fn discover(&self, _: &FootprintRequest, cancel: &CancelToken) -> Result<FootprintSummary> {
        self.call("discover");
        (self.discover)(&(), cancel)?;
        Ok(self.findings.clone())
    }

    fn plan(&self, request: &PlanRequest, cancel: &CancelToken) -> Result<PlanOutcome> {
        let planned = planned(request);
        let mut text = format!("plan {}", planned.id);
        for path in [
            &request.destination,
            &request.keep_path,
            &request.replace_path,
        ] {
            text.push_str(&format!(
                " {}",
                path.as_ref().map_or("-".into(), RawPath::display)
            ));
        }
        if let Some(disposition) = request.source_disposition {
            text.push_str(&format!(" {}", disposition.as_str()));
        }
        self.call(text);
        (self.plan)(request, cancel)
    }

    fn apply(&self, request: &ApplyRequest, cancel: &CancelToken) -> Result<ApplyOutcome> {
        assert!(request.confirmed && !request.interactive);
        let permanent = if request.acknowledge_permanent {
            " permanent"
        } else {
            ""
        };
        self.call(format!("apply {}{permanent}", request.plan_id));
        (self.apply)(request, cancel)
    }

    fn history(&self, _: Option<&str>, _: usize, _: &CancelToken) -> Result<JournalPage> {
        self.call("history");
        Ok(JournalPage {
            records: records(),
            ..JournalPage::default()
        })
    }

    fn restore(&self, journal_id: &str, _: &CancelToken) -> Result<UndoOutcome> {
        self.call(format!("restore {journal_id}"));
        Ok(UndoOutcome::Restored {
            record: records()[0].clone(),
            result: result(ActionState::Complete),
            notes: Vec::new(),
        })
    }

    fn admin(&self) -> Arc<dyn AdminPort> {
        self.admin.clone()
    }

    fn defaults(&self) -> &Defaults {
        &self.defaults
    }

    fn home(&self) -> &RawPath {
        &self.home
    }

    fn now(&self) -> Timestamp {
        (self.now)()
    }
}

struct Bench {
    controller: Controller,
    events: Receiver<Event>,
    calls: Calls,
}

impl Bench {
    fn new(fake: Fake) -> Self {
        let calls = fake.calls.clone();
        let state = AppState::new(view(), Units::Iec, 183);
        let (sender, events) = channel();
        let mut controller = Controller::new(Arc::new(fake), state, sender);
        controller.confirm_delay = Duration::ZERO;
        controller.start();
        let mut bench = Self {
            controller,
            events,
            calls,
        };
        bench.idle();
        bench
    }

    fn until(&mut self, done: impl Fn(&Controller) -> bool) {
        while !done(&self.controller) {
            match self.events.recv_timeout(PATIENCE) {
                Ok(Event::Task(message)) => self.controller.task(message),
                _ => panic!("nothing more happened"),
            }
        }
    }

    fn until_called(&mut self, call: &str) {
        let since = Instant::now();
        while self.count(call) == 0 {
            assert!(since.elapsed() < PATIENCE, "{call} never happened");
            if let Ok(Event::Task(message)) = self.events.recv_timeout(Duration::from_millis(1)) {
                self.controller.task(message);
            }
        }
    }

    fn idle(&mut self) {
        self.until(|controller| controller.tasks.is_empty());
    }

    fn tap(&mut self, name: &str) -> &mut Self {
        let key = match name {
            "Up" => Key::Up,
            "Down" => Key::Down,
            "PageDown" => Key::PageDown,
            "BackTab" => Key::BackTab,
            "Backspace" => Key::Backspace,
            "Ctrl+C" => Key::Ctrl('c'),
            name => named_key(name).unwrap_or_else(|| panic!("no key {name}")),
        };
        self.controller.key(key);
        self
    }

    fn press(&mut self, keys: &str) -> &mut Self {
        for key in keys.split_whitespace() {
            self.tap(key);
            self.idle();
        }
        self
    }

    fn write(&mut self, text: &str) -> &mut Self {
        self.controller.terminal(Terminal::Paste(text.into()));
        self
    }

    fn password(&mut self, text: &str) -> &mut Self {
        assert!(
            self.popup().is_some(),
            "no password was asked for: {:?}",
            self.state().dialog
        );
        for character in text.chars() {
            self.tap(&character.to_string());
        }
        self.press("Enter")
    }

    fn state(&self) -> &AppState {
        &self.controller.state
    }

    fn dialog(&self) -> &str {
        match &self.state().dialog {
            None => "none",
            Some(Dialog::Picker(_)) => "picker",
            Some(Dialog::Review(_)) => "review",
            Some(Dialog::Destination(_)) => "destination",
            Some(Dialog::Password(_)) => "password",
            Some(Dialog::TypeYes(_)) => "type-yes",
            Some(Dialog::Applied { .. }) => "applied",
            Some(Dialog::UndoConfirm { .. }) => "undo-confirm",
            Some(Dialog::Undone { .. }) => "undone",
            Some(Dialog::Refused { .. }) => "refused",
            Some(Dialog::Unavailable { .. }) => "unavailable",
            Some(Dialog::Finding { .. }) => "finding",
        }
    }

    fn popup(&self) -> Option<&crate::state::PasswordPopup> {
        match &self.state().dialog {
            Some(Dialog::Password(popup)) => Some(popup),
            _ => None,
        }
    }

    fn review(&self) -> &crate::state::Review {
        match &self.state().dialog {
            Some(Dialog::Review(review)) => review,
            other => panic!("no review: {other:?}"),
        }
    }

    fn destination(&self) -> &crate::state::DestinationDialog {
        match &self.state().dialog {
            Some(Dialog::Destination(dialog)) => dialog,
            other => panic!("no destination: {other:?}"),
        }
    }

    fn notice(&self) -> &str {
        self.state()
            .notice
            .as_ref()
            .map_or("", |notice| &notice.text)
    }

    fn calls(&self, prefix: &str) -> Vec<String> {
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .filter(|call| call.starts_with(prefix))
            .cloned()
            .collect()
    }

    fn count(&self, prefix: &str) -> usize {
        self.calls(prefix).len()
    }
}

fn bench() -> Bench {
    Bench::new(fake())
}

fn gate() -> (CancelToken, CancelToken) {
    let gate = CancelToken::new();
    (gate.clone(), gate)
}

fn hold(gate: &CancelToken) {
    assert!(gate.wait_timeout(PATIENCE), "the gate never opened");
}

fn waits_for_cancel<Request, Reply>(
    reply: impl Fn(&Request) -> Result<Reply> + Send + Sync + 'static,
) -> Answer<Request, Reply> {
    Box::new(move |request, cancel| {
        hold(cancel);
        reply(request)
    })
}

#[test]
fn vim_keys_and_arrows_never_pass_either_end() {
    let mut bench = bench();
    let last = disk_rows(&view()).len() - 1;
    assert_eq!(bench.press("j j Down j j").state().disks.selected, last);
    assert_eq!(bench.press("k Up k k k").state().disks.selected, 0);
    assert_eq!(bench.press("G").state().disks.selected, last);
    assert_eq!(bench.press("g").state().disks.selected, 0);
}

#[test]
fn enter_on_an_unmounted_partition_explains_how_to_mount_it() {
    let mut bench = bench();
    bench.press("G Enter");
    assert_eq!(bench.state().tab, Tab::Disks);
    assert!(bench.notice().contains("/dev/sdc2 is not mounted"));
    assert!(bench.notice().contains("Unlock and mount"));
    assert_eq!(bench.dialog(), "none");
}

#[test]
fn tabs_switch_by_number_by_tab_and_by_h_and_l_outside_explore() {
    let mut bench = bench();
    for (key, tab) in [
        ("6", Tab::History),
        ("Tab", Tab::Disks),
        ("l", Tab::Explore),
        ("BackTab", Tab::Disks),
    ] {
        assert_eq!(bench.press(key).state().tab, tab, "{key}");
    }
}

#[test]
fn explore_looks_up_exactly_the_root_and_then_its_children() {
    let mut bench = bench();
    bench.press("2");
    let pages = bench.calls("page");
    assert_eq!(pages[0], format!("page at {PROJECTS}"));
    assert_eq!(pages[1], "page in 41 allocated start");
    assert_eq!(bench.state().explore.rows.len(), children().len());
    assert_eq!(bench.state().explore.directory.as_ref().unwrap().id, "41");
    assert!(bench.state().explore.type_totals.is_some());
}

#[test]
fn going_back_up_restores_the_cursor() {
    let mut bench = bench();
    bench.press("2 j Enter");
    assert_eq!(
        bench.calls("page at").last().unwrap(),
        &format!("page at {PROJECTS}/android-sdk")
    );
    assert_eq!(bench.state().explore.trail.len(), 1);
    bench.press("h");
    assert_eq!(bench.state().explore.trail.len(), 0);
    assert_eq!(bench.state().explore.selected, 1);
    bench.press("Enter Esc");
    assert_eq!(bench.state().explore.selected, 1);
    assert_eq!(bench.controller.place(), Some(path(PROJECTS)));
    let pages = bench.count("page");
    bench.press("Esc");
    assert_eq!((bench.count("page"), bench.notice()), (pages, ""));
}

#[test]
fn going_up_after_a_stopped_way_up_skips_no_directory() {
    let stuck = Arc::new(AtomicBool::new(false));
    let held = stuck.clone();
    let mut bench = Bench::new(Fake {
        page: Box::new(move |request, cancel| {
            if held.load(Ordering::SeqCst) {
                hold(cancel);
                return Err(Error::Cancelled);
            }
            let filter = request.filter.clone().unwrap_or_default();
            match filter.parent_id {
                Some(parent) if parent != "41" => page(vec![entry(
                    &format!("{parent}/in"),
                    EntryKind::Directory,
                    1,
                )]),
                _ => answer(request),
            }
        }),
        ..fake()
    });
    bench.press("2 j Enter");
    let above = bench.controller.place().unwrap();
    bench.press("Enter");
    let deep = bench.controller.place();
    assert_eq!(deep, Some(path(&format!("{}/in", above.display()))));
    stuck.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        bench.tap("h").press("Esc");
        assert_eq!(bench.controller.place(), deep);
        assert_eq!(
            bench.calls("page at").last().unwrap(),
            &format!("page at {}", above.display())
        );
    }
    stuck.store(false, Ordering::SeqCst);
    bench.tap("h").press("h");
    assert_eq!(bench.controller.place(), Some(path(PROJECTS)));
}

#[test]
fn a_stale_index_is_explained_in_its_own_words() {
    let said = "That path is not in this scan. Scan it before exploring it.";
    let mut bench = Bench::new(Fake {
        page: Box::new(move |request, _| {
            if request.filter.clone().unwrap_or_default().at_path.is_some() {
                return answer(request);
            }
            Err(Error::StaleScanIndex {
                scan_id: request.scan_id.clone(),
                message: said.into(),
            })
        }),
        ..fake()
    });
    for keys in ["2", "f f Enter"] {
        bench.press(keys);
        assert_eq!(
            bench.state().explore.empty,
            Some(format!("{said} Press S to scan again.")),
            "{keys}"
        );
    }
}

#[test]
fn an_index_row_for_another_path_is_not_taken_as_the_directory() {
    let mut bench = Bench::new(Fake {
        page: Box::new(|_, _| page(vec![children().remove(0)])),
        ..fake()
    });
    bench.press("2");
    assert!(bench.state().explore.rows.is_empty());
    assert!(
        bench
            .state()
            .explore
            .empty
            .as_ref()
            .unwrap()
            .contains("not in this scan")
    );
}

#[test]
fn a_path_missing_from_the_index_replaces_the_previous_directory() {
    let root = SnapshotSummary {
        scope: SnapshotScope {
            roots: vec![path("/")],
            ..snapshot("1", "", 0).scope
        },
        ..snapshot("1", "2026-10-03T08:00:00.000Z", 1)
    };
    let mut bench = Bench::new(Fake {
        snapshots: vec![root],
        page: Box::new(
            |request, _| match request.filter.clone().unwrap_or_default().at_path {
                Some(at) if at == path("/media/usb") => page(Vec::new()),
                _ => answer(request),
            },
        ),
        ..fake()
    });
    bench.press("2 1 j Enter");
    assert!(bench.state().explore.directory.is_none());
    assert_eq!(bench.controller.place(), Some(path("/media/usb")));
    bench.press("S");
    let Some(Dialog::Picker(picker)) = &bench.state().dialog else {
        panic!("no picker")
    };
    let last = &picker.items.last().unwrap().choice;
    assert_eq!(
        *last,
        Choice::Scan(crate::state::ScanScope::Directory(path("/media/usb")))
    );
}

#[test]
fn sort_finders_and_the_filter_become_index_queries() {
    let mut bench = bench();
    bench.press("2 s s Enter");
    assert_eq!(bench.state().explore.sort, EntrySort::Apparent);
    assert_eq!(
        bench.calls("page in").last().unwrap(),
        "page in 41 apparent start"
    );
    bench.press("f f Enter");
    assert_eq!(bench.state().explore.mode, ExploreMode::Largest);
    assert!(bench.calls("page under").last().unwrap().contains("[File]"));
    bench.press("f f Enter");
    assert_eq!(bench.state().explore.mode, ExploreMode::Duplicates);
    assert_eq!(bench.count("find duplicates"), 1);
    bench.press("Esc");
    assert_eq!(bench.state().explore.mode, ExploreMode::Browse);
    bench.press("/").write("log >1MiB").press("Enter");
    assert_eq!(bench.state().explore.mode, ExploreMode::Search);
    let search = bench.calls("page under").pop().unwrap();
    assert!(
        search.contains("\"log\"") && search.contains("1048576"),
        "{search}"
    );
    bench.press("/ Ctrl+U Enter");
    assert_eq!(bench.state().explore.mode, ExploreMode::Browse);
}

#[test]
fn a_filter_that_means_nothing_is_refused_on_the_prompt() {
    let mut bench = bench();
    bench.press("2");
    let before = bench.count("page");
    bench.press("/").write("type:x").press("Enter");
    let prompt = bench.state().prompt.as_ref().unwrap();
    assert!(prompt.error.as_ref().unwrap().contains("not a kind"));
    assert_eq!(bench.count("page"), before);
    bench.press("Esc");
    assert!(bench.state().prompt.is_none());
}

#[test]
fn a_file_type_is_picked_from_the_totals_and_never_restarts_a_duplicate_search() {
    let mut bench = bench();
    bench.press("2 t t Enter");
    assert_eq!(bench.state().explore.mode, ExploreMode::Search);
    assert!(
        bench
            .calls("page under")
            .last()
            .unwrap()
            .contains("\"img\"")
    );
    bench.press("f f f Enter");
    assert_eq!(bench.count("find duplicates"), 1);
    bench.press("t Esc");
    assert_eq!(bench.count("find duplicates"), 1);
}

#[test]
fn no_single_key_applies_or_restores_anything() {
    let keys =
        "j k h l g G Enter Backspace d D x X c u s S f t r p n o U A y Esc Space Tab 1 2 3 4 5 6";
    for tab in ["1", "2", "3", "4", "5", "6"] {
        for key in keys.split_whitespace() {
            let mut bench = bench();
            bench.press(tab).press(key);
            assert_eq!(
                bench.count("apply") + bench.count("restore"),
                0,
                "{key} in tab {tab}"
            );
        }
    }
}

#[test]
fn a_review_asks_for_the_password_and_only_then_applies() {
    let mut bench = bench();
    bench.press("3 c");
    assert_eq!(bench.count("plan"), 1);
    let id = bench.review().plans[0].id.clone();
    bench.press("Enter n");
    assert_eq!(bench.dialog(), "none");
    bench.press("c y");
    assert_eq!(bench.dialog(), "password");
    assert_eq!(bench.count("apply"), 0);
    bench.password("secret");
    assert_eq!(bench.calls("apply"), [format!("apply {id}")]);
    assert_eq!(bench.dialog(), "applied");
    assert!(!bench.controller.holds_password());
}

#[test]
fn an_irreversible_plan_needs_yes_typed_before_the_password() {
    let mut bench = bench();
    bench.press("4 c o o Enter");
    assert_eq!(bench.review().operation(), Some(ActionOperation::Permanent));
    bench.press("y Enter Backspace y e p Enter");
    assert_eq!(bench.dialog(), "review");
    bench.press("Ctrl+U y e s Enter");
    assert_eq!(bench.dialog(), "password");
    assert_eq!(bench.count("apply"), 0);
    bench.password("secret");
    assert!(bench.calls("apply")[0].ends_with(" permanent"));
}

#[test]
fn a_wrong_password_asks_again_and_the_right_one_goes_on() {
    let mut bench = bench();
    bench.press("4 c y").password("wrong");
    let popup = bench.popup().unwrap();
    assert_eq!(popup.message.as_deref(), Some("Wrong password. Try again."));
    assert_eq!((popup.characters, popup.checking), (0, false));
    assert!(!bench.controller.holds_password());
    assert_eq!(bench.count("apply"), 0);
    bench.tap("s");
    assert_eq!(bench.popup().unwrap().message, None);
    bench.password("ecret");
    assert_eq!(bench.count("apply"), 1);
    assert_eq!(bench.count("confirm-access"), 1);
    assert_eq!(bench.calls("confirm").len() - 1, 2);
}

#[test]
fn every_change_asks_again_however_soon_after_the_last() {
    let mut bench = bench();
    bench.press("4 c y").password("secret");
    bench.press("Esc c y");
    assert_eq!(bench.dialog(), "password");
    bench.password("secret").press("Esc 6 u y");
    assert_eq!(bench.dialog(), "password");
    assert_eq!(bench.count("restore"), 0);
    bench.password("secret");
    assert_eq!(bench.count("confirm-access"), 3);
    assert_eq!((bench.count("apply"), bench.count("restore")), (2, 1));
    assert_eq!(bench.count("unlock") + bench.count("access"), 0);
}

#[test]
fn an_account_without_a_password_types_yes_instead() {
    for access in [
        AdminAccess::Ready,
        AdminAccess::Unavailable("sudo is not installed.".into()),
    ] {
        let mut fake = fake();
        Arc::get_mut(&mut fake.admin).unwrap().change = access;
        let mut bench = Bench::new(fake);
        bench.press("4 c y");
        assert_eq!(bench.dialog(), "type-yes");
        bench.press("y Enter");
        assert_eq!((bench.dialog(), bench.count("apply")), ("type-yes", 0));
        bench.press("Ctrl+U y e s Enter");
        assert_eq!((bench.dialog(), bench.count("apply")), ("applied", 1));
        bench.press("Esc c y Esc");
        assert_eq!((bench.dialog(), bench.count("apply")), ("none", 1));
        assert_eq!(bench.notice(), "Nothing was changed.");
    }
}

#[test]
fn a_manager_command_gets_its_ticket_only_after_a_fresh_confirmation() {
    let mut bench = Bench::new(Fake {
        plan: Box::new(|request, _| {
            Ok(PlanOutcome::Planned(
                disktop_core::domain::actions::ActionPlan {
                    permission: ActionPermission::ManagerPrivilege,
                    ..planned(request)
                },
            ))
        }),
        ..fake()
    });
    bench.press("4 c y").password("wrong");
    assert_eq!(bench.count("unlock"), 0);
    bench.password("secret");
    assert_eq!((bench.count("unlock"), bench.count("apply")), (1, 1));
}

fn needs_password() -> Fake {
    let mut fake = fake();
    Arc::get_mut(&mut fake.admin).unwrap().scan = AdminAccess::NeedsPassword;
    fake
}

#[test]
fn a_scan_asks_once_and_runs_with_access() {
    let mut bench = Bench::new(needs_password());
    bench.press("S Enter");
    assert_eq!(bench.popup().unwrap().purpose, PasswordPurpose::Scan);
    assert_eq!(bench.count("scan"), 0);
    bench.password("secret");
    assert_eq!(bench.calls("scan"), ["scan admin /"]);
    assert_eq!((bench.count("unlock"), bench.count("confirm")), (1, 0));
    assert_eq!(bench.count("record"), 1);
    assert_eq!(bench.dialog(), "none");
}

#[test]
fn esc_at_the_password_scans_without_access_and_offers_it_again() {
    let mut fake = needs_password();
    let mut read = snapshot("1", "2026-10-03T08:00:00.000Z", 1);
    read.completeness = with_gaps();
    fake.snapshots = vec![read];
    fake.scan = Box::new(|roots, _, _| scanned(roots, with_gaps()));
    let mut bench = Bench::new(fake);
    bench.press("2 S j Enter").tap("s").tap("e");
    assert!(bench.controller.holds_password());
    bench.press("Esc");
    assert!(!bench.controller.holds_password());
    assert_eq!(bench.calls("scan"), [format!("scan user {HOME}")]);
    assert!(
        bench.notice().contains("7 directories left out"),
        "{}",
        bench.notice()
    );
    assert!(bench.notice().contains("Press A"));
    bench.press("A").password("secret");
    assert_eq!(bench.calls("scan")[1], format!("scan admin {PROJECTS}"));
}

#[test]
fn a_scan_without_sudo_says_so_once_and_a_configured_never_does_not_ask() {
    let mut without = fake();
    Arc::get_mut(&mut without.admin).unwrap().scan =
        AdminAccess::Unavailable("sudo is not installed.".into());
    let (open, opened) = gate();
    without.scan = Box::new(move |roots, _, _| {
        hold(&opened);
        scanned(roots, complete())
    });
    let mut bench = Bench::new(without);
    bench.press("S").tap("Enter");
    bench.until_called("scan");
    assert!(
        bench.notice().contains("sudo is not installed"),
        "{}",
        bench.notice()
    );
    open.cancel();
    bench.idle();
    bench.press("S Enter");
    assert!(bench.notice().starts_with("Scanned"));
    assert_eq!(bench.calls("scan"), ["scan user /", "scan user /"]);

    let mut never = needs_password();
    never.defaults.ask_administrator = false;
    let mut bench = Bench::new(never);
    bench.press("S Enter");
    assert_eq!(bench.calls("scan"), ["scan user /"]);
    assert_eq!(bench.count("access"), 0);
}

#[test]
fn a_scan_whose_administrator_engine_does_not_start_runs_without_it() {
    for status in [
        CapabilityStatus::PermissionDenied,
        CapabilityStatus::MissingTool,
        CapabilityStatus::UnsupportedKernel,
    ] {
        let mut refused = fake();
        let (open, opened) = gate();
        let first = AtomicBool::new(true);
        refused.scan = Box::new(move |roots, _, _| {
            if first.swap(false, Ordering::SeqCst) {
                return Ok(ScanOutcome::Unavailable(Capability {
                    status,
                    explanation: "sudo: a password is required".into(),
                }));
            }
            hold(&opened);
            scanned(roots, with_gaps())
        });
        let mut bench = Bench::new(refused);
        bench.press("S").tap("Enter");
        if status == CapabilityStatus::UnsupportedKernel {
            bench.idle();
            assert_eq!(bench.dialog(), "unavailable");
            assert_eq!(bench.calls("scan"), ["scan admin /"]);
            continue;
        }
        bench.until(|controller| {
            let scan = &controller.state.explore.scan;
            scan.as_ref().is_some_and(|scan| !scan.administrator)
        });
        assert!(bench.notice().contains("sudo: a password is required"));
        open.cancel();
        bench.idle();
        assert_eq!(bench.dialog(), "none");
        assert_eq!(bench.calls("scan"), ["scan admin /", "scan user /"]);
        assert!(bench.notice().contains("Press A"), "{}", bench.notice());
    }
}

#[test]
fn the_password_is_wiped_on_every_way_out() {
    for way in ["Esc", "Ctrl+C", "Ctrl+U"] {
        let mut bench = bench();
        bench.press("4 c y").write("secret");
        assert!(bench.controller.holds_password());
        assert_eq!(bench.popup().unwrap().characters, 6);
        bench.press(way);
        assert!(!bench.controller.holds_password(), "{way}");
        assert_eq!(bench.count("apply") + bench.count("confirm") - 1, 0);
        assert_eq!(bench.controller.exit(), None);
    }
    let mut bench = bench();
    bench.press("4 c y").write("secret");
    let Bench {
        controller, events, ..
    } = &mut bench;
    controller.shutdown(events, Duration::ZERO, |_| {});
    assert!(!bench.controller.holds_password());
}

#[test]
fn a_pasted_password_does_not_submit_and_never_reaches_the_state() {
    let mut bench = bench();
    bench.press("4 c y").write("secret\n");
    assert_eq!(bench.dialog(), "password");
    assert_eq!(bench.count("confirm"), 1);
    assert!(!format!("{:?}", bench.state()).contains("secret"));
    bench.press("Enter");
    assert_eq!(bench.count("apply"), 1);
}

#[test]
fn esc_while_sudo_checks_cancels_and_changes_nothing() {
    let mut fake = fake();
    let (open, opened) = gate();
    Arc::get_mut(&mut fake.admin).unwrap().gate = Some(opened);
    let mut bench = Bench::new(fake);
    bench.press("4 c y").write("secret").tap("Enter");
    assert!(bench.popup().unwrap().checking);
    bench.tap("x");
    assert!(!bench.controller.holds_password());
    bench.press("Esc");
    open.cancel();
    bench.idle();
    assert_eq!((bench.dialog(), bench.count("apply")), ("none", 0));
}

#[test]
fn the_popup_never_opens_over_a_running_change() {
    let (open, opened) = gate();
    let mut fake = needs_password();
    fake.apply = Box::new(move |_, _| {
        hold(&opened);
        Ok(applied())
    });
    let mut bench = Bench::new(fake);
    bench.press("4 c y").write("secret").tap("Enter");
    bench.until_called("apply");
    bench.tap("1").tap("S").tap("Enter");
    bench.until(|controller| controller.tasks.newest(&[TaskKind::Access]).is_none());
    assert_eq!(bench.dialog(), "none");
    assert!(
        bench.notice().contains("change is running"),
        "{}",
        bench.notice()
    );
    bench.tap("6");
    bench.until(|controller| controller.state.history.loaded);
    bench.tap("u").tap("y");
    assert_ne!(bench.dialog(), "password");
    open.cancel();
    bench.idle();
    assert_eq!(
        (bench.dialog(), bench.count("scan"), bench.count("restore")),
        ("applied", 0, 0)
    );
}

fn apply_waits() -> Fake {
    Fake {
        apply: waits_for_cancel(|_| Ok(applied())),
        ..fake()
    }
}

#[test]
fn esc_stops_a_change_after_its_item_and_q_cannot_leave() {
    let mut bench = Bench::new(apply_waits());
    bench.press("4 c y").write("secret").tap("Enter");
    bench.until_called("apply");
    bench.tap("q");
    assert_eq!(bench.controller.exit(), None);
    assert!(bench.notice().contains("action is running"));
    bench.press("Esc");
    assert_eq!(bench.dialog(), "applied");
}

#[test]
fn ctrl_c_leaves_with_130_and_shutdown_waits_for_the_change() {
    let mut bench = Bench::new(apply_waits());
    bench.press("4 c y").write("secret").tap("Enter");
    bench.until_called("apply");
    bench.tap("Ctrl+C");
    assert_eq!(bench.controller.exit(), Some(130));
    let Bench {
        controller, events, ..
    } = &mut bench;
    controller.shutdown(events, Duration::ZERO, |_| {});
    assert_eq!(bench.dialog(), "applied");
    assert!(!bench.controller.active());
}

#[test]
fn a_refused_plan_is_shown_and_nothing_is_applied() {
    let mut bench = Bench::new(Fake {
        plan: Box::new(|_, _| {
            Ok(PlanOutcome::Refused(OperationFailure::new(
                OperationFailureCode::ProtectedPath,
                "/etc is a protected root.",
            )))
        }),
        ..fake()
    });
    assert_eq!(bench.press("4 c").dialog(), "refused");
    assert_eq!(bench.press("y").count("apply"), 0);
}

#[test]
fn several_checked_findings_are_reviewed_and_applied_together() {
    let mut bench = Bench::new(Fake {
        apply: Box::new(|request, _| {
            if request.plan_id.contains("pip") {
                Err(Error::Internal("the engine went away".into()))
            } else {
                Ok(applied())
            }
        }),
        ..fake()
    });
    bench.press("3 Space j Space j Space c");
    assert_eq!(bench.review().plans.len(), 3);
    bench.press("y").password("secret");
    let Some(Dialog::Applied { outcomes, .. }) = &bench.state().dialog else {
        panic!("no result")
    };
    let [ApplyOutcome::Applied { .. }, ApplyOutcome::Refused(rest)] = outcomes.as_slice() else {
        panic!("{outcomes:?}")
    };
    assert!(rest.message.starts_with("Not started"));
    assert_eq!(bench.count("apply"), 2);
    assert!(bench.notice().contains("the engine went away"));
    assert_eq!(bench.count("confirm-access"), 1);
}

#[test]
fn a_checked_directory_covers_what_is_checked_inside_it() {
    let targets = [PROJECTS, "/home/example/projects/a", "/home/example/other"]
        .map(|text| crate::state::PlanTarget::Path(path(text)));
    let kept = changes::outermost(targets.to_vec());
    assert_eq!(kept, [targets[0].clone(), targets[2].clone()]);
}

#[test]
fn undo_needs_its_own_confirmation_and_an_uncertain_record_is_refused() {
    let mut bench = bench();
    assert_eq!(bench.press("6 u").dialog(), "undo-confirm");
    assert_eq!(bench.press("Esc").count("restore"), 0);
    bench.press("u y").password("secret");
    assert_eq!(bench.calls("restore"), ["restore journal-20261003-0001"]);
    assert_eq!(bench.dialog(), "undone");
    bench.press("Esc j u");
    assert_eq!(bench.dialog(), "none");
    assert!(bench.notice().contains("interrupted"));
}

#[test]
fn a_stopped_scan_keeps_what_it_read() {
    let mut bench = Bench::new(Fake {
        scan: Box::new(|roots, on_progress, cancel| {
            on_progress(ScanProgress {
                scanned_entries: 1000,
                ..ScanProgress::default()
            });
            hold(cancel);
            scanned(roots, cancelled())
        }),
        ..fake()
    });
    assert_eq!(bench.press("2 S").dialog(), "picker");
    bench.tap("Enter");
    bench.until(|controller| {
        controller
            .state
            .explore
            .scan
            .as_ref()
            .is_some_and(|scan| scan.entries == 1000)
    });
    bench.press("Esc");
    assert_eq!((bench.count("scan"), bench.count("record")), (1, 1));
    assert!(bench.notice().contains("stopped"));
    assert!(bench.state().explore.scan.is_none());
}

#[test]
fn a_scan_that_fails_takes_its_progress_with_it() {
    let mut bench = Bench::new(Fake {
        scan: Box::new(|_, _, _| Err(Error::Internal("The scan ended without a result.".into()))),
        ..fake()
    });
    bench.press("2 S Enter");
    assert!(bench.state().explore.scan.is_none());
    assert!(bench.notice().contains("without a result"));
}

#[test]
fn a_stopped_scan_finishing_late_leaves_the_screen_to_the_newer_one() {
    let (open_first, first) = gate();
    let (open_second, second) = gate();
    let started = Mutex::new(0);
    let mut bench = Bench::new(Fake {
        scan: Box::new(move |roots, on_progress, _| {
            let scan = {
                let mut started = started.lock().unwrap();
                *started += 1;
                *started
            };
            on_progress(ScanProgress {
                scanned_entries: scan * 100,
                ..ScanProgress::default()
            });
            hold(if scan == 1 { &first } else { &second });
            scanned(roots, cancelled())
        }),
        ..fake()
    });
    let entries = |controller: &Controller| {
        controller
            .state
            .explore
            .scan
            .as_ref()
            .map(|scan| scan.entries)
    };
    bench.press("2 S").tap("Enter");
    bench.until(|controller| entries(controller) == Some(100));
    bench.tap("Esc").tap("S").tap("Enter");
    bench.until(|controller| controller.tasks.newest(&[TaskKind::Access]).is_none());
    open_first.cancel();
    bench.until(|controller| entries(controller) == Some(200));
    open_second.cancel();
    bench.idle();
    assert_eq!(bench.count("record"), 2);
}

#[test]
fn refresh_in_explore_scans_the_same_roots_and_keeps_the_place() {
    let mut bench = bench();
    bench.press("2 Enter r");
    assert_eq!(bench.calls("scan"), [format!("scan admin {PROJECTS}")]);
    assert_eq!(
        bench.controller.place(),
        Some(path(&format!("{PROJECTS}/node_modules")))
    );
}

#[test]
fn a_first_visit_invites_a_scan_of_everything_or_of_home() {
    for (key, scan) in [
        ("Enter", "scan admin /".to_owned()),
        ("h", format!("scan admin {HOME}")),
    ] {
        let mut bench = Bench::new(Fake {
            snapshots: Vec::new(),
            ..fake()
        });
        bench.press("2");
        assert!(bench.state().never_scanned());
        bench.press(key);
        assert_eq!(bench.calls("scan"), [scan]);
    }
}

#[test]
fn a_slow_answer_never_overwrites_a_newer_one() {
    let (open, opened) = gate();
    let first = Mutex::new(true);
    let mut bench = Bench::new(Fake {
        page: Box::new(move |request, _| {
            let listing = request
                .filter
                .clone()
                .unwrap_or_default()
                .parent_id
                .is_some();
            if listing && std::mem::take(&mut *first.lock().unwrap()) {
                hold(&opened);
                return page(vec![children().remove(0)]);
            }
            answer(request)
        }),
        ..fake()
    });
    bench.tap("2");
    bench.until_called("page in");
    bench.controller.open_explore(None, false);
    open.cancel();
    bench.idle();
    assert_eq!(bench.state().explore.rows.len(), children().len());
}

#[test]
fn findings_are_discovered_once_and_shared_by_three_tabs() {
    let mut bench = bench();
    assert_eq!(bench.press("3 4 5 3").count("discover"), 1);
    assert_eq!(bench.press("r").count("discover"), 2);
}

#[test]
fn esc_stops_a_slow_discovery() {
    let mut bench = Bench::new(Fake {
        discover: waits_for_cancel(|()| Err(Error::Cancelled)),
        ..fake()
    });
    bench.tap("3");
    assert!(bench.state().busy.is_some());
    bench.press("Esc");
    assert!(bench.state().busy.is_none());
}

fn stuck_sort() -> Fake {
    Fake {
        page: Box::new(|request, cancel| {
            if request.sort == Some(EntrySort::Apparent) {
                hold(cancel);
                return Err(Error::Cancelled);
            }
            let mut outcome = answer(request)?;
            if let ExploreOutcome::Page(page) = &mut outcome {
                page.next_cursor = Some("allocated-cursor".into());
            }
            Ok(outcome)
        }),
        ..fake()
    }
}

#[test]
fn stopping_a_sort_keeps_the_rows_their_cursor_and_their_order() {
    let mut bench = Bench::new(stuck_sort());
    bench.press("2");
    let rows = bench.state().explore.rows.clone();
    bench.tap("s").tap("s").tap("Enter");
    assert!(bench.state().explore.loading);
    bench.press("Esc");
    let explore = &bench.state().explore;
    assert!(!explore.loading && !bench.controller.active());
    assert_eq!(explore.rows, rows);
    assert_eq!(explore.sort, EntrySort::Allocated);
    assert_eq!(bench.notice(), "Stopped.");
    bench.press("n");
    assert_eq!(
        bench.calls("page in").last().unwrap(),
        "page in 41 allocated allocated-cursor"
    );
}

#[test]
fn shutdown_stops_a_running_index_query() {
    let mut bench = Bench::new(stuck_sort());
    bench.press("2").tap("s").tap("s").tap("Enter");
    let Bench {
        controller, events, ..
    } = &mut bench;
    controller.shutdown(events, PATIENCE, |_| {});
    assert!(bench.controller.tasks.is_empty());
}

fn click(area: ratatui::layout::Rect) -> Terminal {
    Terminal::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x + area.width / 2,
        row: area.y,
        modifiers: KeyModifiers::NONE,
    })
}

impl Bench {
    fn draw(&mut self) {
        let size = (80, 24);
        let theme = Theme::new(ColorDepth::None, false);
        let (_, screen) = render(self.state(), size, theme);
        self.controller.drawn(screen, size);
    }

    fn click(&mut self, target: &Target) {
        self.draw();
        let hits = &self.controller.screen.hits;
        let (area, _) = *hits
            .iter()
            .find(|(_, found)| found == target)
            .expect("nothing there");
        self.controller.terminal(click(area));
        self.idle();
    }

    fn wheel(&mut self, kind: MouseEventKind) {
        self.controller.terminal(Terminal::Mouse(MouseEvent {
            kind,
            column: 1,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }));
    }
}

#[test]
fn the_mouse_selects_opens_switches_scrolls_and_stays_in_front() {
    let mut bench = bench();
    bench.click(&Target::Tab(5));
    assert_eq!(bench.state().tab, Tab::History);
    bench.wheel(MouseEventKind::ScrollDown);
    assert_eq!(bench.state().history.selected, 1);
    bench.press("1");
    bench.click(&Target::Row(1));
    assert_eq!(bench.state().disks.selected, 1);
    bench.press("3");
    bench.click(&Target::Key("c"));
    assert_eq!(bench.dialog(), "review");
    bench.draw();
    let hits = &bench.controller.screen.hits;
    assert!(
        !hits
            .iter()
            .any(|(_, target)| matches!(target, Target::Tab(_)))
    );
    bench.click(&Target::Key("Esc"));
    bench.press("2 s");
    bench.click(&Target::Row(3));
    assert_eq!(bench.state().explore.sort, EntrySort::Name);
}

#[test]
fn the_end_of_a_long_dialog_is_one_key_from_moving_back() {
    let mut fake = fake();
    let mut long = finding("dev:x", FindingCategory::ProjectArtifact, "x", Some(1));
    long.paths = (0..100)
        .map(|index| path(&format!("/home/example/{index}")))
        .collect();
    fake.findings = summary(vec![long]);
    let mut bench = Bench::new(fake);
    let scroll = |bench: &Bench| match &bench.state().dialog {
        Some(Dialog::Finding { scroll, .. }) => *scroll,
        other => panic!("{other:?}"),
    };
    bench.press("4 Enter").draw();
    let most = bench.controller.screen.max_scroll;
    assert!(most > 0);
    bench.press("G PageDown j");
    bench.wheel(MouseEventKind::ScrollDown);
    assert_eq!(scroll(&bench), most);
    bench.press("k");
    assert_eq!(scroll(&bench), most - 1);
    bench.press("g");
    assert_eq!(scroll(&bench), 0);
}

#[test]
fn quitting_reports_an_incomplete_inventory_as_3() {
    let mut whole = bench();
    assert_eq!(whole.press("q").controller.exit(), Some(0));
    let mut partial = Bench::new(Fake {
        inventory: Box::new(|(), _| {
            Ok(InventoryView {
                complete: false,
                ..view()
            })
        }),
        ..fake()
    });
    assert_eq!(partial.press("q").controller.exit(), Some(3));
}

#[test]
fn paging_continues_the_same_directory_and_stops_at_the_memory_bound() {
    let mut bench = Bench::new(Fake {
        page: Box::new(|request, _| {
            if request
                .filter
                .clone()
                .unwrap_or_default()
                .parent_id
                .is_none()
            {
                return answer(request);
            }
            Ok(ExploreOutcome::Page(ExplorePage {
                entries: vec![children().remove(3); PAGE_ROWS],
                next_cursor: Some("more".into()),
                ..ExplorePage::default()
            }))
        }),
        ..fake()
    });
    bench.press("2 n");
    assert_eq!(
        bench.calls("page in").last().unwrap(),
        "page in 41 allocated more"
    );
    assert_eq!(bench.state().explore.rows.len(), 2 * PAGE_ROWS);
    while bench.state().explore.rows.len() < MAX_ROWS {
        bench.press("n");
    }
    let pages = bench.count("page in");
    bench.press("n");
    assert_eq!(bench.count("page in"), pages);
    assert!(bench.notice().contains("Press / to narrow"));
}

#[test]
fn a_mount_the_scan_stayed_out_of_is_offered_a_scan() {
    let mut root = snapshot("1", "2026-10-03T08:00:00.000Z", 1);
    root.scope.roots = vec![path("/")];
    root.completeness.excluded_mounts = vec![path("/media/usb")];
    let mut bench = Bench::new(Fake {
        snapshots: vec![root],
        ..fake()
    });
    bench.press("j Enter");
    let Some(Dialog::Picker(picker)) = &bench.state().dialog else {
        panic!("no picker")
    };
    assert!(
        picker
            .message
            .as_ref()
            .unwrap()
            .contains("Nothing has been scanned here yet")
    );
    assert_eq!(bench.count("page"), 0);
    bench.press("Enter");
    assert_eq!(bench.calls("scan"), ["scan admin /media/usb"]);
}

#[test]
fn a_directory_that_was_not_entered_says_why() {
    let mut bench = Bench::new(Fake {
        page: Box::new(|request, _| {
            let locked = format!("{PROJECTS}/node_modules");
            match request.filter.clone().unwrap_or_default().at_path {
                Some(at) if at == path(&locked) => page(vec![IndexedEntry {
                    child_entries: None,
                    not_entered: Some(NotEntered::Permission),
                    ..entry(&locked, EntryKind::Directory, 0)
                }]),
                _ => answer(request),
            }
        }),
        ..fake()
    });
    bench.press("2 Enter");
    assert!(bench.state().explore.rows.is_empty());
    assert!(
        bench
            .state()
            .explore
            .empty
            .as_ref()
            .unwrap()
            .contains("Press A")
    );
    assert_eq!(
        bench.press("h").state().explore.rows.len(),
        children().len()
    );
}

#[test]
fn a_burst_of_refreshes_runs_one_read_at_a_time_and_only_the_newest_waits() {
    let (open, opened) = gate();
    let running = Arc::new(Mutex::new((0, 0)));
    let seen = running.clone();
    let fake = Fake {
        inventory: Box::new(move |(), _| {
            let mut now = seen.lock().unwrap();
            now.0 += 1;
            now.1 = now.1.max(now.0);
            drop(now);
            hold(&opened);
            seen.lock().unwrap().0 -= 1;
            Ok(view())
        }),
        ..fake()
    };
    let calls = fake.calls.clone();
    let (sender, events) = channel();
    let state = AppState::new(view(), Units::Iec, 183);
    let mut controller = Controller::new(Arc::new(fake), state, sender);
    controller.start();
    let mut bench = Bench {
        controller,
        events,
        calls,
    };
    for _ in 0..100 {
        bench.tap("r");
    }
    bench.until_called("inventory");
    assert_eq!(bench.count("inventory"), 1);
    open.cancel();
    bench.idle();
    assert_eq!(bench.count("inventory"), 2);
    assert_eq!(*running.lock().unwrap(), (0, 1));
}

#[test]
fn shutdown_never_starts_a_waiting_replacement() {
    let mut bench = bench();
    let (open, opened) = gate();
    bench.controller.run(
        TaskKind::Inventory,
        None,
        tasks::nothing_to_recover,
        move |_| {
            hold(&opened);
            Ok(())
        },
    );
    bench.tap("r");
    let before = bench.count("inventory");
    open.cancel();
    let Bench {
        controller, events, ..
    } = &mut bench;
    controller.shutdown(events, PATIENCE, |_| {});
    assert_eq!(bench.count("inventory"), before);
    assert!(!bench.controller.active());
}

#[test]
fn a_superseded_query_never_speaks_over_the_finder_that_replaced_it() {
    let (open, opened) = gate();
    let mut bench = Bench::new(Fake {
        page: Box::new(|request, cancel| {
            if request.filter.clone().unwrap_or_default().kinds.is_some() {
                hold(cancel);
                return Err(Error::Cancelled);
            }
            answer(request)
        }),
        find: Box::new(move |_, _| {
            hold(&opened);
            Ok(duplicates(vec![group(2)]))
        }),
        ..fake()
    });
    bench.press("2 f f").tap("Enter");
    bench.tap("f").tap("f").tap("Enter");
    bench.until(|controller| !controller.tasks.has(TaskKind::Explore));
    assert!(bench.state().explore.loading);
    assert_eq!(bench.state().explore.empty, None);
    open.cancel();
    bench.idle();
    assert_eq!(bench.state().explore.mode, ExploreMode::Duplicates);
    assert_eq!(bench.state().explore.rows.len(), 3);
    assert_eq!(bench.notice(), "");
}

#[test]
fn leaving_the_duplicate_search_stops_it_and_keeps_the_newer_list() {
    let mut bench = Bench::new(Fake {
        find: Box::new(|request, cancel| {
            if request.kind == FindKind::Duplicates {
                hold(cancel);
                return Err(Error::Cancelled);
            }
            Ok(FindOutcome::Found {
                entries: vec![children().remove(0)],
                next_cursor: None,
            })
        }),
        ..fake()
    });
    bench.press("2 f f f").tap("Enter");
    bench.tap("f").tap("f").tap("f").tap("Enter");
    bench.idle();
    assert_eq!(bench.state().explore.mode, ExploreMode::Empty);
    assert_eq!(bench.state().explore.rows.len(), 1);
    assert!(bench.state().busy.is_none());
}

fn copy(name: &str) -> DuplicateFile {
    DuplicateFile {
        path: path(&format!("{HOME}/{name}")),
        device: 1,
        inode: 1,
        apparent_bytes: 4 << 20,
        modified_nanoseconds: 1,
        owner_id: 1000,
        group_id: 1000,
        permissions: 0o644,
    }
}

fn group(files: usize) -> DecidedGroup {
    let files: Vec<DuplicateFile> = (0..files)
        .map(|index| copy(&format!("{index}.iso")))
        .collect();
    DecidedGroup {
        decision: KeepDecision::Decided {
            kept: files[0].clone(),
            others: files[1..].to_vec(),
            basis: "oldest".into(),
            arbitrary: false,
        },
        group: DuplicateGroup {
            apparent_bytes: 4 << 20,
            digest: "ab".into(),
            files,
        },
        reclaimable_bytes: 4 << 20,
    }
}

fn with_copies(files: usize) -> Fake {
    Fake {
        find: Box::new(move |_, _| Ok(duplicates(vec![group(files)]))),
        ..fake()
    }
}

#[test]
fn a_large_duplicate_group_is_bounded_and_reports_its_true_count() {
    let mut bench = Bench::new(with_copies(MAX_ROWS + 100));
    bench.press("2 f f f Enter");
    let rows = &bench.state().explore.rows;
    assert_eq!(rows.len(), MAX_ROWS);
    let ExploreRow::Group {
        group, total_files, ..
    } = &rows[0]
    else {
        panic!("no group")
    };
    assert_eq!(*total_files, Some(MAX_ROWS + 100));
    assert_eq!(group.group.files.len(), MAX_ROWS - 1);
    assert!(bench.notice().contains("open a smaller directory"));
}

#[test]
fn moving_in_the_duplicates_finder_never_restarts_it() {
    let (open, opened) = gate();
    let mut bench = Bench::new(Fake {
        page: stuck_sort().page,
        find: Box::new(move |_, _| {
            hold(&opened);
            Ok(duplicates(vec![group(3)]))
        }),
        ..fake()
    });
    bench.press("2 f f Enter");
    assert!(bench.state().explore.next_cursor.is_some());
    let pages = bench.count("page");
    bench.tap("f").tap("f").tap("Enter");
    bench.until_called("find duplicates");
    for key in ["j", "j", "PageDown", "n"] {
        bench.tap(key);
    }
    open.cancel();
    bench.idle();
    bench.press("j j PageDown n");
    assert_eq!(bench.count("find duplicates"), 1);
    assert_eq!(bench.count("page"), pages);
}

#[test]
fn a_duplicate_copy_is_offered_trash_or_a_compared_hardlink_only() {
    let mut bench = Bench::new(Fake {
        plan: Box::new(|request, _| {
            assert!(request.duplicate);
            Ok(PlanOutcome::Planned(planned(request)))
        }),
        ..with_copies(2)
    });
    bench.press("2 f f f Enter j c");
    assert!(bench.notice().contains("keep rule keeps"));
    bench.press("j c");
    let (kept, other) = (format!("{HOME}/0.iso"), format!("{HOME}/1.iso"));
    assert_eq!(bench.calls("plan"), [format!("plan trash:{other} - - -")]);
    let offered = &bench.review().alternatives;
    assert_eq!(
        *offered,
        [ActionOperation::Trash, ActionOperation::DedupHardlink]
    );
    bench.press("o o Enter");
    assert_eq!(
        bench.calls("plan")[1],
        format!("plan dedup-hardlink:{kept} - {kept} {other}")
    );
}

#[test]
fn hidden_findings_are_never_planned_and_the_checks_list_scrolls_on_its_own() {
    let mut bench = bench();
    bench.press("3 p G");
    assert_eq!(bench.state().findings.selected_provider, 1);
    assert_eq!(bench.state().findings.selected[Tab::Clean.index()], 0);
    bench.press("c Enter");
    assert_eq!((bench.count("plan"), bench.dialog()), (0, "none"));
    bench.press("Esc");
    assert!(!bench.state().findings.show_providers);
}

#[test]
fn a_late_review_never_replaces_a_result() {
    let (open_apply, apply) = gate();
    let (open_plan, plan_gate) = gate();
    let asked = Mutex::new(0);
    let mut bench = Bench::new(Fake {
        plan: Box::new(move |request, _| {
            let second = {
                let mut asked = asked.lock().unwrap();
                *asked += 1;
                *asked == 2
            };
            if second {
                hold(&plan_gate);
            }
            Ok(PlanOutcome::Planned(planned(request)))
        }),
        apply: Box::new(move |_, _| {
            hold(&apply);
            Ok(applied())
        }),
        ..fake()
    });
    bench.press("2 c y").write("secret").tap("Enter");
    bench.until_called("apply");
    bench.tap("j").tap("c");
    open_apply.cancel();
    bench.until(|controller| matches!(controller.state.dialog, Some(Dialog::Applied { .. })));
    open_plan.cancel();
    bench.idle();
    assert_eq!(bench.dialog(), "applied");
    bench.press("y");
    assert_eq!(bench.count("apply"), 1);
}

#[test]
fn a_plan_stopped_with_esc_never_opens_its_review() {
    let (open, opened) = gate();
    let mut bench = Bench::new(Fake {
        plan: Box::new(move |request, _| {
            hold(&opened);
            Ok(PlanOutcome::Planned(planned(request)))
        }),
        ..fake()
    });
    bench.press("4").tap("c").tap("Esc");
    open.cancel();
    bench.idle();
    assert_eq!(bench.dialog(), "none");
}

#[test]
fn a_confirmation_typed_ahead_of_its_dialog_does_nothing() {
    let mut bench = bench();
    bench.controller.confirm_delay = Duration::from_secs(60);
    bench.press("4 c y");
    assert_eq!(bench.dialog(), "review");
    assert_eq!(bench.count("confirm-access"), 0);
    bench.press("Esc 6 u y");
    assert_eq!(bench.dialog(), "undo-confirm");
}

#[test]
fn history_reloads_when_a_change_finishes_while_it_is_open() {
    let (open, opened) = gate();
    let mut bench = Bench::new(Fake {
        apply: Box::new(move |_, _| {
            hold(&opened);
            Ok(applied())
        }),
        ..fake()
    });
    bench.press("4 c y").write("secret").tap("Enter");
    bench.until_called("apply");
    bench.tap("6");
    bench.until(|controller| controller.state.history.loaded);
    let before = bench.count("history");
    open.cancel();
    bench.idle();
    assert!(bench.count("history") > before);
}

#[test]
fn a_dialog_that_arrives_takes_the_keyboard_from_the_filter() {
    let (open, opened) = gate();
    let mut bench = Bench::new(Fake {
        plan: Box::new(move |request, _| {
            hold(&opened);
            Ok(PlanOutcome::Planned(planned(request)))
        }),
        ..fake()
    });
    bench.press("2").tap("c").tap("/");
    assert!(bench.state().prompt.is_some());
    open.cancel();
    bench.idle();
    assert!(bench.state().prompt.is_none());
    assert_eq!(bench.dialog(), "review");
}

#[test]
fn enter_twice_records_the_parent_once() {
    let mut bench = bench();
    bench.press("2").tap("Enter").tap("Enter");
    bench.idle();
    assert_eq!(bench.state().explore.trail.len(), 1);
}

#[test]
fn a_review_that_cannot_be_shown_cannot_be_confirmed() {
    let mut bench = bench();
    bench.controller.size = (40, 10);
    bench.press("4 c y");
    assert_eq!(
        (bench.dialog(), bench.count("confirm-access")),
        ("review", 0)
    );
}

fn moving() -> Bench {
    let mut bench = bench();
    bench.press("2 c o o Enter");
    bench
}

#[test]
fn a_move_asks_where_to_before_it_is_planned() {
    let bench = moving();
    assert_eq!(bench.destination().operation, ActionOperation::Move);
    assert_eq!(
        bench.destination().answer.disposition,
        SourceDisposition::Trash
    );
    assert_eq!(bench.count("plan"), 1);
}

#[test]
fn a_typed_destination_plans_exactly_that_move() {
    let mut bench = moving();
    bench.write("/mnt/backup").press("Tab Enter");
    let call = format!("plan move:{PROJECTS}/node_modules /mnt/backup - - permanent");
    assert_eq!(bench.calls("plan")[1], call);
    assert!(bench.review().irreversible());
}

#[test]
fn a_destination_can_be_edited_toggled_and_abandoned() {
    let mut bench = moving();
    bench.write("/mnt/x").press("Tab Tab Backspace");
    assert_eq!(bench.destination().answer.text, "/mnt/");
    assert_eq!(
        bench.destination().answer.disposition,
        SourceDisposition::Trash
    );
    bench.press("Ctrl+U");
    assert_eq!(bench.destination().answer.text, "");
    bench.write("/srv").press("Esc");
    assert_eq!((bench.dialog(), bench.count("plan")), ("none", 1));
}

#[test]
fn a_move_without_an_absolute_destination_is_refused_on_the_dialog() {
    let mut bench = moving();
    bench.press("Enter");
    assert!(
        bench
            .destination()
            .error
            .as_ref()
            .unwrap()
            .contains("directory")
    );
    bench.write("backups").press("Enter");
    assert!(
        bench
            .destination()
            .error
            .as_ref()
            .unwrap()
            .contains("absolute")
    );
    assert_eq!(bench.count("plan"), 1);
    bench.press("Ctrl+U").write("~/archive").press("Enter");
    assert!(bench.calls("plan")[1].ends_with(&format!(" {HOME}/archive - - trash")));
}

#[test]
fn a_compression_offers_the_same_destination_or_none() {
    let mut bench = moving();
    bench.write("/mnt/backup").press("Enter o o Enter");
    assert_eq!(bench.destination().operation, ActionOperation::Compress);
    assert_eq!(bench.destination().answer.text, "/mnt/backup");
    assert_eq!(bench.count("plan"), 2);
    bench.press("Ctrl+U Enter");
    let call = format!("plan compress:{PROJECTS}/node_modules - - - trash");
    assert_eq!(bench.calls("plan")[2], call);
}

#[test]
fn the_last_destination_is_offered_for_the_next_move() {
    let mut bench = moving();
    bench.write("/mnt/backup").press("Enter Esc c o o Enter");
    assert_eq!(bench.destination().answer.text, "/mnt/backup");
}

#[test]
fn deleting_the_original_is_never_the_default_of_the_next_move() {
    let mut bench = moving();
    bench
        .write("/mnt/backup")
        .press("Tab Enter Esc Esc c o o Enter");
    let answer = &bench.destination().answer;
    assert_eq!(answer.text, "/mnt/backup");
    assert_eq!(answer.disposition, SourceDisposition::Trash);
}

#[test]
fn a_notice_is_gone_after_the_next_key() {
    let mut bench = bench();
    bench.press("2 U");
    assert!(bench.notice().starts_with("Units"));
    bench.press("Space");
    assert_eq!(bench.notice(), "");
    assert_eq!(bench.state().explore.checked.len(), 1);
}

#[test]
fn a_finding_that_can_only_move_asks_for_a_destination() {
    let mut fake = fake();
    let mut only = finding(
        "storage:vm",
        FindingCategory::LanguageCache,
        "Images",
        Some(1),
    );
    only.available_action_ids = vec![ActionOperation::Move];
    fake.findings = summary(vec![only]);
    let mut bench = Bench::new(fake);
    bench.press("3 c").write("/mnt/cold").press("Enter");
    assert_eq!(
        bench.calls("plan"),
        ["plan move:storage:vm /mnt/cold - - trash"]
    );
}

fn compared(earlier: SnapshotSummary, later: SnapshotSummary, kinds: &[ChangeKind]) -> Bench {
    let changes: Vec<DirectoryChange> = kinds
        .iter()
        .map(|kind| DirectoryChange {
            path: path(kind.as_str()),
            kind: *kind,
            earlier_bytes: 1,
            later_bytes: 2,
            delta_bytes: 1,
        })
        .collect();
    let mut bench = Bench::new(Fake {
        snapshots: vec![later.clone(), earlier.clone()],
        diff: Box::new(move |_, _| {
            Ok(DiffOutcome::Diff(SnapshotDiff {
                earlier: earlier.clone(),
                later: later.clone(),
                total_delta_bytes: 1,
                directories: changes.clone(),
                uncertain: false,
                uncertainty: Vec::new(),
            }))
        }),
        ..fake()
    });
    bench.press("2");
    bench
}

fn earlier() -> SnapshotSummary {
    snapshot("0", "2026-09-01T08:00:00.000Z", 60 << 30)
}

fn later() -> SnapshotSummary {
    snapshot("1", "2026-10-03T08:00:00.000Z", 90 << 30)
}

#[test]
fn growth_is_what_grew_and_not_what_only_entered_the_top_list() {
    let kinds = [
        ChangeKind::Grew,
        ChangeKind::Shrank,
        ChangeKind::Added,
        ChangeKind::Removed,
    ];
    let grown = |bench: &Bench| -> BTreeSet<String> {
        bench
            .state()
            .explore
            .growth
            .keys()
            .map(RawPath::display)
            .collect()
    };
    let bench = compared(earlier(), later(), &kinds);
    assert_eq!(
        grown(&bench),
        BTreeSet::from(["grew".into(), "shrank".into(), "added".into()])
    );
    let trend = bench.state().explore.trend.as_ref().unwrap();
    assert_eq!((trend.since.as_str(), trend.delta), ("Sep 1", 30 << 30));

    let mut full = earlier();
    full.directories = vec![
        DirectorySummary {
            path: path("/x"),
            allocated_bytes: 1,
            apparent_bytes: 1,
            entries: 1,
        };
        SNAPSHOT_DIRECTORIES
    ];
    let bench = compared(full, later(), &kinds);
    assert_eq!(
        grown(&bench),
        BTreeSet::from(["grew".into(), "shrank".into()])
    );
}

#[test]
fn a_stopped_scan_is_never_compared_and_an_incomplete_one_is_marked() {
    let with = |mut snapshot: SnapshotSummary, completeness| {
        snapshot.completeness = completeness;
        snapshot
    };
    for (before, after) in [
        (with(earlier(), cancelled()), later()),
        (earlier(), with(later(), cancelled())),
    ] {
        let bench = compared(before, after, &[ChangeKind::Grew]);
        assert!(bench.state().explore.trend.is_none());
        assert!(bench.state().explore.growth.is_empty());
        assert_eq!(bench.count("diff"), 0);
    }
    let bench = compared(with(earlier(), with_gaps()), later(), &[ChangeKind::Grew]);
    let trend = bench.state().explore.trend.as_ref().unwrap();
    assert_eq!(trend.since, "Sep 1, incomplete scan");
}

#[test]
fn a_task_that_panics_is_reported_and_forgotten() {
    let mut bench = bench();
    bench
        .controller
        .run(TaskKind::Trend, None, tasks::nothing_to_recover, |_| {
            panic!("a fixture panics here")
        });
    bench.idle();
    assert_eq!(bench.notice(), "The operation stopped unexpectedly.");
}

#[test]
fn a_clicked_hint_is_the_key_it_names() {
    for (label, key) in [
        ("Enter", Some(Key::Enter)),
        ("Esc", Some(Key::Esc)),
        ("Space", Some(Key::Char(' '))),
        ("Tab", Some(Key::Tab)),
        ("Ctrl+U", Some(Key::Ctrl('u'))),
        ("/", Some(Key::Char('/'))),
        ("yes", None),
        ("", None),
    ] {
        assert_eq!(named_key(label), key, "{label}");
    }
}

fn scan_waits(answer: fn(&[RawPath]) -> Result<ScanOutcome>) -> (CancelToken, Fake) {
    let (open, opened) = gate();
    let fake = Fake {
        scan: Box::new(move |roots, _, _| {
            hold(&opened);
            answer(roots)
        }),
        ..fake()
    };
    (open, fake)
}

#[test]
fn stopping_a_scan_that_still_waits_takes_its_progress_with_it() {
    let (open, fake) = scan_waits(|roots| scanned(roots, cancelled()));
    let mut bench = Bench::new(fake);
    bench.press("2 S").tap("Enter");
    bench.until_called("scan");
    bench.tap("S").tap("Enter");
    bench.until(|controller| controller.tasks.newest(&[TaskKind::Access]).is_none());
    bench.tap("Esc");
    open.cancel();
    bench.idle();
    assert_eq!(bench.count("scan"), 1);
    assert!(bench.state().explore.scan.is_none());
    assert_eq!(bench.notice(), "Stopped.");
    bench.press("r");
    assert_eq!(bench.count("scan"), 2);
}

#[test]
fn a_finished_scan_keeps_the_directory_that_was_opened_meanwhile() {
    let (open, fake) = scan_waits(|roots| scanned(roots, complete()));
    let mut bench = Bench::new(fake);
    bench.press("2").tap("r");
    bench.until_called("scan");
    bench.tap("Enter");
    bench.until(|controller| !controller.tasks.has(TaskKind::Explore));
    open.cancel();
    bench.idle();
    assert_eq!(
        bench.controller.place(),
        Some(path(&format!("{PROJECTS}/node_modules")))
    );
}

#[test]
fn an_unavailable_scan_never_closes_an_open_password_popup() {
    let (open, fake) = scan_waits(|_| {
        Ok(ScanOutcome::Unavailable(Capability {
            status: CapabilityStatus::MissingTool,
            explanation: "The scan engine is missing.".into(),
        }))
    });
    let mut bench = Bench::new(fake);
    bench.press("2").tap("r");
    bench.until_called("scan");
    bench.tap("4");
    bench.until(|controller| controller.state.findings.summary.is_some());
    bench.tap("c");
    bench.until(|controller| controller.state.dialog.is_some());
    bench.tap("y");
    bench.until(|controller| matches!(controller.state.dialog, Some(Dialog::Password(_))));
    bench.write("sec");
    open.cancel();
    bench.idle();
    assert_eq!(bench.dialog(), "password");
    assert_eq!(bench.notice(), "The scan engine is missing.");
    bench.write("ret").press("Enter");
    assert_eq!(bench.count("apply"), 1);
}

#[test]
fn esc_after_leaving_the_duplicate_search_keeps_the_list_that_replaced_it() {
    let (open, opened) = gate();
    let mut bench = Bench::new(Fake {
        find: Box::new(move |_, _| {
            hold(&opened);
            Err(Error::Cancelled)
        }),
        ..fake()
    });
    bench.press("2 f f f").tap("Enter");
    bench.until_called("find duplicates");
    assert!(bench.state().busy.is_some());
    bench.tap("f").tap("g").tap("Enter");
    assert!(bench.state().busy.is_none());
    bench.until(|controller| !controller.tasks.has(TaskKind::Explore));
    let rows = bench.state().explore.rows.clone();
    assert_eq!(rows.len(), children().len());
    bench.tap("Esc");
    open.cancel();
    bench.idle();
    assert_eq!(bench.state().explore.rows, rows);
    assert_eq!(bench.state().explore.empty, None);
}

#[test]
fn a_second_enter_on_a_disk_neither_scans_nor_opens_an_older_row() {
    let mut first_visit = Bench::new(Fake {
        snapshots: Vec::new(),
        ..fake()
    });
    first_visit.tap("Enter").tap("Enter");
    first_visit.idle();
    assert_eq!(first_visit.count("access") + first_visit.count("scan"), 0);
    assert_eq!(first_visit.dialog(), "picker");

    let root = SnapshotSummary {
        scope: SnapshotScope {
            roots: vec![path("/")],
            ..snapshot("1", "", 0).scope
        },
        ..snapshot("1", "2026-10-03T08:00:00.000Z", 1)
    };
    let mut bench = Bench::new(Fake {
        snapshots: vec![root],
        ..fake()
    });
    bench.press("2");
    bench.controller.open_explore(Some(path(PROJECTS)), false);
    bench.idle();
    bench.press("1 j").tap("Enter").tap("Enter");
    bench.idle();
    assert_eq!(bench.controller.place(), Some(path("/media/usb")));
}

#[test]
fn a_review_that_arrives_behind_the_help_page_starts_its_wait_when_help_closes() {
    let mut bench = bench();
    bench.press("4").tap("c").tap("?");
    bench.idle();
    assert_eq!(bench.dialog(), "review");
    assert!(!bench.controller.dialog_settled());
    bench.controller.confirm_delay = Duration::from_secs(60);
    bench.press("? y");
    assert_eq!(bench.dialog(), "review");
    assert_eq!(bench.count("confirm-access"), 0);
}

#[test]
fn left_after_a_stopped_directory_goes_up_at_once() {
    let slow = format!("{PROJECTS}/node_modules/deep");
    let mut bench = Bench::new(Fake {
        page: Box::new(move |request, cancel| {
            let filter = request.filter.clone().unwrap_or_default();
            if filter.at_path == Some(path(&slow)) {
                hold(cancel);
                return Err(Error::Cancelled);
            }
            if filter.parent_id.is_some_and(|parent| parent != "41") {
                return page(vec![entry(&slow, EntryKind::Directory, 1000)]);
            }
            answer(request)
        }),
        ..fake()
    });
    bench.press("2 Enter").tap("Enter").tap("Esc");
    bench.idle();
    assert_eq!(
        bench.controller.place(),
        Some(path(&format!("{PROJECTS}/node_modules")))
    );
    bench.press("h");
    assert_eq!(bench.controller.place(), Some(path(PROJECTS)));
}
