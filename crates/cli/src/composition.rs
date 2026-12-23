use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use disktop_app::alert_notifier::notify_alerts;
use disktop_app::alerts::AlertThresholds;
use disktop_app::apply_action::{ApplyDependencies, ApplyOutcome, ApplyRequest, ApplyService};
use disktop_app::dashboard::{DashboardService, DashboardSettings, InventoryView};
use disktop_app::duplicates::DuplicateService;
use disktop_app::explore::{ExploreOutcome, ExploreRequest, ExploreService};
use disktop_app::find::{FindOutcome, FindRequest, FindService};
use disktop_app::footprint::{FootprintRequest, FootprintService, FootprintSummary};
use disktop_app::plan_action::{
    PlanDependencies, PlanOutcome, PlanRequest, PlanService, PlanSettings,
};
use disktop_app::report::{ReportDependencies, ReportService};
use disktop_app::scan::{
    ScanOutcome, ScanOverrides, ScanProgress, ScanService, ScanSettings, ScanSummary,
};
use disktop_app::snapshots::{DiffOutcome, RecordedScope, SnapshotService};
use disktop_app::timer::TimerService;
use disktop_app::undo::{UndoDependencies, UndoOutcome, UndoService};
use disktop_core::domain::actions::{ActionOperation, ActionPlan, ActionResult};
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::models::Warning;
use disktop_core::domain::paths::RawPath;
use disktop_core::domain::rules::rule_slug;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::{ActionPort, ApplyOptions, JournalPage};
use disktop_core::ports::admin::{AdminAccess, AdminPort, AdminVerdict};
use disktop_core::ports::managers::ManagerAdapter;
use disktop_core::ports::providers::DiscoveryEnvironment;
use disktop_core::ports::snapshots::{RetentionLimits, SnapshotSummary};
use disktop_core::{CancelToken, Error, Result};
use disktop_platform::accounts::create_account_names;
use disktop_platform::actions::{NativeActionOptions, NativeActions};
use disktop_platform::admin::create_admin;
use disktop_platform::engine_client::{NativeHelperClient, StartEngine};
use disktop_platform::footprint::{IndexFootprint, IndexFootprintOptions};
use disktop_platform::install_ownership::{
    in_initial_user_namespace, verify_root_owned_executable,
};
use disktop_platform::inventory::LinuxInventory;
use disktop_platform::managers::ManagerInventory;
use disktop_platform::managers::containers::{ContainerAdapter, Engine};
use disktop_platform::managers::execute::ManagerExecutor;
use disktop_platform::managers::flatpak::FlatpakAdapter;
use disktop_platform::managers::journald::JournaldAdapter;
use disktop_platform::managers::kernels::{KernelAdapter, KernelPorts};
use disktop_platform::managers::package_cache::create_package_cache_adapters;
use disktop_platform::managers::snap::SnapAdapter;
use disktop_platform::managers::support::Installed;
use disktop_platform::managers::tmpfiles::TmpfilesAdapter;
use disktop_platform::notifications::notify_send::NotifySend;
use disktop_platform::notifications::systemd_timer::SystemdUserTimer;
use disktop_platform::packages::PackageInventory;
use disktop_platform::privilege::create_command_runner;
use disktop_platform::probe::create_path_probe;
use disktop_platform::process::resolve_trusted_executable;
use disktop_platform::scan::{NativeScanner, NativeScannerOptions};
use disktop_platform::tools::create_tool_port;
use disktop_providers::{BuiltInProviderPorts, create_built_in_providers};
use disktop_storage::config::{AdministratorAccess, load_config_file};
use disktop_storage::plans::FilePlanStore;
use disktop_storage::report_files::ReportFiles;
use disktop_storage::rules::rule_hash;
use disktop_storage::snapshots::FileSnapshotStore;
use disktop_storage::xdg::resolve_locations;
use disktop_tui::app::{TuiOptions, run_tui};
use disktop_tui::services::{Defaults, Services};
use disktop_tui::theme::{TerminalEnvironment, Theme};

use crate::context::{
    AlertNotifications, AppActions, CliContext, FindDefaults, ScanDefaults, StorageServices,
};
use crate::parser::CliOutput;
use crate::process_io::{PasswordPrompt, create_interrupt_source};
use crate::run::VERSION;

const MEASUREMENT_SCANS: usize = 2;
const MEASUREMENT_BUDGET_SHARE: u64 = 4;
const PASSWORD_ATTEMPTS: usize = 3;

pub fn build_context(output: Arc<dyn CliOutput>) -> Result<CliContext> {
    // SAFETY: geteuid and getuid have no preconditions.
    let (euid, uid) = unsafe { (libc::geteuid(), libc::getuid()) };
    let executable = std::env::current_exe()
        .map_err(|error| Error::Internal(format!("Disktop cannot find its own file: {error}")))?;
    if euid == 0 && in_initial_user_namespace() {
        verify_root_owned_executable(&executable).map_err(|reason| {
            Error::StartupRefused(OperationFailure::new(
                OperationFailureCode::PermissionDenied,
                format!("Disktop runs as root only from a root-owned install, never 'sudo npx': {reason}"),
            ))
        })?;
    }

    let home_directory = std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .ok_or_else(|| Error::Invalid("This account has no home directory.".into()))?;
    let environment: BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let locations = resolve_locations(|name| std::env::var_os(name), &home_directory)?;
    let loaded = load_config_file(&locations.config_file);
    let config = loaded.config;
    let now: Arc<dyn Fn() -> Timestamp + Send + Sync> = Arc::new(Timestamp::now);

    let settings = DashboardSettings {
        units: config.units,
        thresholds: AlertThresholds {
            space_percent: config.alerts.space_threshold_percent,
            inode_percent: config.alerts.inode_threshold_percent,
        },
    };
    let startup_warnings: Vec<Warning> = loaded
        .problem
        .map(|problem| {
            Warning::new(
                "config-not-applied",
                format!("{problem} Built-in defaults are in use."),
            )
        })
        .into_iter()
        .collect();

    let inventory = Arc::new(LinuxInventory::new());
    let dashboard = Arc::new(DashboardService::new(
        inventory.clone(),
        settings,
        startup_warnings.clone(),
    ));

    let mut excludes = raw_paths(&config.scan.excludes);
    excludes.push(raw_path(&locations.cache_directory));
    if config.scan.exclude_windows_mounts {
        excludes.extend(["/mnt/c", "/mnt/wsl"].map(RawPath::from_utf8));
    }

    let start: StartEngine = Arc::new(NativeHelperClient::start);
    let native_scanner = |index_directory: PathBuf, max_index_bytes: u64, keep_scans: usize| {
        Arc::new(NativeScanner::new(NativeScannerOptions {
            index_directory,
            max_index_bytes: Some(max_index_bytes),
            keep_scans: Some(keep_scans),
            start: start.clone(),
            start_administrator: Arc::new(NativeHelperClient::start_administrator),
        }))
    };
    let scanner = native_scanner(
        locations.cache_directory.clone(),
        config.scan.max_index_bytes,
        config.scan.keep_scans as usize,
    );
    let snapshot_store = Arc::new(FileSnapshotStore::new(&locations.data_directory));
    let snapshots = Arc::new(SnapshotService::new(
        snapshot_store.clone(),
        scanner.clone(),
    ));

    let home = raw_path(&home_directory);
    let footprints = Arc::new(IndexFootprint::new(IndexFootprintOptions {
        measurement: native_scanner(
            locations.cache_directory.join("measurements"),
            config.scan.max_index_bytes / MEASUREMENT_BUDGET_SHARE,
            MEASUREMENT_SCANS,
        ),
        index: scanner.clone(),
        snapshots: snapshot_store,
        home: Some(home.clone()),
        accounting: config.scan.accounting,
        cross_filesystems: config.scan.cross_filesystems,
        excludes: excludes.clone(),
    }));
    let rule_hashes: BTreeMap<String, String> = config
        .rules
        .iter()
        .map(|rule| (format!("rules:{}", rule_slug(&rule.name)), rule_hash(rule)))
        .collect();
    let current_rule_hashes: BTreeSet<String> = rule_hashes.values().cloned().collect();

    let tools = create_tool_port();
    let paths = create_path_probe();
    let discovery = DiscoveryEnvironment {
        home: home.clone(),
        variables: environment.clone(),
        user_id: uid.into(),
        now: now(),
        stale_after_days: config.find.stale_after_days,
        app_image_roots: raw_paths(&config.providers.app_image_roots),
        artifact_directories: config.providers.artifact_directories,
        large_log_bytes: config.providers.large_log_bytes,
        max_findings_per_provider: config.providers.max_findings_per_provider,
        rules: config.rules,
        paths: paths.clone(),
        tools: tools.clone(),
        index: footprints.clone(),
    };

    let home_trash_directory = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|directory| directory.is_absolute())
        .unwrap_or_else(|| home_directory.join(".local/share"))
        .join("Trash");
    let plan_store = Arc::new(FilePlanStore::new(&locations.state_directory));
    let actions = Arc::new(NativeActions::new(NativeActionOptions {
        journal_directory: locations.state_directory.clone(),
        home_trash_directory: home_trash_directory.clone(),
        start: start.clone(),
    }));

    let installed: Installed = Arc::new(|tool| resolve_trusted_executable(tool).is_some());
    let mut adapters: Vec<Arc<dyn ManagerAdapter>> =
        create_package_cache_adapters(tools.clone(), paths.clone(), installed.clone());
    let kernel_paths = paths.clone();
    adapters.extend([
        Arc::new(JournaldAdapter::new(
            tools.clone(),
            config.managers.journal_keep_bytes,
        )) as Arc<dyn ManagerAdapter>,
        Arc::new(SnapAdapter::new(tools.clone(), paths.clone())),
        Arc::new(FlatpakAdapter::new(
            tools.clone(),
            home_directory.to_string_lossy(),
        )),
        Arc::new(ContainerAdapter::new(Engine::Docker, tools.clone())),
        Arc::new(ContainerAdapter::new(Engine::Podman, tools.clone())),
        Arc::new(KernelAdapter::new(KernelPorts {
            tools: tools.clone(),
            running_release: Arc::new(running_release),
            installed: installed.clone(),
            kernel_releases: Arc::new(move || {
                Ok(kernel_paths
                    .list(&RawPath::from_utf8("/lib/modules"))?
                    .iter()
                    .filter_map(|entry| entry.utf8()?.rsplit('/').next().map(str::to_owned))
                    .collect())
            }),
        })),
        Arc::new(TmpfilesAdapter::new(tools.clone(), installed)),
    ]);
    let managers = Arc::new(ManagerInventory::new(adapters.clone()));
    let routed_actions = Arc::new(RoutedActions {
        files: actions.clone(),
        managers: ManagerExecutor::new(
            adapters,
            create_command_runner(),
            &raw_path(&locations.state_directory),
            start,
        ),
    });

    let explore = Arc::new(ExploreService::new(
        scanner.clone(),
        Some(create_account_names()),
    ));
    let footprint = Arc::new(FootprintService::new(
        create_built_in_providers(BuiltInProviderPorts {
            packages: Arc::new(PackageInventory::new(tools)),
            managers: Some(managers.clone()),
        }),
        discovery,
        footprints.clone(),
    ));
    let mut allowed_roots = vec![home.clone()];
    allowed_roots.extend(raw_paths(&config.cleanup.additional_allowed_roots));
    let trash_directory = raw_path(&home_trash_directory);
    let plan = Arc::new(PlanService::new(PlanDependencies {
        footprint: footprint.clone(),
        inventory: inventory.clone(),
        paths,
        footprints,
        store: plan_store.clone(),
        inspect: actions.clone(),
        managers: Some(managers),
        settings: PlanSettings {
            home: home.clone(),
            allowed_roots,
            excluded_roots: vec![
                raw_path(&locations.state_directory),
                raw_path(&locations.data_directory),
                raw_path(&locations.cache_directory),
                raw_path(&locations.config_directory),
                trash_directory.clone(),
            ],
            trash_directory,
            expiry_minutes: config.cleanup.plan_expiry_minutes,
            effective_user_id: Some(euid.into()),
        },
        now: now.clone(),
        rule_hash_for: Some(Arc::new(move |finding| rule_hashes.get(finding).cloned())),
    }));
    let apply = Arc::new(ApplyService::new(ApplyDependencies {
        store: plan_store,
        actions: routed_actions.clone(),
        now: now.clone(),
        current_rule_hashes: Some(Arc::new(move || current_rule_hashes.clone())),
        effective_user_id: Some(euid.into()),
    }));
    let undo = Arc::new(UndoService::new(UndoDependencies {
        journal: actions,
        actions: routed_actions,
    }));
    let find = Arc::new(FindService::new(
        explore.clone(),
        Arc::new(DuplicateService::new(scanner.clone())),
        inventory,
    ));
    let scan = Arc::new(ScanService::new(
        scanner,
        ScanSettings {
            cross_filesystems: config.scan.cross_filesystems,
            accounting: config.scan.accounting,
            excludes: excludes.clone(),
            throttle_bytes_per_second: None,
        },
    ));
    let report = Arc::new(ReportService::new(ReportDependencies {
        dashboard: dashboard.clone(),
        snapshots: snapshots.clone(),
        explore: explore.clone(),
        footprint: footprint.clone(),
        files: Arc::new(ReportFiles::new()),
        effective_user_id: euid,
    }));

    let retention = RetentionLimits {
        keep_latest: config.snapshots.keep_latest,
        max_bytes: None,
    };
    let ask_administrator = config.scan.administrator == AdministratorAccess::Ask;
    let terminal = TerminalEnvironment::from_env();
    let stdin_is_terminal = std::io::stdin().is_terminal();
    let interactive =
        std::io::stdout().is_terminal() && stdin_is_terminal && terminal.supports_full_screen();
    let admin = create_admin();
    let terminal_admin = TerminalAdmin(admin.clone());
    let interrupted_admin = admin.clone();

    let tui_services = Arc::new(TuiServices {
        dashboard: dashboard.clone(),
        scan: scan.clone(),
        snapshots: snapshots.clone(),
        explore: explore.clone(),
        footprint: footprint.clone(),
        plan: plan.clone(),
        apply: apply.clone(),
        undo: undo.clone(),
        find: find.clone(),
        admin,
        defaults: Defaults {
            excludes: excludes.clone(),
            retention,
            stale_after_days: config.find.stale_after_days,
            ask_administrator,
        },
        home,
    });
    let notifier = NotifySend::new(environment);
    let unit_directory = locations
        .config_directory
        .parent()
        .unwrap_or(&locations.config_directory)
        .join("systemd/user");

    Ok(CliContext {
        version: VERSION.into(),
        signals: Arc::new(create_interrupt_source(output.clone(), move || {
            interrupted_admin.release();
        })),
        output,
        settings,
        dashboard,
        storage: StorageServices {
            scan,
            explore,
            snapshots,
            defaults: ScanDefaults {
                accounting: config.scan.accounting,
                cross_filesystems: config.scan.cross_filesystems,
                excludes,
                retention,
                ask_administrator,
            },
            find: FindDefaults {
                stale_after_days: config.find.stale_after_days,
            },
        },
        footprint,
        actions: Arc::new(AppActions {
            plan,
            apply,
            undo,
            find,
        }),
        report,
        notifications: Some(AlertNotifications {
            enabled: config.alerts.notify,
            notify: Arc::new(move |alerts| notify_alerts(&notifier, alerts)),
        }),
        timer: Some(Arc::new(TimerService::new(
            Arc::new(SystemdUserTimer::new(unit_directory)),
            raw_path(&executable),
        ))),
        startup_warnings,
        now,
        resolve_path: Arc::new(|path| match std::env::current_dir() {
            Ok(directory) => resolve_path(&directory, path),
            Err(_) => resolve_path(Path::new("/"), path),
        }),
        interactive,
        progress: std::io::stderr().is_terminal(),
        promptable: stdin_is_terminal,
        ask_admin: Arc::new(move |may_prompt, cancel| terminal_admin.ask(may_prompt, cancel)),
        launch_tui: Arc::new(move |settings| {
            run_tui(TuiOptions {
                services: tui_services.clone(),
                units: settings.units,
                theme: Theme::select(&terminal, interactive),
                threshold: settings.thresholds.space_percent,
                mouse: std::env::var_os("DISKTOP_NO_MOUSE").is_none(),
            })
        }),
    })
}

fn raw_path(path: &Path) -> RawPath {
    RawPath::from_bytes(path.as_os_str().as_encoded_bytes())
}

fn raw_paths(paths: &[String]) -> Vec<RawPath> {
    paths.iter().map(|path| RawPath::from_utf8(path)).collect()
}

fn resolve_path(directory: &Path, path: &str) -> RawPath {
    let mut resolved = PathBuf::from("/");
    for component in directory.join(path).components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => resolved.push(name),
            _ => {}
        }
    }
    raw_path(&resolved)
}

fn running_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|release| release.trim_end().to_owned())
        .unwrap_or_default()
}

struct RoutedActions {
    files: Arc<NativeActions>,
    managers: ManagerExecutor,
}

impl ActionPort for RoutedActions {
    fn apply(
        &self,
        plan: &ActionPlan,
        options: ApplyOptions,
        cancel: &CancelToken,
    ) -> Result<ActionResult> {
        if plan.operation == ActionOperation::Manager {
            self.managers.apply(plan, options, cancel)
        } else {
            self.files.apply(plan, options, cancel)
        }
    }

    fn restore(&self, journal_id: &str, cancel: &CancelToken) -> Result<ActionResult> {
        self.files.restore(journal_id, cancel)
    }
}

struct TerminalAdmin(Arc<dyn AdminPort>);

impl TerminalAdmin {
    fn ask(&self, may_prompt: bool, cancel: &CancelToken) -> AdminAccess {
        let access = self.0.access(cancel);
        if !may_prompt || access != AdminAccess::NeedsPassword {
            return access;
        }
        match PasswordPrompt::open() {
            Ok(prompt) => self.ask_on(&prompt, cancel),
            Err(error) => AdminAccess::Unavailable(error.to_string()),
        }
    }

    fn ask_on(&self, prompt: &PasswordPrompt, cancel: &CancelToken) -> AdminAccess {
        let mut rejection = String::new();
        for _ in 0..PASSWORD_ATTEMPTS {
            let question = format!("{rejection}Password for sudo (Enter alone declines): ");
            let secret = match prompt.read(&question, cancel) {
                Ok(Some(secret)) => secret,
                Ok(None) => return AdminAccess::Unavailable("no password was given.".into()),
                Err(error) => return AdminAccess::Unavailable(error.to_string()),
            };
            match self.0.unlock(&secret, cancel) {
                AdminVerdict::Granted => return AdminAccess::Ready,
                AdminVerdict::Rejected(reason) => rejection = format!("{reason}\n"),
                AdminVerdict::Unavailable(reason) => return AdminAccess::Unavailable(reason),
                AdminVerdict::Cancelled => {
                    return AdminAccess::Unavailable("the password prompt was cancelled.".into());
                }
            }
        }
        AdminAccess::NeedsPassword
    }
}

impl Drop for TerminalAdmin {
    fn drop(&mut self) {
        self.0.release();
    }
}

struct TuiServices {
    dashboard: Arc<DashboardService>,
    scan: Arc<ScanService>,
    snapshots: Arc<SnapshotService>,
    explore: Arc<ExploreService>,
    find: Arc<FindService>,
    footprint: Arc<FootprintService>,
    plan: Arc<PlanService>,
    apply: Arc<ApplyService>,
    undo: Arc<UndoService>,
    admin: Arc<dyn AdminPort>,
    defaults: Defaults,
    home: RawPath,
}

impl Services for TuiServices {
    fn inventory(&self, _cancel: &CancelToken) -> Result<InventoryView> {
        self.dashboard.inventory()
    }

    fn scan(
        &self,
        roots: &[RawPath],
        overrides: &ScanOverrides,
        on_progress: &mut dyn FnMut(ScanProgress),
        cancel: &CancelToken,
    ) -> Result<ScanOutcome> {
        self.scan.run(roots, overrides, on_progress, cancel)
    }

    fn record(
        &self,
        summary: &ScanSummary,
        scope: &RecordedScope,
        _cancel: &CancelToken,
    ) -> Result<SnapshotSummary> {
        self.snapshots.record(summary, scope, Timestamp::now())
    }

    fn snapshots(&self, _cancel: &CancelToken) -> Result<Vec<SnapshotSummary>> {
        self.snapshots.list()
    }

    fn diff(&self, earlier: &str, later: &str, _cancel: &CancelToken) -> Result<DiffOutcome> {
        self.snapshots.diff(earlier, later)
    }

    fn prune(&self, limits: &RetentionLimits) -> Result<usize> {
        self.snapshots.prune(limits)
    }

    fn page(&self, request: &ExploreRequest, cancel: &CancelToken) -> Result<ExploreOutcome> {
        self.explore.page(request, cancel)
    }

    fn find(&self, request: &FindRequest, cancel: &CancelToken) -> Result<FindOutcome> {
        self.find.find(request, cancel)
    }

    fn discover(
        &self,
        request: &FootprintRequest,
        cancel: &CancelToken,
    ) -> Result<FootprintSummary> {
        self.footprint.discover(request, cancel)
    }

    fn plan(&self, request: &PlanRequest, cancel: &CancelToken) -> Result<PlanOutcome> {
        self.plan.plan(request, cancel)
    }

    fn apply(&self, request: &ApplyRequest, cancel: &CancelToken) -> Result<ApplyOutcome> {
        self.apply.apply(request, cancel)
    }

    fn history(
        &self,
        cursor: Option<&str>,
        limit: usize,
        _cancel: &CancelToken,
    ) -> Result<JournalPage> {
        self.undo.history(cursor, Some(limit))
    }

    fn restore(&self, journal_id: &str, cancel: &CancelToken) -> Result<UndoOutcome> {
        self.undo.restore(journal_id, cancel)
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
        Timestamp::now()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::sync::Mutex;

    use disktop_core::domain::models::CapabilityStatus;
    use disktop_core::ports::admin::Secret;
    use disktop_core::ports::providers::{ToolOutput, ToolPort};
    use disktop_platform::tools::is_allowed_query;

    use crate::commands::testing::{Nothing, capability};
    use crate::process_io::tests::pseudo_terminal;

    #[derive(Default)]
    struct Asked(Mutex<BTreeSet<String>>);

    impl ToolPort for Asked {
        fn run(&self, name: &str, arguments: &[&str], _: &CancelToken) -> ToolOutput {
            assert!(is_allowed_query(name, arguments), "{name} {arguments:?}");
            self.0.lock().unwrap().insert(name.into());
            let scan = name == "smartctl" && arguments[0] == "--scan";
            ToolOutput {
                capability: capability(CapabilityStatus::Available, "answered"),
                stdout: if scan {
                    r#"{"devices":[{"name":"/dev/sda","type":"sat"}]}"#.into()
                } else {
                    String::new()
                },
                stderr: String::new(),
                exit_code: Some(0),
            }
        }
    }

    #[test]
    fn every_query_the_detectors_make_is_on_the_allowlist() {
        let tools = Arc::new(Asked::default());
        let environment = DiscoveryEnvironment {
            home: RawPath::from_utf8("/home/example"),
            variables: BTreeMap::new(),
            user_id: 1000,
            now: Timestamp::from_millis(0),
            stale_after_days: 180,
            app_image_roots: Vec::new(),
            artifact_directories: Vec::new(),
            large_log_bytes: 0,
            max_findings_per_provider: 100,
            rules: Vec::new(),
            paths: Arc::new(Nothing),
            tools: tools.clone(),
            index: Arc::new(Nothing),
        };
        let providers = create_built_in_providers(BuiltInProviderPorts {
            packages: Arc::new(PackageInventory::new(tools.clone())),
            managers: None,
        });
        let cancel = CancelToken::new();
        for provider in providers {
            provider.probe(&environment, &cancel).unwrap();
            provider.discover(&environment, &cancel).unwrap();
        }
        let asked: Vec<String> = tools.0.lock().unwrap().iter().cloned().collect();
        assert_eq!(
            asked,
            [
                "btrfs",
                "dpkg-query",
                "flatpak",
                "journalctl",
                "lsof",
                "npm",
                "pacman",
                "pip",
                "rpm",
                "smartctl",
                "snap",
                "zfs"
            ]
        );
    }

    struct Slow {
        keyboard: File,
        offered: Mutex<Vec<Vec<u8>>>,
    }

    impl AdminPort for Slow {
        fn access(&self, _: &CancelToken) -> AdminAccess {
            unreachable!("the prompt is already open")
        }

        fn unlock(&self, secret: &Secret, _: &CancelToken) -> AdminVerdict {
            let mut offered = self.offered.lock().unwrap();
            offered.push(secret.as_bytes().to_vec());
            if secret.as_bytes() == b"typed early" {
                return AdminVerdict::Granted;
            }
            (&self.keyboard).write_all(b"typed early\n").unwrap();
            AdminVerdict::Rejected("sudo did not accept the password.".into())
        }

        fn confirm_access(&self, _: &CancelToken) -> AdminAccess {
            unreachable!("a scan confirms nothing")
        }

        fn confirm(&self, _: &Secret, _: &CancelToken) -> AdminVerdict {
            unreachable!("a scan confirms nothing")
        }

        fn release(&self) {}
    }

    #[test]
    fn a_password_typed_while_sudo_rejects_the_last_one_is_never_echoed() {
        let (mut screen, terminal) = pseudo_terminal();
        let admin = Arc::new(Slow {
            keyboard: screen.try_clone().unwrap(),
            offered: Mutex::default(),
        });
        let prompt = PasswordPrompt::new(terminal.try_clone().unwrap()).unwrap();
        screen.write_all(b"nope\n").unwrap();
        let access = TerminalAdmin(admin.clone()).ask_on(&prompt, &CancelToken::new());
        assert_eq!(access, AdminAccess::Ready);
        assert_eq!(
            *admin.offered.lock().unwrap(),
            [b"nope".to_vec(), b"typed early".to_vec()]
        );
        let expected = "Password for sudo (Enter alone declines): \r\n\
             sudo did not accept the password.\r\n\
             Password for sudo (Enter alone declines): \r\n";
        let mut shown = vec![0_u8; expected.len()];
        screen.read_exact(&mut shown).unwrap();
        assert_eq!(std::str::from_utf8(&shown).unwrap(), expected);
    }

    #[test]
    fn a_typed_path_resolves_the_way_the_shell_user_expects() {
        for (path, resolved) in [
            (".", "/home/me"),
            ("", "/home/me"),
            ("a//b/./c/", "/home/me/a/b/c"),
            ("../you", "/home/you"),
            ("../../../..", "/"),
            ("/var/../srv/", "/srv"),
        ] {
            assert_eq!(
                resolve_path(Path::new("/home/me"), path).display(),
                resolved,
                "{path}"
            );
        }
    }
}
