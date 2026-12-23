use std::collections::BTreeSet;
use std::sync::Arc;

use disktop_core::domain::actions::{
    ActionOperation, ActionPlan, ActionResult, SourceDisposition, is_expired,
    requires_acknowledgement, state_after_verification, verify,
};
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode as Code};
use disktop_core::domain::models::Capability;
use disktop_core::domain::paths::RawPath;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::{ActionPort, ApplyOptions, PlanStore};
use disktop_core::{CancelToken, Error, Result};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApplyRequest {
    pub plan_id: String,
    pub confirmed: bool,
    pub acknowledge_permanent: bool,
    pub interactive: bool,
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum ApplyOutcome {
    Applied {
        plan: ActionPlan,
        result: ActionResult,
        observed_free_space_change: Option<i128>,
        notes: Vec<String>,
    },
    Refused(OperationFailure),
    Unavailable(Capability),
}

pub type CurrentRuleHashes = Arc<dyn Fn() -> BTreeSet<String> + Send + Sync>;

#[derive(Clone)]
pub struct ApplyDependencies {
    pub store: Arc<dyn PlanStore>,
    pub actions: Arc<dyn ActionPort>,
    pub now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    pub current_rule_hashes: Option<CurrentRuleHashes>,
    pub effective_user_id: Option<u64>,
}

const CONCURRENCY_NOTE: &str = "Other processes write to the same filesystem, so the observed free-space change is not only this action's doing.";
const MANAGER_NOTE: &str = "What a manager reports about its own size is an estimate; the free-space readings are the measurement.";
const TRASH_NOTE: &str =
    "A Trash move on the same filesystem usually frees nothing until Trash is emptied.";
const CANCELLED: &str = "The action was cancelled before it started; no files were changed.";

pub struct ApplyService {
    dependencies: ApplyDependencies,
}

impl ApplyService {
    pub fn new(dependencies: ApplyDependencies) -> Self {
        Self { dependencies }
    }

    pub fn apply(&self, request: &ApplyRequest, cancel: &CancelToken) -> Result<ApplyOutcome> {
        if cancel.is_cancelled() {
            return refuse(Code::Cancelled, CANCELLED);
        }
        let Some(plan) = self.dependencies.store.get(&request.plan_id)? else {
            return refuse(
                Code::InvalidPlan,
                format!(
                    "No reviewed plan called '{}' is stored. Run 'disktop clean plan' first.",
                    request.plan_id
                ),
            );
        };
        if let Some(failure) = self.refusal(&plan, request) {
            return Ok(ApplyOutcome::Refused(failure));
        }
        if cancel.is_cancelled() {
            return refuse(Code::Cancelled, CANCELLED);
        }

        let options = ApplyOptions {
            interactive: request.interactive,
        };
        let mut result = match self.dependencies.actions.apply(&plan, options, cancel) {
            Ok(result) => result,
            Err(Error::CapabilityUnavailable(capability)) => {
                return Ok(ApplyOutcome::Unavailable(capability));
            }
            Err(Error::StartupRefused(failure)) => return Ok(ApplyOutcome::Refused(failure)),
            Err(error) => return Err(error),
        };

        let checks = verify(&plan, &result);
        if plan.operation == ActionOperation::Manager {
            result.verification.extend(checks);
        } else {
            result.verification = checks;
        }
        result.state = state_after_verification(result.state, &result.verification);
        result.plan_id.clone_from(&plan.id);

        let observed_free_space_change = result
            .free_bytes_after
            .zip(result.free_bytes_before)
            .map(|(after, before)| i128::from(after) - i128::from(before));
        let mut notes = Vec::new();
        if plan.operation == ActionOperation::Manager {
            notes.push(MANAGER_NOTE.into());
        }
        if plan.operation == ActionOperation::Trash
            || plan.source_disposition == Some(SourceDisposition::Trash)
        {
            notes.push(TRASH_NOTE.into());
        }
        notes.push(CONCURRENCY_NOTE.into());

        Ok(ApplyOutcome::Applied {
            plan,
            result,
            observed_free_space_change,
            notes,
        })
    }

    fn refusal(&self, plan: &ActionPlan, request: &ApplyRequest) -> Option<OperationFailure> {
        let id = &plan.id;
        let irreversible = requires_acknowledgement(plan);
        let (code, message) = if !request.confirmed {
            (
                Code::InvalidInput,
                format!("Applying {id} needs --yes. It would {}.", describe(plan)),
            )
        } else if self.dependencies.effective_user_id == Some(0)
            && plan.operation != ActionOperation::Manager
        {
            (
                Code::PermissionDenied,
                format!(
                    "{id} changes files directly, and Disktop running as root changes no file itself. Apply it as the user who owns them."
                ),
            )
        } else if is_expired(plan, (self.dependencies.now)()) {
            (
                Code::InvalidPlan,
                format!(
                    "{id} expired at {} and describes a filesystem that may have moved on. Plan it again.",
                    plan.expires_at
                ),
            )
        } else if self.rule_changed(plan) {
            (
                Code::InvalidPlan,
                format!(
                    "{id} was reviewed against a cleanup rule that has since been changed or removed from config.toml. Plan it again so you can see what the rule selects now."
                ),
            )
        } else if irreversible && !request.acknowledge_permanent {
            (
                Code::InvalidPlan,
                format!(
                    "{id} removes data permanently. Add --permanent to acknowledge that it cannot be undone."
                ),
            )
        } else if !irreversible && request.acknowledge_permanent {
            (
                Code::InvalidPlan,
                format!(
                    "{id} moves its targets to Trash. --permanent acknowledges a plan that is already irreversible; it cannot turn this one into one. Plan the permanent removal instead."
                ),
            )
        } else {
            return None;
        };
        Some(OperationFailure::new(code, message))
    }

    fn rule_changed(&self, plan: &ActionPlan) -> bool {
        match (&plan.rule_hash, &self.dependencies.current_rule_hashes) {
            (Some(hash), Some(current)) => !current().contains(hash),
            _ => false,
        }
    }
}

fn describe(plan: &ActionPlan) -> String {
    let scope = &plan.scope_summary;
    let afterwards = if plan.source_disposition == Some(SourceDisposition::Permanent) {
        ", then remove the originals permanently"
    } else {
        ", then move the originals to Trash"
    };
    let place = |path: &Option<RawPath>, otherwise: &str| {
        path.as_ref()
            .map_or_else(|| otherwise.to_owned(), RawPath::display)
    };
    match plan.operation {
        ActionOperation::Trash => format!("move {scope} to Trash"),
        ActionOperation::EmptyTrash => {
            format!("empty {scope}, which releases everything Disktop has moved there")
        }
        ActionOperation::Move => format!(
            "copy {scope} to {}{afterwards}",
            place(&plan.destination, "another disk")
        ),
        ActionOperation::Compress => format!(
            "compress {scope} into {}{afterwards}",
            place(&plan.destination, "an archive beside it")
        ),
        ActionOperation::Manager => format!(
            "run {}, which cannot be undone",
            plan.manager_scope
                .as_deref()
                .unwrap_or("the manager's reviewed command")
        ),
        ActionOperation::DedupHardlink => format!(
            "replace {scope} with links to {}, which cannot be undone",
            place(&plan.keep_path, "the copy being kept")
        ),
        ActionOperation::Permanent => format!("remove {scope} permanently"),
    }
}

fn refuse(code: Code, message: impl Into<String>) -> Result<ApplyOutcome> {
    Ok(ApplyOutcome::Refused(OperationFailure::new(code, message)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::actions::{
        ActionState, EntryFingerprint, PlanInput, PlannedEntry, VerificationCheck,
        VerificationKind, VerificationOutcome, build_plan,
    };
    use disktop_core::domain::managers::{
        ManagerActionId, ManagerCount, ManagerPreview, ManagerScopeInput, manager_scope,
    };
    use disktop_core::domain::models::{CapabilityStatus, EntryKind};
    use std::sync::Mutex;

    struct Fake {
        stored: Option<ActionPlan>,
        answer: Result<ActionResult>,
        cancel_on_get: Option<CancelToken>,
        applied: Mutex<Vec<(ActionPlan, ApplyOptions)>>,
    }

    impl PlanStore for Fake {
        fn save(&self, _: &ActionPlan) -> Result<()> {
            unreachable!()
        }

        fn get(&self, id: &str) -> Result<Option<ActionPlan>> {
            if let Some(cancel) = &self.cancel_on_get {
                cancel.cancel();
            }
            Ok(self.stored.clone().filter(|plan| plan.id == id))
        }

        fn list(&self) -> Result<Vec<ActionPlan>> {
            unreachable!()
        }

        fn prune(&self, _: Timestamp) -> Result<usize> {
            unreachable!()
        }
    }

    impl ActionPort for Fake {
        fn apply(
            &self,
            plan: &ActionPlan,
            options: ApplyOptions,
            _: &CancelToken,
        ) -> Result<ActionResult> {
            self.applied.lock().unwrap().push((plan.clone(), options));
            self.answer.clone()
        }

        fn restore(&self, _: &str, _: &CancelToken) -> Result<ActionResult> {
            unreachable!()
        }
    }

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_iso(text).unwrap()
    }

    fn input(operation: ActionOperation) -> PlanInput {
        PlanInput {
            operation,
            provider_id: "cache.language".into(),
            finding_id: Some("cache.language:pip".into()),
            scope_summary: "1 directory under ~/.cache".into(),
            created_at: at("2026-10-01T09:00:00.000Z"),
            expiry_minutes: 60,
            entries: vec![PlannedEntry {
                path: RawPath::from_utf8("/home/example/.cache/pip"),
                expected: EntryFingerprint {
                    device: 66306,
                    inode: 1_179_651,
                    mount_id: "29".into(),
                    kind: EntryKind::Directory,
                    apparent_bytes: 4096,
                    modified_nanoseconds: 1_758_000_000_123_456_789,
                },
                subtree: None,
                reviewed_bytes: 41_943_040,
            }],
            manager: None,
            regeneration_cost: None,
            destination: None,
            source_disposition: None,
            keep_path: None,
            rule_hash: None,
            warnings: Vec::new(),
            id: None,
        }
    }

    fn plan(operation: ActionOperation) -> ActionPlan {
        build_plan(input(operation)).unwrap()
    }

    fn move_plan() -> ActionPlan {
        build_plan(PlanInput {
            destination: Some(RawPath::from_utf8("/mnt/archive")),
            source_disposition: Some(SourceDisposition::Trash),
            ..input(ActionOperation::Move)
        })
        .unwrap()
    }

    fn rule_plan() -> ActionPlan {
        build_plan(PlanInput {
            provider_id: "rules".into(),
            finding_id: Some("rules:old".into()),
            rule_hash: Some("b".repeat(64)),
            ..input(ActionOperation::Trash)
        })
        .unwrap()
    }

    fn manager_plan() -> ActionPlan {
        let scope = manager_scope(ManagerScopeInput {
            action: ManagerActionId::DockerPruneBuildCache,
            items: Vec::new(),
            parameters: Default::default(),
            count: ManagerCount::Unknown,
            estimated_bytes: None,
            preview: ManagerPreview::None,
        })
        .unwrap();
        build_plan(PlanInput {
            entries: Vec::new(),
            manager: Some(scope),
            ..input(ActionOperation::Manager)
        })
        .unwrap()
    }

    fn result() -> ActionResult {
        ActionResult {
            plan_id: String::new(),
            completed: 1,
            skipped: 0,
            failed: 0,
            selected_bytes: Some(41_943_040),
            bytes_moved_to_trash: 41_943_040,
            free_bytes_before: Some(42_949_672_960),
            free_bytes_after: Some(42_949_672_960),
            state: ActionState::Complete,
            journal_id: "act-1759305679004-9f2c1ab07d4e5610".into(),
            undo_available: true,
            verification: Vec::new(),
        }
    }

    fn manager_result(command: VerificationOutcome) -> ActionResult {
        let check = |check, outcome| VerificationCheck {
            check,
            outcome,
            detail: "checked".into(),
        };
        ActionResult {
            completed: 0,
            selected_bytes: None,
            bytes_moved_to_trash: 0,
            free_bytes_before: Some(5000),
            free_bytes_after: Some(1000),
            verification: vec![
                check(
                    VerificationKind::ManagerVerified,
                    VerificationOutcome::Passed,
                ),
                check(VerificationKind::ManagerCommand, command),
            ],
            ..result()
        }
    }

    struct Case {
        fake: Arc<Fake>,
        dependencies: ApplyDependencies,
        request: ApplyRequest,
        cancel: CancelToken,
    }

    fn case(stored: ActionPlan, answer: Result<ActionResult>) -> Case {
        let request = ApplyRequest {
            plan_id: stored.id.clone(),
            confirmed: true,
            acknowledge_permanent: requires_acknowledgement(&stored),
            interactive: false,
        };
        case_with(
            Fake {
                stored: Some(stored),
                answer,
                cancel_on_get: None,
                applied: Mutex::default(),
            },
            request,
        )
    }

    fn case_with(fake: Fake, request: ApplyRequest) -> Case {
        let fake = Arc::new(fake);
        Case {
            dependencies: ApplyDependencies {
                store: fake.clone(),
                actions: fake.clone(),
                now: Arc::new(|| at("2026-10-01T09:00:00.000Z")),
                current_rule_hashes: None,
                effective_user_id: Some(1000),
            },
            cancel: fake.cancel_on_get.clone().unwrap_or_default(),
            fake,
            request,
        }
    }

    impl Case {
        fn run(&self) -> ApplyOutcome {
            ApplyService::new(self.dependencies.clone())
                .apply(&self.request, &self.cancel)
                .unwrap()
        }

        fn applied(&self) -> (ActionResult, Option<i128>, Vec<String>) {
            match self.run() {
                ApplyOutcome::Applied {
                    plan,
                    result,
                    observed_free_space_change,
                    notes,
                } => {
                    assert_eq!(result.plan_id, plan.id);
                    assert_eq!(self.fake.applied.lock().unwrap().len(), 1);
                    (result, observed_free_space_change, notes)
                }
                other => panic!("{other:?}"),
            }
        }

        fn assert_refused(&self, code: Code, text: &str) -> String {
            match self.run() {
                ApplyOutcome::Refused(failure) => {
                    assert_eq!(failure.code, code, "{}", failure.message);
                    assert!(failure.message.contains(text), "{}", failure.message);
                    assert!(self.fake.applied.lock().unwrap().is_empty());
                    failure.message
                }
                other => panic!("{other:?}"),
            }
        }
    }

    fn outcome_of(result: &ActionResult, kind: VerificationKind) -> Option<VerificationOutcome> {
        result
            .verification
            .iter()
            .find(|check| check.check == kind)
            .map(|check| check.outcome)
    }

    #[test]
    fn an_unknown_plan_is_refused() {
        let mut unknown = case(plan(ActionOperation::Trash), Ok(result()));
        unknown.request.plan_id = "plan-absent".into();
        unknown.assert_refused(Code::InvalidPlan, "'plan-absent'");
    }

    #[test]
    fn an_unconfirmed_apply_says_what_it_would_do() {
        for (stored, text) in [
            (
                plan(ActionOperation::Trash),
                "It would move 1 directory under ~/.cache to Trash.",
            ),
            (
                plan(ActionOperation::Permanent),
                "remove 1 directory under ~/.cache permanently.",
            ),
            (
                move_plan(),
                "copy 1 directory under ~/.cache to /mnt/archive, then move the originals to Trash.",
            ),
            (manager_plan(), "docker builder prune --force"),
        ] {
            let mut unconfirmed = case(stored, Ok(result()));
            unconfirmed.request.confirmed = false;
            unconfirmed.assert_refused(Code::InvalidInput, text);
        }
    }

    #[test]
    fn an_expired_plan_is_refused() {
        let mut expired = case(plan(ActionOperation::Trash), Ok(result()));
        expired.dependencies.now = Arc::new(|| at("2026-10-01T10:00:01.000Z"));
        expired.assert_refused(Code::InvalidPlan, "expired at 2026-10-01T10:00:00.000Z");
    }

    #[test]
    fn permanence_is_acknowledged_and_never_created() {
        for (stored, text) in [
            (plan(ActionOperation::Permanent), "Add --permanent"),
            (manager_plan(), "Add --permanent"),
            (plan(ActionOperation::Trash), "moves its targets to Trash"),
        ] {
            let mut mismatched = case(stored, Ok(result()));
            mismatched.request.acknowledge_permanent ^= true;
            mismatched.assert_refused(Code::InvalidPlan, text);
        }
        let permanent = case(plan(ActionOperation::Permanent), Ok(result()));
        permanent.applied();
        assert_eq!(
            permanent.fake.applied.lock().unwrap()[0].0.operation,
            ActionOperation::Permanent
        );
    }

    #[test]
    fn a_result_keeps_its_byte_counts_apart() {
        let (result, observed, notes) = case(plan(ActionOperation::Trash), Ok(result())).applied();
        assert_eq!(result.selected_bytes, Some(41_943_040));
        assert_eq!(result.bytes_moved_to_trash, 41_943_040);
        assert_eq!(result.state, ActionState::Complete);
        assert_eq!(observed, Some(0));
        assert_eq!(notes, [TRASH_NOTE, CONCURRENCY_NOTE]);
        assert_eq!(
            outcome_of(&result, VerificationKind::FreeSpaceRead),
            Some(VerificationOutcome::Passed)
        );
        assert_eq!(
            outcome_of(&result, VerificationKind::DestinationPresent),
            None
        );
    }

    #[test]
    fn unread_free_space_stays_unknown() {
        let (result, observed, _) = case(
            plan(ActionOperation::Trash),
            Ok(ActionResult {
                free_bytes_after: None,
                ..result()
            }),
        )
        .applied();
        assert_eq!(observed, None);
        assert_eq!(
            outcome_of(&result, VerificationKind::FreeSpaceRead),
            Some(VerificationOutcome::Unavailable)
        );
    }

    #[test]
    fn an_unfinished_item_makes_the_action_partial() {
        for (skipped, failed) in [(1, 0), (0, 1)] {
            let (result, ..) = case(
                plan(ActionOperation::Trash),
                Ok(ActionResult {
                    completed: 0,
                    skipped,
                    failed,
                    bytes_moved_to_trash: 0,
                    ..result()
                }),
            )
            .applied();
            assert_eq!(result.state, ActionState::Partial);
            assert_eq!((result.skipped, result.failed), (skipped, failed));
            assert_eq!(result.bytes_moved_to_trash, 0);
            let disposed = result
                .verification
                .iter()
                .find(|check| check.check == VerificationKind::SourceDisposed)
                .unwrap();
            assert_eq!(disposed.outcome, VerificationOutcome::Failed);
            assert!(
                disposed
                    .detail
                    .contains(&format!("{skipped} skipped and {failed} failed"))
            );
        }
    }

    #[test]
    fn a_rule_plan_needs_its_rule_unchanged() {
        let hashes = |letter: &str| -> Option<CurrentRuleHashes> {
            let hash = letter.repeat(64);
            Some(Arc::new(move || BTreeSet::from([hash.clone()])))
        };
        for (stored, current, allowed) in [
            (rule_plan(), hashes("b"), true),
            (rule_plan(), hashes("c"), false),
            (rule_plan(), Some(Arc::new(BTreeSet::new) as _), false),
            (rule_plan(), None, true),
            (plan(ActionOperation::Trash), hashes("d"), true),
        ] {
            let mut ruled = case(stored, Ok(result()));
            ruled.dependencies.current_rule_hashes = current;
            if allowed {
                ruled.applied();
            } else {
                ruled.assert_refused(Code::InvalidPlan, "cleanup rule");
            }
        }
    }

    #[test]
    fn a_move_reports_its_destination_and_the_trash_note() {
        for (completed, failed, expected) in [
            (1, 0, VerificationOutcome::Passed),
            (0, 1, VerificationOutcome::Unavailable),
        ] {
            let (result, _, notes) = case(
                move_plan(),
                Ok(ActionResult {
                    completed,
                    failed,
                    ..result()
                }),
            )
            .applied();
            let check = result
                .verification
                .iter()
                .find(|check| check.check == VerificationKind::DestinationPresent)
                .unwrap();
            assert_eq!(check.outcome, expected);
            assert!(check.detail.contains("/mnt/archive"));
            assert!(!check.detail.contains("Nothing was published"));
            assert_eq!(notes[0], TRASH_NOTE);
        }
    }

    #[test]
    fn a_manager_result_keeps_its_checks_and_adds_free_space() {
        for (command, state) in [
            (VerificationOutcome::Passed, ActionState::Complete),
            (VerificationOutcome::Failed, ActionState::Partial),
        ] {
            let mut managed = case(manager_plan(), Ok(manager_result(command)));
            managed.request.interactive = true;
            managed.dependencies.effective_user_id = Some(0);
            let (result, observed, notes) = managed.applied();
            let checks: Vec<VerificationKind> = result
                .verification
                .iter()
                .map(|check| check.check)
                .collect();
            assert_eq!(
                checks,
                [
                    VerificationKind::ManagerVerified,
                    VerificationKind::ManagerCommand,
                    VerificationKind::FreeSpaceRead
                ]
            );
            assert_eq!(result.state, state);
            assert_eq!(observed, Some(-4000));
            assert_eq!(notes, [MANAGER_NOTE, CONCURRENCY_NOTE]);
            assert!(managed.fake.applied.lock().unwrap()[0].1.interactive);
        }
    }

    #[test]
    fn root_applies_only_manager_plans() {
        let mut as_root = case(plan(ActionOperation::Trash), Ok(result()));
        as_root.dependencies.effective_user_id = Some(0);
        as_root.assert_refused(Code::PermissionDenied, "running as root");
    }

    #[test]
    fn a_cancelled_apply_never_reaches_the_action_port() {
        let early = case(plan(ActionOperation::Trash), Ok(result()));
        early.cancel.cancel();
        early.assert_refused(Code::Cancelled, "no files were changed");

        let stored = plan(ActionOperation::Trash);
        let request = ApplyRequest {
            plan_id: stored.id.clone(),
            confirmed: true,
            ..Default::default()
        };
        let while_loading = case_with(
            Fake {
                stored: Some(stored),
                answer: Ok(result()),
                cancel_on_get: Some(CancelToken::new()),
                applied: Mutex::default(),
            },
            request,
        );
        while_loading.assert_refused(Code::Cancelled, "no files were changed");
    }

    #[test]
    fn engine_refusals_become_outcomes_and_faults_stay_errors() {
        let failure = OperationFailure::new(Code::ChangedTarget, "it changed");
        let capability = Capability {
            status: CapabilityStatus::UnsupportedKernel,
            explanation: "openat2 is missing".into(),
        };
        for (error, expected) in [
            (
                Error::StartupRefused(failure.clone()),
                Some(ApplyOutcome::Refused(failure)),
            ),
            (
                Error::CapabilityUnavailable(capability.clone()),
                Some(ApplyOutcome::Unavailable(capability)),
            ),
            (Error::Internal("the engine closed".into()), None),
        ] {
            let failing = case(plan(ActionOperation::Trash), Err(error.clone()));
            let outcome =
                ApplyService::new(failing.dependencies).apply(&failing.request, &failing.cancel);
            assert_eq!(outcome, expected.ok_or(error));
        }
    }
}
