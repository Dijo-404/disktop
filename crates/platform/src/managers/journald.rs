use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use disktop_core::domain::actions::VerificationOutcome;
use disktop_core::domain::managers::{
    ManagerActionId, ManagerAdapterId, ManagerParameters, ManagerScope,
};
use disktop_core::domain::models::{Bytes, Capability};
use disktop_core::domain::tool_output::parse_journal_usage;
use disktop_core::ports::managers::{
    BytesBasis, CommandRun, ManagerAdapter, ManagerDiscovery, ManagerPreviewOutcome,
    ManagerProposal, ManagerVerification, PreflightResult,
};
use disktop_core::ports::providers::ToolPort;
use disktop_core::{CancelToken, Result};

use super::support::{
    ask, discovered, is_available, only_check, preview_from, proposal, unavailable,
};

pub struct JournaldAdapter {
    tools: Arc<dyn ToolPort>,
    keep_bytes: Bytes,
    before: Mutex<Option<Bytes>>,
}

impl JournaldAdapter {
    pub fn new(tools: Arc<dyn ToolPort>, keep_bytes: Bytes) -> Self {
        Self {
            tools,
            keep_bytes,
            before: Mutex::default(),
        }
    }

    fn usage(
        &self,
        cancel: &CancelToken,
    ) -> Result<std::result::Result<Option<Bytes>, Capability>> {
        let answer = ask(&*self.tools, "journalctl", &["--disk-usage"], cancel)?;
        Ok(if is_available(&answer) {
            Ok(parse_journal_usage(&answer.stdout))
        } else {
            Err(answer.capability)
        })
    }
}

impl ManagerAdapter for JournaldAdapter {
    fn id(&self) -> ManagerAdapterId {
        ManagerAdapterId::Journald
    }

    fn discover(&self, cancel: &CancelToken) -> Result<ManagerDiscovery> {
        let used = match self.usage(cancel)? {
            Ok(used) => used,
            Err(capability) => return Ok(unavailable(self.id(), capability)),
        };
        let keep = self.keep_bytes;
        let estimate = used.map(|used| used.saturating_sub(keep));
        let vacuum = ManagerProposal {
            evidence: vec![
                used.map_or_else(
                    || "journalctl answered in a form Disktop could not read a size from.".into(),
                    |used| {
                        format!(
                            "journalctl reports {used} bytes of journal; the vacuum keeps {keep}."
                        )
                    },
                ),
                "Only sealed, archived journal files are removed; the one being written stays."
                    .into(),
            ],
            estimated_bytes: estimate,
            bytes_basis: estimate.map_or(BytesBasis::Unknown, |_| BytesBasis::ManagerReported),
            offered: estimate.is_some_and(|bytes| bytes > 0),
            parameters: ManagerParameters::from([("keepBytes".into(), keep.to_string())]),
            ..proposal(
                ManagerActionId::JournaldVacuum,
                "Archived systemd journal files",
            )
        };
        Ok(discovered(
            self.id(),
            "journalctl answered.",
            vec![vacuum],
            vec![],
        ))
    }

    fn preview(
        &self,
        action: ManagerActionId,
        _: &ManagerParameters,
        cancel: &CancelToken,
    ) -> Result<ManagerPreviewOutcome> {
        Ok(preview_from(self.discover(cancel)?, action))
    }

    fn preflight(&self, _: &ManagerScope, cancel: &CancelToken) -> Result<PreflightResult> {
        let used = self.usage(cancel)?.ok().flatten();
        *self.before.lock().unwrap_or_else(PoisonError::into_inner) = used;
        Ok(PreflightResult::default())
    }

    fn verify(
        &self,
        _: &ManagerScope,
        _: &BTreeSet<usize>,
        _: &[CommandRun],
    ) -> Result<ManagerVerification> {
        let after = self.usage(&CancelToken::new())?.ok().flatten();
        let earlier = *self.before.lock().unwrap_or_else(PoisonError::into_inner);
        let (Some(earlier), Some(after)) = (earlier, after) else {
            return Ok(only_check(
                VerificationOutcome::Unavailable,
                "The journal's size could not be read on both sides of the vacuum.",
            ));
        };
        Ok(if after <= earlier {
            let change = if after < earlier {
                "smaller"
            } else {
                "no larger"
            };
            only_check(
                VerificationOutcome::Passed,
                format!("The journal is {change}: {earlier} bytes before, {after} after."),
            )
        } else {
            only_check(
                VerificationOutcome::Failed,
                format!("The journal grew from {earlier} to {after} bytes during the vacuum."),
            )
        })
    }

    fn space_path(&self, _: &ManagerScope) -> Option<String> {
        Some("/var/log/journal".into())
    }
}

#[cfg(test)]
mod tests {
    use super::super::support::testing::{FakeTools, answered};
    use super::*;
    use disktop_core::domain::managers::{
        ManagerCount, ManagerPreview, ManagerScopeInput, manager_scope,
    };
    use disktop_core::domain::models::CapabilityStatus;

    const KEEP: Bytes = 536_870_912;

    fn usage(size: &str) -> String {
        format!("Archived and active journals take up {size} in the file system.\n")
    }

    #[test]
    fn a_vacuum_is_offered_only_for_what_exceeds_the_size_kept() {
        for (stdout, estimate, offered) in [
            (usage("4.0G"), Some(4_294_967_296 - KEEP), true),
            (usage("199.9M"), Some(0), false),
            ("no size here".into(), None, false),
        ] {
            let tools = FakeTools::table(&[("journalctl --disk-usage", &stdout)]);
            let discovery = JournaldAdapter::new(tools, KEEP)
                .discover(&CancelToken::new())
                .unwrap();
            let proposal = &discovery.proposals[0];
            assert_eq!(proposal.action, ManagerActionId::JournaldVacuum);
            assert_eq!(proposal.parameters["keepBytes"], "536870912");
            assert_eq!(proposal.count, ManagerCount::Unknown);
            assert_eq!(proposal.estimated_bytes, estimate);
            assert_eq!(proposal.offered, offered);
            assert_eq!(
                proposal.bytes_basis == BytesBasis::ManagerReported,
                estimate.is_some()
            );
        }
    }

    #[test]
    fn a_vacuum_is_verified_by_the_size_on_both_sides() {
        for (sizes, outcome, detail) in [
            (["4.0G", "600.0M"], VerificationOutcome::Passed, "smaller"),
            (["4.0G", "4.0G"], VerificationOutcome::Passed, "no larger"),
            (["600.0M", "4.0G"], VerificationOutcome::Failed, "grew"),
            (["", "4.0G"], VerificationOutcome::Unavailable, "both sides"),
        ] {
            let left = Mutex::new(sizes.to_vec());
            let tools = Arc::new(FakeTools::new(move |_, _| {
                Some(answered(&usage(left.lock().unwrap().remove(0))))
            }));
            let journald = JournaldAdapter::new(tools, KEEP);
            let scope = manager_scope(ManagerScopeInput {
                action: ManagerActionId::JournaldVacuum,
                items: vec![],
                parameters: ManagerParameters::from([("keepBytes".into(), KEEP.to_string())]),
                count: ManagerCount::Unknown,
                estimated_bytes: None,
                preview: ManagerPreview::None,
            })
            .unwrap();
            journald.preflight(&scope, &CancelToken::new()).unwrap();
            let verification = journald.verify(&scope, &BTreeSet::new(), &[]).unwrap();
            assert_eq!(verification.checks[0].outcome, outcome);
            assert!(verification.checks[0].detail.contains(detail));
        }
    }

    #[test]
    fn an_absent_journalctl_is_a_missing_manager() {
        let discovery = JournaldAdapter::new(FakeTools::table(&[]), KEEP)
            .discover(&CancelToken::new())
            .unwrap();
        assert_eq!(discovery.capability.status, CapabilityStatus::MissingTool);
        assert!(discovery.proposals.is_empty());
    }
}
