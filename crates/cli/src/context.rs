use std::sync::Arc;

use disktop_app::apply_action::{ApplyOutcome, ApplyRequest, ApplyService};
use disktop_app::dashboard::{DashboardService, DashboardSettings};
use disktop_app::explore::ExploreService;
use disktop_app::find::{FindOutcome, FindRequest, FindService};
use disktop_app::footprint::FootprintService;
use disktop_app::plan_action::{PlanOutcome, PlanRequest, PlanService};
use disktop_app::report::ReportService;
use disktop_app::scan::ScanService;
use disktop_app::snapshots::SnapshotService;
use disktop_app::timer::TimerService;
use disktop_app::undo::{UndoOutcome, UndoService};
use disktop_core::domain::models::{Alert, RawPath, Warning};
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::JournalPage;
use disktop_core::ports::admin::AdminAccess;
use disktop_core::ports::notifications::NotificationOutcome;
use disktop_core::ports::scan::Accounting;
use disktop_core::ports::snapshots::RetentionLimits;
use disktop_core::{CancelToken, Result};

use crate::parser::CliOutput;

pub type CliSettings = DashboardSettings;

type Notify = dyn Fn(&[Alert]) -> Option<NotificationOutcome> + Send + Sync;
type AskAdmin = dyn Fn(bool, &CancelToken) -> AdminAccess + Send + Sync;
type LaunchTui = dyn Fn(&CliSettings) -> Result<i32> + Send + Sync;

#[derive(Clone)]
pub struct AlertNotifications {
    pub enabled: bool,
    pub notify: Arc<Notify>,
}

#[derive(Clone, Debug)]
pub struct ScanDefaults {
    pub accounting: Accounting,
    pub cross_filesystems: bool,
    pub excludes: Vec<RawPath>,
    pub retention: RetentionLimits,
    pub ask_administrator: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct FindDefaults {
    pub stale_after_days: u32,
}

#[derive(Clone)]
pub struct StorageServices {
    pub scan: Arc<ScanService>,
    pub explore: Arc<ExploreService>,
    pub snapshots: Arc<SnapshotService>,
    pub defaults: ScanDefaults,
    pub find: FindDefaults,
}

pub trait InterruptSource: Send + Sync {
    fn listen(&self, cancel: &CancelToken);
    fn stop(&self);
}

pub trait ActionServices: Send + Sync {
    fn plan(&self, request: &PlanRequest, cancel: &CancelToken) -> Result<PlanOutcome>;
    fn apply(&self, request: &ApplyRequest, cancel: &CancelToken) -> Result<ApplyOutcome>;
    fn history(&self, cursor: Option<&str>, limit: Option<usize>) -> Result<JournalPage>;
    fn restore(&self, journal_id: &str, cancel: &CancelToken) -> Result<UndoOutcome>;
    fn find(&self, request: &FindRequest, cancel: &CancelToken) -> Result<FindOutcome>;
}

pub struct AppActions {
    pub plan: Arc<PlanService>,
    pub apply: Arc<ApplyService>,
    pub undo: Arc<UndoService>,
    pub find: Arc<FindService>,
}

impl ActionServices for AppActions {
    fn plan(&self, request: &PlanRequest, cancel: &CancelToken) -> Result<PlanOutcome> {
        self.plan.plan(request, cancel)
    }

    fn apply(&self, request: &ApplyRequest, cancel: &CancelToken) -> Result<ApplyOutcome> {
        self.apply.apply(request, cancel)
    }

    fn history(&self, cursor: Option<&str>, limit: Option<usize>) -> Result<JournalPage> {
        self.undo.history(cursor, limit)
    }

    fn restore(&self, journal_id: &str, cancel: &CancelToken) -> Result<UndoOutcome> {
        self.undo.restore(journal_id, cancel)
    }

    fn find(&self, request: &FindRequest, cancel: &CancelToken) -> Result<FindOutcome> {
        self.find.find(request, cancel)
    }
}

#[derive(Clone)]
pub struct CliContext {
    pub version: String,
    pub output: Arc<dyn CliOutput>,
    pub settings: CliSettings,
    pub dashboard: Arc<DashboardService>,
    pub storage: StorageServices,
    pub footprint: Arc<FootprintService>,
    pub actions: Arc<dyn ActionServices>,
    pub report: Arc<ReportService>,
    pub signals: Arc<dyn InterruptSource>,
    pub notifications: Option<AlertNotifications>,
    pub timer: Option<Arc<TimerService>>,
    pub startup_warnings: Vec<Warning>,
    pub now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    pub resolve_path: Arc<dyn Fn(&str) -> RawPath + Send + Sync>,
    pub interactive: bool,
    pub progress: bool,
    pub promptable: bool,
    pub ask_admin: Arc<AskAdmin>,
    pub launch_tui: Arc<LaunchTui>,
}

impl CliContext {
    pub fn now(&self) -> Timestamp {
        (self.now)()
    }

    pub fn resolve_path(&self, path: &str) -> RawPath {
        (self.resolve_path)(path)
    }

    pub fn admin_access(&self, may_prompt: bool, cancel: &CancelToken) -> AdminAccess {
        (self.ask_admin)(may_prompt, cancel)
    }
}
