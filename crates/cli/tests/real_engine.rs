use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use disktop_core::domain::actions::{
    ActionOperation, ActionState, PlanInput, VerificationCheck, VerificationKind,
    VerificationOutcome, build_plan,
};
use disktop_core::domain::findings::SizeBasis;
use disktop_core::domain::managers::{
    ManagerActionId, ManagerAdapterId, ManagerCommand, ManagerCount, ManagerItem,
    ManagerParameters, ManagerPreview, ManagerPrivilege, ManagerScope, ManagerScopeInput,
    manager_scope,
};
use disktop_core::domain::paths::RawPath;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::{ActionJournalPort, ApplyOptions, JournalCommandState};
use disktop_core::ports::managers::{
    CommandRun, CommandRunner, CommandStatus, ItemVerdict, ManagerAdapter, ManagerDiscovery,
    ManagerPreviewOutcome, ManagerVerification, PreflightResult, RunOptions, VerdictOutcome,
};
use disktop_core::ports::providers::FootprintPort;
use disktop_core::ports::scan::Accounting;
use disktop_core::{CancelToken, Result};
use disktop_platform::actions::{NativeActionOptions, NativeActions};
use disktop_platform::engine_client::{ClientLimits, NativeHelperClient, StartEngine};
use disktop_platform::footprint::{IndexFootprint, IndexFootprintOptions};
use disktop_platform::managers::execute::ManagerExecutor;
use disktop_platform::scan::{NativeScanner, NativeScannerOptions};
use disktop_storage::snapshots::FileSnapshotStore;

fn sandbox(name: &str) -> PathBuf {
    let root =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    root
}

fn raw(path: &Path) -> RawPath {
    RawPath::from_bytes(path.as_os_str().as_encoded_bytes())
}

fn engine() -> StartEngine {
    Arc::new(|| {
        let program = Path::new(env!("CARGO_BIN_EXE_disktop"));
        NativeHelperClient::launch(program, &["__engine"], ClientLimits::default())
    })
}

#[derive(Default)]
struct Runner(Mutex<Vec<ManagerCommand>>);

impl CommandRunner for Runner {
    fn run(
        &self,
        command: &ManagerCommand,
        _: ManagerPrivilege,
        _: RunOptions,
        _: &CancelToken,
    ) -> CommandRun {
        self.0.lock().unwrap().push(command.clone());
        CommandRun {
            status: CommandStatus::Ran,
            exit_code: Some(0),
            output: "removed".into(),
            explanation: "docker finished.".into(),
        }
    }
}

struct Docker(String);

impl ManagerAdapter for Docker {
    fn id(&self) -> ManagerAdapterId {
        ManagerAdapterId::Docker
    }

    fn discover(&self, _: &CancelToken) -> Result<ManagerDiscovery> {
        unreachable!()
    }

    fn preview(
        &self,
        _: ManagerActionId,
        _: &ManagerParameters,
        _: &CancelToken,
    ) -> Result<ManagerPreviewOutcome> {
        unreachable!()
    }

    fn preflight(&self, _: &ManagerScope, _: &CancelToken) -> Result<PreflightResult> {
        Ok(PreflightResult::default())
    }

    fn verify(
        &self,
        _: &ManagerScope,
        attempted: &BTreeSet<usize>,
        _: &[CommandRun],
    ) -> Result<ManagerVerification> {
        let completed = ItemVerdict {
            outcome: VerdictOutcome::Completed,
            message: None,
        };
        Ok(ManagerVerification {
            verdicts: attempted
                .iter()
                .map(|position| (*position, completed.clone()))
                .collect(),
            observed: Vec::new(),
            checks: vec![VerificationCheck {
                check: VerificationKind::ManagerVerified,
                outcome: VerificationOutcome::Passed,
                detail: "listed again".into(),
            }],
        })
    }

    fn space_path(&self, _: &ManagerScope) -> Option<String> {
        Some(self.0.clone())
    }
}

#[test]
fn an_applied_manager_plan_leaves_a_complete_record_in_the_journal() {
    let root = sandbox("manager");
    let ids = ["a", "b"].map(|letter| letter.repeat(64));
    let scope = manager_scope(ManagerScopeInput {
        action: ManagerActionId::DockerRemoveStoppedContainers,
        items: ids
            .iter()
            .map(|id| ManagerItem {
                id: id.clone(),
                bytes: None,
            })
            .collect(),
        parameters: ManagerParameters::new(),
        count: ManagerCount::Exact(2),
        estimated_bytes: None,
        preview: ManagerPreview::Listed,
    });
    let plan = build_plan(PlanInput {
        operation: ActionOperation::Manager,
        provider_id: "managers".into(),
        finding_id: None,
        scope_summary: "2 stopped containers".into(),
        created_at: Timestamp::now(),
        expiry_minutes: 60,
        entries: Vec::new(),
        manager: Some(scope.unwrap()),
        regeneration_cost: None,
        destination: None,
        source_disposition: None,
        keep_path: None,
        rule_hash: None,
        warnings: Vec::new(),
        id: None,
    })
    .unwrap();
    let runner = Arc::new(Runner::default());
    let executor = ManagerExecutor::new(
        vec![Arc::new(Docker(root.display().to_string()))],
        runner.clone(),
        &raw(&root.join("state")),
        engine(),
    );
    let result = executor
        .apply(&plan, ApplyOptions::default(), &CancelToken::new())
        .unwrap();
    assert_eq!(result.state, ActionState::Complete);
    assert_eq!(runner.0.lock().unwrap().len(), 2);
    assert!(result.free_bytes_before.is_some() && result.free_bytes_after.is_some());

    let journal = NativeActions::new(NativeActionOptions {
        journal_directory: root.join("state"),
        home_trash_directory: root.join("trash"),
        start: engine(),
    });
    let record = journal.get(&result.journal_id).unwrap().unwrap();
    assert_eq!(record.operation, "manager");
    let commands = record.manager.unwrap().commands;
    assert_eq!(
        commands
            .iter()
            .map(|command| command.state)
            .collect::<Vec<_>>(),
        [JournalCommandState::Finished; 2]
    );
    assert!(record.items.iter().map(|item| item.path.display()).eq(ids));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_directory_that_does_not_exist_is_unknown_and_the_ones_beside_it_still_measure() {
    let root = sandbox("footprint");
    let held = root.join("held");
    fs::create_dir(&held).unwrap();
    fs::write(held.join("data"), vec![1; 65_536]).unwrap();
    let scanner = Arc::new(NativeScanner::new(NativeScannerOptions {
        index_directory: root.join("index"),
        max_index_bytes: None,
        keep_scans: None,
        start: engine(),
        start_administrator: Arc::new(|_| engine()()),
    }));
    let footprints = IndexFootprint::new(IndexFootprintOptions {
        measurement: scanner.clone(),
        index: scanner,
        snapshots: Arc::new(FileSnapshotStore::new(&root)),
        home: None,
        accounting: Accounting::Apparent,
        cross_filesystems: false,
        excludes: Vec::new(),
    });
    let paths = [raw(&held), raw(&root.join("never-created"))];
    let reading = footprints.measure(&paths, &CancelToken::new()).unwrap();
    assert!(reading.measurements[0].bytes >= Some(65_536));
    assert_eq!(
        (reading.measurements[1].bytes, reading.measurements[1].basis),
        (None, SizeBasis::Unknown)
    );
    fs::remove_dir_all(root).unwrap();
}
