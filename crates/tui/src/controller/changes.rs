use disktop_app::apply_action::{ApplyOutcome, ApplyRequest};
use disktop_app::plan_action::{PlanOutcome, PlanRequest};
use disktop_core::domain::actions::{ActionOperation, ActionPlan, Reversibility};
use disktop_core::domain::duplicates::KeepDecision;
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::findings::Finding;
use disktop_core::domain::models::CapabilityStatus;
use disktop_core::domain::paths::{RawPath, is_within};
use disktop_core::ports::actions::{JournalRecord, JournalState};

use super::access::{Change, Request};
use super::tasks::{TaskKind, nothing_to_recover};
use super::{Controller, MAX_DESTINATION, MAX_YES, edit};
use crate::keys::Intent;
use crate::state::{
    DestinationAnswer, DestinationDialog, Dialog, ExploreMode, ExploreRow, Picker, PlanTarget,
    Review, Tab, Tone, is_actionable, needs_destination, said_yes,
};
use crate::views::dialogs::review_fits;
use crate::views::findings::default_operation;
use crate::views::history::can_undo;

const PLANNABLE: [ActionOperation; 6] = [
    ActionOperation::Trash,
    ActionOperation::Move,
    ActionOperation::Compress,
    ActionOperation::Permanent,
    ActionOperation::EmptyTrash,
    ActionOperation::Manager,
];
const PATH_OPERATIONS: [ActionOperation; 4] = [
    ActionOperation::Trash,
    ActionOperation::Move,
    ActionOperation::Compress,
    ActionOperation::Permanent,
];
const COPY_OPERATIONS: [ActionOperation; 2] =
    [ActionOperation::Trash, ActionOperation::DedupHardlink];

struct Asked {
    targets: Vec<(PlanTarget, ActionOperation)>,
    alternatives: Vec<ActionOperation>,
    destination: Option<RawPath>,
    answer: Option<DestinationAnswer>,
    replacing: Option<String>,
}

impl Controller {
    pub(super) fn plan_selected(&mut self) {
        match self.state.tab {
            Tab::Explore => self.plan_rows(),
            Tab::Clean | Tab::Developer | Tab::Apps => {
                if self.state.findings.show_providers {
                    return;
                }
                let checked = &self.state.findings.checked;
                let findings: Vec<Finding> = match &self.state.findings.summary {
                    Some(summary) if !checked.is_empty() => summary
                        .findings
                        .iter()
                        .filter(|finding| checked.contains(&finding.id))
                        .cloned()
                        .collect(),
                    _ => self.state.selected_finding().cloned().into_iter().collect(),
                };
                self.plan_findings(&findings);
            }
            Tab::Disks | Tab::History => {}
        }
    }

    fn plan_rows(&mut self) {
        let explore = &self.state.explore;
        let checked = &explore.checked;
        let chosen: Vec<&ExploreRow> = if checked.is_empty() {
            self.state.selected_explore_row().into_iter().collect()
        } else {
            explore
                .rows
                .iter()
                .filter(|row| row.path().is_some_and(|path| checked.contains(path)))
                .collect()
        };
        let mut targets = Vec::new();
        let mut alternatives: Vec<ActionOperation> = PATH_OPERATIONS.into();
        for row in chosen {
            match row {
                ExploreRow::Entry(entry) => targets.push(PlanTarget::Path(entry.path.clone())),
                ExploreRow::Member { keep: true, .. } => {
                    self.state.notify(
                        "This is the copy the keep rule keeps. Select one of the others to clean.",
                        Tone::Info,
                    );
                    return;
                }
                ExploreRow::Member {
                    file, group_index, ..
                } => {
                    let copy = file.path.clone();
                    match self.kept_copy(*group_index) {
                        Some(keep) => targets.push(PlanTarget::Copy { keep, copy }),
                        None => targets.push(PlanTarget::Path(copy)),
                    }
                }
                ExploreRow::Group { .. } => {}
            }
        }
        if explore.mode == ExploreMode::Duplicates {
            let decided = |target: &PlanTarget| matches!(target, PlanTarget::Copy { .. });
            alternatives = if targets.iter().all(decided) {
                COPY_OPERATIONS.into()
            } else {
                vec![ActionOperation::Trash]
            };
        }
        let targets = outermost(targets);
        if !targets.is_empty() {
            self.plan_with(targets, alternatives, ActionOperation::Trash);
        }
    }

    fn kept_copy(&self, group_index: usize) -> Option<RawPath> {
        self.state.explore.rows.iter().find_map(|row| match row {
            ExploreRow::Group { group, index, .. } if *index == group_index => {
                match &group.decision {
                    KeepDecision::Decided { kept, .. } => Some(kept.path.clone()),
                    _ => None,
                }
            }
            _ => None,
        })
    }

    pub(super) fn plan_findings(&mut self, findings: &[Finding]) {
        let Some(first) = findings.first() else {
            return;
        };
        if let [finding] = findings {
            if finding.available_action_ids.is_empty() {
                self.state.notify(
                    "This is for information. There is nothing to clean here.",
                    Tone::Info,
                );
                return;
            }
            if finding.capability.status != CapabilityStatus::Available {
                self.state.dialog = Some(Dialog::Unavailable {
                    title: "Cannot plan this".into(),
                    capability: finding.capability.clone(),
                });
                return;
            }
        }
        let findings: Vec<&Finding> = findings.iter().filter(|one| is_actionable(one)).collect();
        let offered = |finding: &Finding, operation: ActionOperation| {
            finding.available_action_ids.contains(&operation)
        };
        let alternatives: Vec<ActionOperation> = PLANNABLE
            .into_iter()
            .filter(|operation| findings.iter().all(|finding| offered(finding, *operation)))
            .collect();
        let target = |finding: &Finding| PlanTarget::Finding {
            id: finding.id.clone(),
        };
        let common = default_operation(first).filter(|operation| alternatives.contains(operation));
        if let Some(operation) = common.or(alternatives.first().copied()) {
            let targets = findings.iter().map(|finding| target(finding)).collect();
            self.plan_with(targets, alternatives, operation);
            return;
        }
        let targets: Vec<_> = findings
            .iter()
            .filter_map(|finding| Some((target(finding), default_operation(finding)?)))
            .collect();
        if targets.is_empty() {
            let id = first.available_action_ids[0].as_str();
            let text =
                format!("'{id}' is not planned from this tab; see 'disktop clean plan --help'.");
            self.state.notify(text, Tone::Info);
        } else if let Some((_, operation)) = targets
            .iter()
            .find(|(_, operation)| needs_destination(*operation))
        {
            let text = format!(
                "A finding that needs a destination ({}) has to be reviewed on its own.",
                operation.as_str()
            );
            self.state.notify(text, Tone::Info);
        } else {
            self.plan(Asked {
                targets,
                alternatives: Vec::new(),
                destination: None,
                answer: None,
                replacing: None,
            });
        }
    }

    fn plan_with(
        &mut self,
        targets: Vec<PlanTarget>,
        alternatives: Vec<ActionOperation>,
        operation: ActionOperation,
    ) {
        if needs_destination(operation) {
            let answer = self.last_destination.clone();
            self.ask_destination(operation, answer, targets, alternatives);
        } else {
            self.plan(Asked {
                targets: targets
                    .into_iter()
                    .map(|target| (target, operation))
                    .collect(),
                alternatives,
                destination: None,
                answer: None,
                replacing: None,
            });
        }
    }

    fn ask_destination(
        &mut self,
        operation: ActionOperation,
        answer: DestinationAnswer,
        targets: Vec<PlanTarget>,
        alternatives: Vec<ActionOperation>,
    ) {
        self.tasks.cancel(TaskKind::Plan);
        self.state.dialog = Some(Dialog::Destination(DestinationDialog {
            operation,
            answer,
            targets,
            alternatives,
            error: None,
        }));
    }

    fn plan(&mut self, asked: Asked) {
        let busy = self.busy("Reviewing", Some("checking each item".into()), true);
        self.run(TaskKind::Plan, busy, nothing_to_recover, move |task| {
            let Asked {
                targets,
                alternatives,
                destination,
                answer,
                replacing,
            } = asked;
            let mut plans = Vec::new();
            let mut refused = Vec::new();
            for (target, operation) in &targets {
                let mut request = plan_request(target, *operation);
                request.destination = destination.clone();
                request.source_disposition = answer.as_ref().map(|answer| answer.disposition);
                match task.services.plan(&request, &task.cancel)? {
                    PlanOutcome::Planned(plan) => plans.push(plan),
                    PlanOutcome::Refused(failure) => refused.push(failure),
                }
            }
            task.update(move |controller| {
                let replaced = match &controller.state.dialog {
                    None => true,
                    Some(dialog) => replacing.is_some_and(|asked| asked == dialog.identity()),
                };
                if !replaced {
                    return;
                }
                controller.state.dialog = Some(if plans.is_empty() {
                    Dialog::Refused {
                        title: "Plan refused".into(),
                        failure: refused.into_iter().next().unwrap_or_else(|| {
                            OperationFailure::new(
                                OperationFailureCode::InvalidInput,
                                "Nothing was selected.",
                            )
                        }),
                    }
                } else {
                    Dialog::Review(Review {
                        plans,
                        refused,
                        targets: targets.into_iter().map(|(target, _)| target).collect(),
                        alternatives,
                        asked: answer,
                        typed: String::new(),
                        scroll: 0,
                    })
                });
            });
            Ok(())
        });
    }

    pub(super) fn review_intent(&mut self, intent: Intent) {
        let ready = self.dialog_settled() && review_fits(self.size.0, self.size.1);
        if self.scroll_intent(&intent) {
            return;
        }
        let Some(Dialog::Review(review)) = &mut self.state.dialog else {
            return;
        };
        let irreversible = review.irreversible();
        match intent {
            Intent::Submit if irreversible && ready => {
                if said_yes(&review.typed) {
                    let review = review.clone();
                    self.request_access(Request::Change(Change::Apply(review)));
                } else {
                    self.state.notify(
                        "Type yes to go on with this irreversible plan, or press Esc.",
                        Tone::Warn,
                    );
                }
            }
            Intent::Confirm if !irreversible && ready => {
                let review = review.clone();
                self.request_access(Request::Change(Change::Apply(review)));
            }
            Intent::Operation if review.alternatives.len() > 1 => {
                self.tasks.cancel(TaskKind::Plan);
                let picker = Picker::operation(review.clone());
                self.state.dialog = Some(Dialog::Picker(picker));
            }
            Intent::Deny => self.close_dialog(),
            intent if irreversible => {
                edit(&mut review.typed, &intent, MAX_YES);
            }
            _ => {}
        }
    }

    pub(super) fn choose_operation(&mut self, review: Review, operation: ActionOperation) {
        if review.operation() == Some(operation) {
            self.state.dialog = Some(Dialog::Review(review));
            return;
        }
        if needs_destination(operation) {
            let answer = review
                .asked
                .clone()
                .unwrap_or_else(|| self.last_destination.clone());
            self.ask_destination(operation, answer, review.targets, review.alternatives);
            return;
        }
        let dialog = Dialog::Review(review.clone());
        let replacing = Some(dialog.identity());
        self.state.dialog = Some(dialog);
        self.plan(Asked {
            targets: review
                .targets
                .into_iter()
                .map(|target| (target, operation))
                .collect(),
            alternatives: review.alternatives,
            destination: None,
            answer: None,
            replacing,
        });
    }

    pub(super) fn destination_intent(&mut self, intent: Intent) {
        let Some(Dialog::Destination(dialog)) = &mut self.state.dialog else {
            return;
        };
        match intent {
            Intent::Toggle => {
                use disktop_core::domain::actions::SourceDisposition::{Permanent, Trash};
                dialog.answer.disposition = match dialog.answer.disposition {
                    Trash => Permanent,
                    Permanent => Trash,
                };
            }
            Intent::Submit => self.submit_destination(),
            _ => {
                if edit(&mut dialog.answer.text, &intent, MAX_DESTINATION) {
                    dialog.error = None;
                }
            }
        }
    }

    fn submit_destination(&mut self) {
        let home = self.services.home().clone();
        let Some(Dialog::Destination(dialog)) = &mut self.state.dialog else {
            return;
        };
        let text = dialog.answer.text.as_str();
        let destination = if text.is_empty() {
            if dialog.operation == ActionOperation::Move {
                dialog.error = Some("A move needs the directory it should go to.".into());
                return;
            }
            None
        } else if let Some(rest) = text
            .strip_prefix('~')
            .filter(|rest| rest.is_empty() || rest.starts_with('/'))
        {
            Some(RawPath::from_bytes(
                [home.bytes(), rest.as_bytes()].concat(),
            ))
        } else if text.starts_with('/') {
            Some(RawPath::from_utf8(text))
        } else {
            dialog.error = Some("Type an absolute path, or one that starts with ~/.".into());
            return;
        };
        let dialog = dialog.clone();
        self.last_destination = DestinationAnswer {
            text: dialog.answer.text.clone(),
            ..DestinationAnswer::default()
        };
        self.state.dialog = None;
        self.plan(Asked {
            targets: dialog
                .targets
                .into_iter()
                .map(|target| (target, dialog.operation))
                .collect(),
            alternatives: dialog.alternatives,
            destination,
            answer: Some(dialog.answer),
            replacing: None,
        });
    }

    pub(super) fn ask_to_undo(&mut self) {
        let Some(record) = self.state.selected_record() else {
            return;
        };
        if can_undo(record, &self.state.history.records) {
            self.state.dialog = Some(Dialog::UndoConfirm {
                record: record.clone(),
            });
            return;
        }
        let text = if record.state == JournalState::Uncertain {
            "That action was interrupted and could not be judged; it cannot be undone until it is."
        } else if can_undo(record, &[]) {
            "This was already put back."
        } else {
            "Only a Trash action leaves something to put back."
        };
        self.state.notify(text, Tone::Warn);
    }

    pub(super) fn undo_intent(&mut self, record: &JournalRecord, intent: &Intent) {
        if *intent == Intent::Confirm && self.dialog_settled() {
            self.request_access(Request::Change(Change::Undo {
                journal_id: record.id.clone(),
                items: record.completed,
            }));
        }
    }

    pub(super) fn perform(&mut self, change: Change) {
        match change {
            Change::Apply(review) => self.apply(review.plans),
            Change::Undo { journal_id, .. } => self.undo(journal_id),
        }
    }

    fn apply(&mut self, plans: Vec<ActionPlan>) {
        let detail = match plans.as_slice() {
            [plan] => plan.scope_summary.clone(),
            plans => format!("{} reviewed plans", plans.len()),
        };
        let busy = self.busy("Applying", Some(detail), false);
        self.run(TaskKind::Apply, busy, nothing_to_recover, move |task| {
            let mut outcomes = Vec::new();
            let mut failure = None;
            for plan in plans {
                if failure.is_some() {
                    outcomes.push(ApplyOutcome::Refused(OperationFailure::new(
                        OperationFailureCode::Cancelled,
                        format!(
                            "Not started, so nothing was changed: {}.",
                            plan.scope_summary
                        ),
                    )));
                    continue;
                }
                let request = ApplyRequest {
                    acknowledge_permanent: plan.reversibility == Reversibility::Irreversible,
                    plan_id: plan.id,
                    confirmed: true,
                    interactive: false,
                };
                match task.services.apply(&request, &task.cancel) {
                    Ok(outcome) => outcomes.push(outcome),
                    Err(error) => failure = Some(error),
                }
            }
            if !outcomes.is_empty() {
                task.report(|controller, _| controller.applied(outcomes));
            }
            failure.map_or(Ok(()), Err)
        });
    }

    fn applied(&mut self, outcomes: Vec<ApplyOutcome>) {
        let changed = outcomes
            .iter()
            .any(|outcome| matches!(outcome, ApplyOutcome::Applied { .. }));
        self.state.dialog = Some(Dialog::Applied {
            outcomes,
            scroll: 0,
        });
        if !changed {
            return;
        }
        self.state.explore.checked.clear();
        self.state.findings.checked.clear();
        self.refresh_inventory(false);
        self.load_history(false);
        let text = if self.state.tab.shows_findings() && self.state.findings.summary.is_some() {
            "Findings were measured before this action; press r to look again."
        } else {
            "The stored scan still lists what was moved until the next scan."
        };
        self.state.notify(text, Tone::Info);
    }

    fn undo(&mut self, journal_id: String) {
        let busy = self.busy("Restoring from Trash", None, false);
        self.run(TaskKind::Undo, busy, nothing_to_recover, move |task| {
            let outcome = task.services.restore(&journal_id, &task.cancel)?;
            task.report(|controller, _| {
                controller.state.dialog = Some(Dialog::Undone { outcome });
                controller.refresh_inventory(false);
                controller.load_history(false);
            });
            Ok(())
        });
    }
}

fn plan_request(target: &PlanTarget, operation: ActionOperation) -> PlanRequest {
    let mut request = PlanRequest {
        operation,
        finding_id: None,
        path: None,
        destination: None,
        source_disposition: None,
        keep_path: None,
        replace_path: None,
        duplicate: matches!(target, PlanTarget::Copy { .. }),
    };
    match target {
        PlanTarget::Finding { id } => request.finding_id = Some(id.clone()),
        PlanTarget::Path(path) => request.path = Some(path.clone()),
        PlanTarget::Copy { keep, copy } if operation == ActionOperation::DedupHardlink => {
            request.path = Some(keep.clone());
            request.keep_path = Some(keep.clone());
            request.replace_path = Some(copy.clone());
        }
        PlanTarget::Copy { copy, .. } => request.path = Some(copy.clone()),
    }
    request
}

pub(super) fn outermost(targets: Vec<PlanTarget>) -> Vec<PlanTarget> {
    let paths: Vec<RawPath> = targets
        .iter()
        .filter_map(|target| match target {
            PlanTarget::Path(path) => Some(path.clone()),
            _ => None,
        })
        .collect();
    targets
        .into_iter()
        .filter(|target| match target {
            PlanTarget::Path(path) => !paths
                .iter()
                .any(|other| other != path && is_within(other.bytes(), path.bytes())),
            _ => true,
        })
        .collect()
}
