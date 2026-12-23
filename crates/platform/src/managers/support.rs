use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use disktop_core::domain::actions::{VerificationCheck, VerificationKind, VerificationOutcome};
use disktop_core::domain::managers::{
    ManagerActionId, ManagerAdapterId, ManagerCount, ManagerItem, ManagerParameters,
    ManagerPreview, ManagerScope,
};
use disktop_core::domain::models::{Bytes, Capability, CapabilityStatus, Warning};
use disktop_core::ports::managers::{
    BytesBasis, ItemVerdict, ManagerDiscovery, ManagerPreviewOutcome, ManagerProposal,
    ManagerVerification, PreflightResult, VerdictOutcome,
};
use disktop_core::ports::providers::{ToolOutput, ToolPort};
use disktop_core::{CancelToken, Error, Result};

pub type Installed = Arc<dyn Fn(&str) -> bool + Send + Sync>;

pub(super) fn check(cancel: &CancelToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

pub(super) fn ask(
    tools: &dyn ToolPort,
    name: &str,
    arguments: &[&str],
    cancel: &CancelToken,
) -> Result<ToolOutput> {
    check(cancel)?;
    let answer = tools.run(name, arguments, cancel);
    check(cancel)?;
    Ok(answer)
}

pub(super) fn is_available(answer: &ToolOutput) -> bool {
    answer.capability.status == CapabilityStatus::Available
}

pub(super) fn missing(
    adapter: ManagerAdapterId,
    explanation: impl Into<String>,
) -> ManagerDiscovery {
    unavailable(
        adapter,
        Capability {
            status: CapabilityStatus::MissingTool,
            explanation: explanation.into(),
        },
    )
}

pub(super) fn unavailable(adapter: ManagerAdapterId, capability: Capability) -> ManagerDiscovery {
    ManagerDiscovery {
        adapter,
        capability,
        proposals: vec![],
        warnings: vec![],
    }
}

pub(super) fn discovered(
    adapter: ManagerAdapterId,
    explanation: impl Into<String>,
    proposals: Vec<ManagerProposal>,
    warnings: Vec<Warning>,
) -> ManagerDiscovery {
    ManagerDiscovery {
        adapter,
        capability: Capability {
            status: CapabilityStatus::Available,
            explanation: explanation.into(),
        },
        proposals,
        warnings,
    }
}

pub(super) fn proposal(action: ManagerActionId, title: impl Into<String>) -> ManagerProposal {
    ManagerProposal {
        action,
        slug: None,
        title: title.into(),
        evidence: vec![],
        items: vec![],
        count: ManagerCount::Unknown,
        estimated_bytes: None,
        bytes_basis: BytesBasis::Unknown,
        preview: ManagerPreview::None,
        offered: false,
        parameters: ManagerParameters::new(),
    }
}

pub(super) fn total_bytes(items: &[ManagerItem]) -> Option<Bytes> {
    items.iter().try_fold(0, |total: Bytes, item| {
        Some(total.saturating_add(item.bytes?))
    })
}

pub(super) fn preview_from(
    discovery: ManagerDiscovery,
    action: ManagerActionId,
) -> ManagerPreviewOutcome {
    match discovery
        .proposals
        .into_iter()
        .find(|proposal| proposal.action == action)
    {
        Some(proposal) => ManagerPreviewOutcome::Proposal(proposal),
        None => ManagerPreviewOutcome::Refused {
            message: discovery.capability.explanation.clone(),
            capability: Some(discovery.capability),
        },
    }
}

pub(super) fn refusal(message: impl Into<String>) -> PreflightResult {
    PreflightResult {
        refusal: Some(message.into()),
        skipped: BTreeMap::new(),
    }
}

pub(super) fn skip_absent(
    scope: &ManagerScope,
    present: &BTreeSet<String>,
    reason: &str,
) -> PreflightResult {
    PreflightResult {
        refusal: None,
        skipped: scope
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| !present.contains(&item.id))
            .map(|(position, _)| (position, reason.to_owned()))
            .collect(),
    }
}

pub(super) fn only_check(
    outcome: VerificationOutcome,
    detail: impl Into<String>,
) -> ManagerVerification {
    ManagerVerification {
        checks: vec![VerificationCheck {
            check: VerificationKind::ManagerVerified,
            outcome,
            detail: detail.into(),
        }],
        ..ManagerVerification::default()
    }
}

pub(super) fn listed_again(
    scope: &ManagerScope,
    attempted: &BTreeSet<usize>,
    still_there: Option<&BTreeSet<String>>,
    what: &str,
) -> ManagerVerification {
    let Some(still_there) = still_there else {
        return only_check(
            VerificationOutcome::Unavailable,
            format!("{what} could not be listed again afterwards."),
        );
    };
    compare_listing(
        scope,
        attempted,
        still_there,
        &format!("It is still listed by {what}."),
        &format!("{what} was listed again and no reviewed item remains."),
        |left| format!("{left} reviewed item(s) are still listed by {what}."),
    )
}

pub(super) fn compare_listing(
    scope: &ManagerScope,
    attempted: &BTreeSet<usize>,
    still_there: &BTreeSet<String>,
    item_message: &str,
    none_left: &str,
    some_left: impl Fn(usize) -> String,
) -> ManagerVerification {
    let verdicts: BTreeMap<usize, ItemVerdict> = attempted
        .iter()
        .filter_map(|position| {
            let failed = still_there.contains(&scope.items.get(*position)?.id);
            let verdict = if failed {
                ItemVerdict {
                    outcome: VerdictOutcome::Failed,
                    message: Some(item_message.to_owned()),
                }
            } else {
                ItemVerdict {
                    outcome: VerdictOutcome::Completed,
                    message: None,
                }
            };
            Some((*position, verdict))
        })
        .collect();
    let left = verdicts
        .values()
        .filter(|verdict| verdict.outcome == VerdictOutcome::Failed)
        .count();
    let check = if left == 0 {
        only_check(VerificationOutcome::Passed, none_left)
    } else {
        only_check(VerificationOutcome::Failed, some_left(left))
    };
    ManagerVerification { verdicts, ..check }
}

#[cfg(test)]
pub(super) mod testing {
    use super::*;
    use disktop_core::domain::managers::{ManagerScopeInput, manager_scope};
    use disktop_core::domain::models::EntryKind;
    use disktop_core::domain::paths::RawPath;
    use disktop_core::ports::providers::{PathFacts, PathProbe};
    use std::sync::Mutex;

    type Answer = dyn Fn(&str, &CancelToken) -> Option<ToolOutput> + Send + Sync;

    pub struct FakeTools {
        answer: Box<Answer>,
        pub calls: Mutex<Vec<String>>,
    }

    impl FakeTools {
        pub fn new(
            answer: impl Fn(&str, &CancelToken) -> Option<ToolOutput> + Send + Sync + 'static,
        ) -> Self {
            Self {
                answer: Box::new(answer),
                calls: Mutex::default(),
            }
        }

        pub fn table(answers: &[(&str, &str)]) -> Arc<Self> {
            let answers: BTreeMap<String, String> = answers
                .iter()
                .map(|(command, stdout)| ((*command).into(), (*stdout).into()))
                .collect();
            Arc::new(Self::new(move |command, _| {
                answers.get(command).map(|stdout| answered(stdout))
            }))
        }
    }

    impl ToolPort for FakeTools {
        fn run(&self, name: &str, arguments: &[&str], cancel: &CancelToken) -> ToolOutput {
            assert!(
                crate::tools::is_allowed_query(name, arguments),
                "{name} {arguments:?}"
            );
            let command = format!("{name} {}", arguments.join(" "));
            self.calls.lock().unwrap().push(command.clone());
            (self.answer)(&command, cancel)
                .unwrap_or_else(|| refused(CapabilityStatus::MissingTool, ""))
        }
    }

    pub fn answered(stdout: &str) -> ToolOutput {
        ToolOutput {
            capability: Capability {
                status: CapabilityStatus::Available,
                explanation: "ran".into(),
            },
            stdout: stdout.into(),
            stderr: String::new(),
            exit_code: Some(0),
        }
    }

    pub fn refused(status: CapabilityStatus, stderr: &str) -> ToolOutput {
        ToolOutput {
            capability: Capability {
                status,
                explanation: "it did not answer".into(),
            },
            stdout: String::new(),
            stderr: stderr.into(),
            exit_code: None,
        }
    }

    #[derive(Default)]
    pub struct FakePaths {
        files: BTreeMap<RawPath, Bytes>,
        directories: BTreeMap<RawPath, BTreeSet<RawPath>>,
        pub facts_calls: Mutex<usize>,
    }

    impl FakePaths {
        pub fn new<P: AsRef<[u8]>>(files: impl IntoIterator<Item = (P, Bytes)>) -> Self {
            let mut paths = Self::default();
            for (file, bytes) in files {
                let mut path = file.as_ref();
                paths.files.insert(RawPath::from_bytes(path), bytes);
                while let Some(slash) = path.iter().rposition(|byte| *byte == b'/') {
                    let parent = &path[..slash];
                    let children = paths.directories.entry(RawPath::from_bytes(parent));
                    children.or_default().insert(RawPath::from_bytes(path));
                    path = parent;
                }
            }
            paths
        }
    }

    impl PathProbe for FakePaths {
        fn facts(&self, path: &RawPath) -> Result<Option<PathFacts>> {
            *self.facts_calls.lock().unwrap() += 1;
            let (kind, bytes) = match self.files.get(path) {
                Some(bytes) => (EntryKind::File, *bytes),
                None if self.directories.contains_key(path) => (EntryKind::Directory, 4096),
                None => return Ok(None),
            };
            Ok(Some(PathFacts {
                kind,
                apparent_bytes: bytes,
                allocated_bytes: bytes,
                owner_id: 0,
                modified_nanoseconds: 1,
                device: 1,
                inode: 1,
                mount_id: "1".into(),
            }))
        }

        fn list(&self, path: &RawPath) -> Result<Vec<RawPath>> {
            Ok(self
                .directories
                .get(path)
                .into_iter()
                .flatten()
                .cloned()
                .collect())
        }

        fn read_text(&self, _: &RawPath, _: usize) -> Result<Option<String>> {
            Ok(None)
        }
    }

    pub fn scope(action: ManagerActionId, ids: &[&str]) -> ManagerScope {
        manager_scope(ManagerScopeInput {
            action,
            items: ids
                .iter()
                .map(|id| ManagerItem {
                    id: (*id).into(),
                    bytes: None,
                })
                .collect(),
            parameters: ManagerParameters::new(),
            count: if ids.is_empty() {
                ManagerCount::Unknown
            } else {
                ManagerCount::Exact(ids.len() as u64)
            },
            estimated_bytes: None,
            preview: ManagerPreview::Listed,
        })
        .unwrap()
    }

    pub fn ids(proposal: &ManagerProposal) -> Vec<&str> {
        proposal.items.iter().map(|item| item.id.as_str()).collect()
    }

    pub fn outcomes(verification: &ManagerVerification) -> Vec<VerdictOutcome> {
        verification
            .verdicts
            .values()
            .map(|verdict| verdict.outcome)
            .collect()
    }
}
