use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use disktop_core::domain::actions::{
    ActionPlan, ActionResult, VerificationCheck, VerificationKind, VerificationOutcome,
};
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::managers::ManagerScope;
use disktop_core::domain::models::{Bytes, Capability, CapabilityStatus};
use disktop_core::domain::paths::{RawPath, sanitize_text};
use disktop_core::ports::actions::ApplyOptions;
use disktop_core::ports::managers::{
    CommandRun, CommandRunner, CommandStatus, ItemVerdict, ManagerAdapter, RunOptions,
    VerdictOutcome,
};
use disktop_core::{CancelToken, Error, Result};
use serde_json::{Value, json};

use super::support::{check, only_check};
use crate::actions::refuse_error;
use crate::engine_client::{NativeHelperClient, StartEngine};
use crate::engine_protocol::parse_action_result;
use crate::inventory::statfs::StatfsReader;

const NOT_RUN: &str = "Stopped before this command; it was never run.";

pub trait ManagerJournal {
    fn record(&mut self, operation: &str, arguments: Value) -> Result<Value>;
}

impl ManagerJournal for NativeHelperClient {
    fn record(&mut self, operation: &str, arguments: Value) -> Result<Value> {
        // Never the caller's token: a cancelled journal write leaves a finished command uncertain for good.
        let event = self.request(operation, arguments, &CancelToken::new())?;
        refuse_error(&event, self)?;
        Ok(event.field("result").clone())
    }
}

type OpenJournal = Box<dyn Fn() -> Result<Box<dyn ManagerJournal>> + Send + Sync>;
type FreeBytes = Box<dyn Fn(&str) -> Option<Bytes> + Send + Sync>;

pub struct ManagerExecutor {
    adapters: Vec<Arc<dyn ManagerAdapter>>,
    runner: Arc<dyn CommandRunner>,
    journal_directory: String,
    open_journal: OpenJournal,
    free_bytes: FreeBytes,
}

impl ManagerExecutor {
    pub fn new(
        adapters: Vec<Arc<dyn ManagerAdapter>>,
        runner: Arc<dyn CommandRunner>,
        journal_directory: &RawPath,
        start: StartEngine,
    ) -> Self {
        let statfs = StatfsReader::new();
        Self {
            adapters,
            runner,
            journal_directory: journal_directory.base64(),
            open_journal: Box::new(move || Ok(Box::new(start()?))),
            free_bytes: Box::new(move |path| {
                let reading = statfs.read(&RawPath::from_utf8(path)).ok()?;
                reading.available_blocks.checked_mul(reading.block_size)
            }),
        }
    }

    pub fn apply(
        &self,
        plan: &ActionPlan,
        options: ApplyOptions,
        cancel: &CancelToken,
    ) -> Result<ActionResult> {
        let scope = plan.manager.as_ref().ok_or_else(|| {
            Error::Internal(format!(
                "Plan {} reached the manager executor without a manager selection",
                plan.id
            ))
        })?;
        let adapter = self
            .adapters
            .iter()
            .find(|adapter| adapter.id() == scope.adapter)
            .ok_or_else(|| {
                Error::CapabilityUnavailable(Capability {
                    status: CapabilityStatus::MissingTool,
                    explanation: format!(
                        "Disktop has no {} adapter on this machine.",
                        scope.adapter.as_str()
                    ),
                })
            })?;

        check(cancel)?;
        let preflight = adapter.preflight(scope, cancel)?;
        check(cancel)?;
        if let Some(message) = preflight.refusal {
            return Err(Error::StartupRefused(OperationFailure::new(
                OperationFailureCode::ChangedTarget,
                message,
            )));
        }

        let mut journal = (self.open_journal)()?;
        let space_path = adapter.space_path(scope);
        let free_bytes = || space_path.as_deref().and_then(&self.free_bytes);
        let begun = journal.record(
            "manager-begin",
            self.begin_arguments(plan, scope, free_bytes()),
        )?;
        let action_id = begun["actionId"].as_str().ok_or_else(|| {
            Error::Internal("The helper began a manager action without naming it.".into())
        })?;

        let mut progress = Progress {
            skipped: preflight.skipped,
            ..Progress::default()
        };
        for (index, command) in scope.commands.iter().enumerate() {
            let positions = if scope.per_item {
                index..index + 1
            } else {
                0..scope.items.len()
            };
            if scope.per_item && progress.skipped.contains_key(&index) {
                continue;
            }
            if progress.stopped.is_none() && cancel.is_cancelled() {
                progress.stopped = Some(NOT_RUN.into());
            }
            if progress.stopped.is_some() {
                progress.skip(positions);
                continue;
            }

            let entry = |phase: &str| {
                json!({
                    "journalDirectory": self.journal_directory,
                    "actionId": action_id,
                    "command": index.to_string(),
                    "phase": phase,
                })
            };
            journal.record("manager-append", entry("started"))?;
            let options = RunOptions {
                interactive: options.interactive,
            };
            let run = self.runner.run(command, scope.privilege, options, cancel);
            let mut finished = entry("finished");
            if let Some(exit_code) = run.exit_code {
                finished["exitCode"] = exit_code.to_string().into();
            }
            finished["output"] = if run.output.is_empty() {
                run.explanation.as_str().into()
            } else {
                run.output.as_str().into()
            };
            journal.record("manager-append", finished)?;

            let ran = run.status == CommandStatus::Ran;
            if ran || run.status == CommandStatus::Cancelled {
                if scope.per_item && ran && run.exit_code != Some(0) {
                    let status = run.exit_code.map_or("null".into(), |code| code.to_string());
                    progress.exit_failures.insert(
                        index,
                        format!(
                            "{} exited with status {status}, so Disktop does not count it as removed.",
                            command.tool
                        ),
                    );
                }
                progress
                    .attempted
                    .extend(positions.filter(|position| !progress.skipped.contains_key(position)));
                if !ran {
                    progress.stopped = Some(NOT_RUN.into());
                }
            } else {
                progress.stopped = Some(match run.status {
                    CommandStatus::Denied => {
                        format!("Administrator rights were refused: {}", run.explanation)
                    }
                    CommandStatus::NotStarted => NOT_RUN.into(),
                    _ => run.explanation.clone(),
                });
                progress.skip(positions);
            }
            progress.runs.push(run);
        }

        let verification = adapter
            .verify(scope, &progress.attempted, &progress.runs)
            .unwrap_or_else(|error| {
                only_check(
                    VerificationOutcome::Unavailable,
                    format!(
                        "The result could not be checked: {}",
                        sanitize_text(&error.to_string())
                    ),
                )
            });
        let items: Vec<Value> = (0..scope.items.len())
            .map(|position| progress.verdict(position, verification.verdicts.get(&position)))
            .collect();
        let observed: Vec<Value> = verification
            .observed
            .iter()
            .map(|item| json!({ "id": item.id }))
            .collect();
        let mut arguments = json!({
            "journalDirectory": self.journal_directory,
            "actionId": action_id,
            "items": items,
            "observed": observed,
        });
        set_bytes(&mut arguments, "freeBytesAfter", free_bytes());
        let result = parse_action_result(&journal.record("manager-finish", arguments)?)?;

        let mut checks = verification.checks;
        checks.push(progress.command_check());
        Ok(ActionResult {
            plan_id: plan.id.clone(),
            verification: checks,
            ..result
        })
    }

    fn begin_arguments(
        &self,
        plan: &ActionPlan,
        scope: &ManagerScope,
        free_before: Option<Bytes>,
    ) -> Value {
        let commands: Vec<Value> = scope
            .commands
            .iter()
            .map(|command| json!({ "tool": command.tool, "arguments": command.arguments }))
            .collect();
        let items: Vec<Value> = scope
            .items
            .iter()
            .map(|item| {
                let mut entry = json!({ "id": item.id });
                set_bytes(&mut entry, "bytes", item.bytes);
                entry
            })
            .collect();
        let mut arguments = json!({
            "planId": plan.id,
            "journalDirectory": self.journal_directory,
            "adapter": scope.adapter.as_str(),
            "action": scope.action.as_str(),
            "privilege": scope.privilege.as_str(),
            "commands": commands,
            "items": items,
        });
        set_bytes(&mut arguments, "estimatedBytes", scope.estimated_bytes);
        set_bytes(&mut arguments, "freeBytesBefore", free_before);
        arguments
    }
}

fn set_bytes(target: &mut Value, name: &str, bytes: Option<Bytes>) {
    if let Some(bytes) = bytes {
        target[name] = bytes.to_string().into();
    }
}

#[derive(Default)]
struct Progress {
    skipped: BTreeMap<usize, String>,
    attempted: BTreeSet<usize>,
    exit_failures: BTreeMap<usize, String>,
    runs: Vec<CommandRun>,
    stopped: Option<String>,
}

impl Progress {
    fn skip(&mut self, positions: impl Iterator<Item = usize>) {
        let reason = self.stopped.as_deref().unwrap_or(NOT_RUN);
        for position in positions {
            self.skipped
                .entry(position)
                .or_insert_with(|| reason.to_owned());
        }
    }

    fn verdict(&self, position: usize, verified: Option<&ItemVerdict>) -> Value {
        let failed = VerdictOutcome::Failed.as_str();
        let (outcome, message) = if let Some(reason) = self.skipped.get(&position) {
            ("skipped", Some(reason.as_str()))
        } else if let Some(exited) = self.exit_failures.get(&position) {
            (failed, Some(exited.as_str()))
        } else if let Some(verdict) = verified {
            (verdict.outcome.as_str(), verdict.message.as_deref())
        } else {
            (
                failed,
                Some("Disktop could not confirm the manager removed it."),
            )
        };
        let mut entry = json!({ "position": position.to_string(), "outcome": outcome });
        if let Some(message) = message {
            entry["message"] = message.into();
        }
        entry
    }

    fn command_check(&self) -> VerificationCheck {
        let total = self.runs.len();
        let failing: Vec<&CommandRun> = self
            .runs
            .iter()
            .filter(|run| run.status != CommandStatus::Ran || run.exit_code != Some(0))
            .collect();
        let (outcome, detail) = if let Some(stopped) = &self.stopped {
            (VerificationOutcome::Failed, stopped.clone())
        } else if total > 0 && failing.is_empty() {
            (
                VerificationOutcome::Passed,
                format!("All {total} command(s) finished with status 0."),
            )
        } else {
            let first = failing
                .first()
                .map_or("nothing ran", |run| run.explanation.as_str());
            (
                VerificationOutcome::Failed,
                format!(
                    "{} of {total} command(s) did not finish cleanly: {first}",
                    failing.len()
                ),
            )
        };
        VerificationCheck {
            check: VerificationKind::ManagerCommand,
            outcome,
            detail,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::support::testing::scope;
    use super::*;
    use disktop_core::domain::actions::{ActionOperation, ActionState, PlanInput, build_plan};
    use disktop_core::domain::managers::{
        ManagerActionId, ManagerAdapterId, ManagerCommand, ManagerItem, ManagerParameters,
        ManagerPrivilege,
    };
    use disktop_core::domain::time::Timestamp;
    use disktop_core::ports::managers::{
        ManagerDiscovery, ManagerPreviewOutcome, ManagerVerification, PreflightResult,
    };
    use std::sync::Mutex;

    type Calls = Arc<Mutex<Vec<(String, Value)>>>;

    struct FakeJournal(Calls);

    impl ManagerJournal for FakeJournal {
        fn record(&mut self, operation: &str, arguments: Value) -> Result<Value> {
            let result = match operation {
                "manager-begin" => json!({ "actionId": "act-1" }),
                "manager-append" => json!({ "recorded": true }),
                _ => {
                    let count = |outcome: &str| {
                        let items = arguments["items"].as_array().unwrap();
                        items
                            .iter()
                            .filter(|item| item["outcome"] == outcome)
                            .count()
                    };
                    let (skipped, failed) = (count("skipped"), count("failed"));
                    let state = if skipped + failed == 0 {
                        "complete"
                    } else {
                        "partial"
                    };
                    json!({
                        "journalId": "act-1", "state": state, "undoAvailable": false,
                        "completed": count("completed").to_string(),
                        "skipped": skipped.to_string(), "failed": failed.to_string(),
                        "selectedBytes": "20", "bytesMovedToTrash": "0",
                    })
                }
            };
            let name = match arguments["phase"].as_str() {
                Some(phase) => format!("append:{phase}"),
                None => operation.to_owned(),
            };
            self.0.lock().unwrap().push((name, arguments));
            Ok(result)
        }
    }

    impl Drop for FakeJournal {
        fn drop(&mut self) {
            self.0.lock().unwrap().push(("close".into(), Value::Null));
        }
    }

    struct FakeRunner {
        calls: Calls,
        runs: Mutex<Vec<CommandRun>>,
        cancels: bool,
    }

    impl CommandRunner for FakeRunner {
        fn run(
            &self,
            command: &ManagerCommand,
            _: ManagerPrivilege,
            options: RunOptions,
            cancel: &CancelToken,
        ) -> CommandRun {
            self.calls.lock().unwrap().push((
                "run".into(),
                json!({ "arguments": command.arguments, "interactive": options.interactive }),
            ));
            if self.cancels {
                cancel.cancel();
            }
            let mut runs = self.runs.lock().unwrap();
            if runs.is_empty() {
                run(CommandStatus::Ran, Some(0), "docker finished.")
            } else {
                runs.remove(0)
            }
        }
    }

    struct FakeAdapter {
        preflight: PreflightResult,
        left_behind: Vec<usize>,
        unverifiable: bool,
    }

    impl ManagerAdapter for FakeAdapter {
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
            Ok(self.preflight.clone())
        }

        fn verify(
            &self,
            _: &ManagerScope,
            attempted: &BTreeSet<usize>,
            _: &[CommandRun],
        ) -> Result<ManagerVerification> {
            if self.unverifiable {
                return Err(Error::Internal("too many entries".into()));
            }
            let verdicts = attempted.iter().map(|position| {
                let left = self.left_behind.contains(position);
                let verdict = ItemVerdict {
                    outcome: if left {
                        VerdictOutcome::Failed
                    } else {
                        VerdictOutcome::Completed
                    },
                    message: left.then(|| "still listed".into()),
                };
                (*position, verdict)
            });
            Ok(ManagerVerification {
                verdicts: verdicts.collect(),
                ..only_check(VerificationOutcome::Passed, "listed again")
            })
        }

        fn space_path(&self, _: &ManagerScope) -> Option<String> {
            Some("/var/lib/docker".into())
        }
    }

    fn run(status: CommandStatus, exit_code: Option<i32>, explanation: &str) -> CommandRun {
        CommandRun {
            status,
            exit_code,
            output: String::new(),
            explanation: explanation.into(),
        }
    }

    fn id(position: usize) -> String {
        ["a", "b", "c"][position].repeat(64)
    }

    fn plan_for(manager: ManagerScope) -> ActionPlan {
        build_plan(PlanInput {
            operation: ActionOperation::Manager,
            provider_id: "managers".into(),
            finding_id: None,
            scope_summary: "stopped containers".into(),
            created_at: Timestamp::now(),
            expiry_minutes: 60,
            entries: vec![],
            manager: Some(manager),
            regeneration_cost: None,
            destination: None,
            source_disposition: None,
            keep_path: None,
            rule_hash: None,
            warnings: vec![],
            id: None,
        })
        .unwrap()
    }

    fn containers(count: usize) -> ActionPlan {
        let ids: Vec<String> = (0..count).map(id).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut manager = scope(ManagerActionId::DockerRemoveStoppedContainers, &ids);
        manager.estimated_bytes = Some(20);
        manager.items[0] = ManagerItem {
            bytes: Some(10),
            ..manager.items[0].clone()
        };
        plan_for(manager)
    }

    #[derive(Default)]
    struct Setup {
        preflight: PreflightResult,
        runs: Vec<CommandRun>,
        left_behind: Vec<usize>,
        cancels: bool,
        unverifiable: bool,
    }

    impl Setup {
        fn executor(self) -> (ManagerExecutor, Calls) {
            let calls = Calls::default();
            let journal = calls.clone();
            let executor = ManagerExecutor {
                adapters: vec![Arc::new(FakeAdapter {
                    preflight: self.preflight,
                    left_behind: self.left_behind,
                    unverifiable: self.unverifiable,
                })],
                runner: Arc::new(FakeRunner {
                    calls: calls.clone(),
                    runs: Mutex::new(self.runs),
                    cancels: self.cancels,
                }),
                journal_directory: RawPath::from_utf8("/state").base64(),
                open_journal: Box::new(move || Ok(Box::new(FakeJournal(journal.clone())))),
                free_bytes: Box::new(|_| Some(1000)),
            };
            (executor, calls)
        }

        fn apply(self, plan: &ActionPlan) -> (ActionResult, Vec<(String, Value)>) {
            let (executor, calls) = self.executor();
            let options = ApplyOptions { interactive: true };
            let result = executor.apply(plan, options, &CancelToken::new()).unwrap();
            let calls = calls.lock().unwrap().clone();
            (result, calls)
        }
    }

    fn names(calls: &[(String, Value)]) -> Vec<&str> {
        calls.iter().map(|(name, _)| name.as_str()).collect()
    }

    fn commands_run(calls: &[(String, Value)]) -> usize {
        calls.iter().filter(|(name, _)| name == "run").count()
    }

    fn finished(calls: &[(String, Value)]) -> Vec<(String, String)> {
        let (_, finish) = calls
            .iter()
            .find(|(name, _)| name == "manager-finish")
            .unwrap();
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        finish["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| (text(&item["outcome"]), text(&item["message"])))
            .collect()
    }

    fn outcomes(calls: &[(String, Value)]) -> Vec<String> {
        finished(calls).into_iter().map(|item| item.0).collect()
    }

    fn command_outcome(result: &ActionResult) -> VerificationOutcome {
        let mut checks = result.verification.iter();
        checks
            .find(|check| check.check == VerificationKind::ManagerCommand)
            .unwrap()
            .outcome
    }

    #[test]
    fn an_action_is_journalled_before_around_and_after_its_commands() {
        let plan = containers(2);
        let (result, calls) = Setup::default().apply(&plan);
        assert_eq!(
            names(&calls),
            [
                "manager-begin",
                "append:started",
                "run",
                "append:finished",
                "append:started",
                "run",
                "append:finished",
                "manager-finish",
                "close",
            ]
        );
        assert_eq!(result.state, ActionState::Complete);
        assert_eq!(result.plan_id, plan.id);
        assert_eq!(command_outcome(&result), VerificationOutcome::Passed);
        let begin = &calls[0].1;
        assert_eq!(
            begin["commands"][0],
            json!({ "tool": "docker", "arguments": ["container", "rm", "--", id(0)] })
        );
        assert_eq!(begin["privilege"], "user");
        assert_eq!(begin["freeBytesBefore"], "1000");
        assert_eq!(begin["estimatedBytes"], "20");
        assert_eq!(begin["items"][0], json!({ "id": id(0), "bytes": "10" }));
        assert_eq!(begin["items"][1], json!({ "id": id(1) }));
        assert_eq!(calls[2].1["interactive"], true);
        assert_eq!(calls[3].1["exitCode"], "0");
        assert_eq!(calls[3].1["output"], "docker finished.");
        assert_eq!(calls[7].1["freeBytesAfter"], "1000");
    }

    #[test]
    fn a_refused_preflight_or_missing_adapter_journals_nothing() {
        let refused = Setup {
            preflight: super::super::support::refusal("The running kernel is in the set."),
            ..Setup::default()
        };
        let (executor, calls) = refused.executor();
        let cancel = CancelToken::new();
        let options = ApplyOptions::default();
        let error = executor.apply(&containers(2), options, &cancel);
        assert!(matches!(
            error,
            Err(Error::StartupRefused(failure)) if failure.code == OperationFailureCode::ChangedTarget
        ));
        let apt = plan_for(scope(ManagerActionId::AptClean, &[]));
        assert!(matches!(
            executor.apply(&apt, options, &cancel),
            Err(Error::CapabilityUnavailable(capability))
                if capability.status == CapabilityStatus::MissingTool
        ));
        cancel.cancel();
        assert_eq!(
            executor.apply(&containers(2), options, &cancel),
            Err(Error::Cancelled)
        );
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test]
    fn an_item_the_preflight_dropped_is_skipped_with_its_reason() {
        let (result, calls) = Setup {
            preflight: PreflightResult {
                refusal: None,
                skipped: BTreeMap::from([(0, "It is running again.".into())]),
            },
            ..Setup::default()
        }
        .apply(&containers(2));
        assert_eq!(commands_run(&calls), 1);
        assert_eq!(calls[2].1["arguments"][3], id(1));
        assert_eq!(
            finished(&calls)[0],
            ("skipped".into(), "It is running again.".into())
        );
        assert_eq!(result.state, ActionState::Partial);
    }

    #[test]
    fn a_command_that_never_started_stops_the_action_and_skips_the_rest() {
        for (status, message) in [
            (
                CommandStatus::Denied,
                "Administrator rights were refused: why",
            ),
            (CommandStatus::NotStarted, NOT_RUN),
            (CommandStatus::MissingTool, "why"),
        ] {
            let (result, calls) = Setup {
                runs: vec![run(status, None, "why")],
                ..Setup::default()
            }
            .apply(&containers(2));
            assert_eq!(commands_run(&calls), 1);
            assert_eq!(
                finished(&calls),
                vec![("skipped".to_owned(), message.to_owned()); 2]
            );
            assert_eq!(command_outcome(&result), VerificationOutcome::Failed);
        }
    }

    #[test]
    fn cancelling_between_commands_leaves_the_rest_unrun_and_still_closes_the_journal() {
        let (result, calls) = Setup {
            cancels: true,
            ..Setup::default()
        }
        .apply(&containers(3));
        assert_eq!(commands_run(&calls), 1);
        assert_eq!(outcomes(&calls), ["completed", "skipped", "skipped"]);
        assert_eq!(finished(&calls)[2].1, NOT_RUN);
        assert_eq!(result.state, ActionState::Partial);
    }

    #[test]
    fn a_command_cancelled_while_it_ran_is_verified() {
        let (_, calls) = Setup {
            runs: vec![run(CommandStatus::Cancelled, None, "Stopped.")],
            ..Setup::default()
        }
        .apply(&containers(2));
        assert_eq!(outcomes(&calls), ["completed", "skipped"]);
        assert_eq!(calls[3].1.get("exitCode"), None);
    }

    #[test]
    fn what_the_adapter_saw_or_the_exit_status_makes_an_item_fail() {
        let (_, calls) = Setup {
            left_behind: vec![1],
            ..Setup::default()
        }
        .apply(&containers(2));
        assert_eq!(
            finished(&calls)[1],
            ("failed".into(), "still listed".into())
        );

        let (result, calls) = Setup {
            runs: vec![run(CommandStatus::Ran, Some(1), "docker exited.")],
            ..Setup::default()
        }
        .apply(&containers(2));
        assert_eq!(outcomes(&calls), ["failed", "completed"]);
        assert!(finished(&calls)[0].1.contains("exited with status 1"));
        assert_eq!(result.state, ActionState::Partial);
    }

    #[test]
    fn a_result_that_cannot_be_verified_still_closes_the_action() {
        let (result, calls) = Setup {
            unverifiable: true,
            ..Setup::default()
        }
        .apply(&containers(1));
        assert_eq!(outcomes(&calls), ["failed"]);
        assert_eq!(
            result.verification[0].detail,
            "The result could not be checked: too many entries"
        );
    }
}
