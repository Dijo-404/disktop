use std::collections::BTreeSet;
use std::sync::Arc;

use disktop_core::domain::actions::VerificationOutcome;
use disktop_core::domain::managers::{
    ManagerActionId, ManagerAdapterId, ManagerCount, ManagerParameters, ManagerPreview,
    ManagerScope,
};
use disktop_core::domain::models::CapabilityStatus;
use disktop_core::ports::managers::{
    CommandRun, ManagerAdapter, ManagerDiscovery, ManagerPreviewOutcome, ManagerProposal,
    ManagerVerification, PreflightResult,
};
use disktop_core::ports::providers::{ToolOutput, ToolPort};
use disktop_core::{CancelToken, Error, Result};

use super::support::{
    Installed, ask, check, discovered, is_available, missing, only_check, preview_from, proposal,
};

const POLICIES: [(ManagerActionId, &str, &str); 3] = [
    (
        ManagerActionId::TmpfilesCleanUser,
        "Your temporary files your tmpfiles.d rules have retired",
        "Only what your own tmpfiles.d age rules allow is removed; Disktop picks no files.",
    ),
    (
        ManagerActionId::TmpfilesCleanSystem,
        "Temporary files the system's tmpfiles.d rules have retired",
        "Only what this system's own tmpfiles.d age rules allow is removed; Disktop picks no files.",
    ),
    (
        ManagerActionId::TmpfilesCleanCrash,
        "Crash reports and core dumps the system's tmpfiles.d rules have retired",
        "Only what this system's own tmpfiles.d age rules allow under /var/crash and /var/lib/systemd/coredump is removed; Disktop picks no files.",
    ),
];

struct DryRun {
    removals: u64,
    unreadable: bool,
}

impl DryRun {
    fn read(answer: &ToolOutput) -> Option<Self> {
        is_available(answer).then(|| {
            let lines = || answer.stderr.split('\n');
            Self {
                removals: lines()
                    .filter(|line| line.starts_with("Would remove "))
                    .count() as u64,
                unreadable: lines().any(|line| line.contains("Permission denied")),
            }
        })
    }

    fn entries(&self) -> String {
        let plural = if self.removals == 1 { "y" } else { "ies" };
        format!("{} entr{plural}", self.removals)
    }
}

pub struct TmpfilesAdapter {
    tools: Arc<dyn ToolPort>,
    installed: Installed,
}

impl TmpfilesAdapter {
    pub fn new(tools: Arc<dyn ToolPort>, installed: Installed) -> Self {
        Self { tools, installed }
    }

    fn dry_run(&self, action: ManagerActionId, cancel: &CancelToken) -> Result<ToolOutput> {
        let commands = (action.spec().commands)(&[], &ManagerParameters::new());
        let arguments: Vec<&str> = commands[0]
            .arguments
            .iter()
            .flat_map(|argument| {
                let dry_run = (argument == "--clean").then_some("--dry-run");
                [argument.as_str()].into_iter().chain(dry_run)
            })
            .collect();
        ask(&*self.tools, "systemd-tmpfiles", &arguments, cancel)
    }
}

impl ManagerAdapter for TmpfilesAdapter {
    fn id(&self) -> ManagerAdapterId {
        ManagerAdapterId::Tmpfiles
    }

    fn discover(&self, cancel: &CancelToken) -> Result<ManagerDiscovery> {
        check(cancel)?;
        if !(self.installed)("systemd-tmpfiles") {
            return Ok(missing(
                self.id(),
                "systemd-tmpfiles is not installed on this machine.",
            ));
        }
        let mut proposals = vec![];
        for (action, title, policy) in POLICIES {
            let answer = self.dry_run(action, cancel)?;
            if answer.capability.status == CapabilityStatus::PermissionDenied {
                return Err(Error::CapabilityUnavailable(answer.capability));
            }
            let base = proposal(action, title);
            proposals.push(match DryRun::read(&answer) {
                None => ManagerProposal {
                    evidence: vec![
                        policy.into(),
                        "This systemd cannot preview a clean, so how much it removes is not known beforehand.".into(),
                    ],
                    offered: true,
                    ..base
                },
                Some(dry_run) => {
                    let mut evidence = vec![
                        policy.into(),
                        format!("A dry run says {} would be removed.", dry_run.entries()),
                    ];
                    if dry_run.unreadable {
                        evidence.push("Some directories could not be read by this user, so more may be removed than the dry run counted.".into());
                    }
                    ManagerProposal {
                        evidence,
                        count: ManagerCount::Estimated(dry_run.removals),
                        preview: ManagerPreview::Simulated,
                        offered: dry_run.removals > 0 || dry_run.unreadable,
                        ..base
                    }
                }
            });
        }
        Ok(discovered(
            self.id(),
            "systemd-tmpfiles is installed.",
            proposals,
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

    fn preflight(&self, _: &ManagerScope, _: &CancelToken) -> Result<PreflightResult> {
        Ok(PreflightResult::default())
    }

    fn verify(
        &self,
        scope: &ManagerScope,
        _: &BTreeSet<usize>,
        _: &[CommandRun],
    ) -> Result<ManagerVerification> {
        let after = DryRun::read(&self.dry_run(scope.action, &CancelToken::new())?);
        Ok(match after {
            None => only_check(
                VerificationOutcome::Unavailable,
                "This systemd cannot preview a clean, so the result could not be checked.",
            ),
            Some(DryRun { removals: 0, .. }) => only_check(
                VerificationOutcome::Passed,
                "A dry run afterwards finds nothing more the policy would remove.",
            ),
            Some(after) => only_check(
                VerificationOutcome::Failed,
                format!(
                    "A dry run afterwards still finds {} the policy would remove.",
                    after.entries()
                ),
            ),
        })
    }

    fn space_path(&self, scope: &ManagerScope) -> Option<String> {
        Some(
            match scope.action {
                ManagerActionId::TmpfilesCleanCrash => "/var/lib/systemd/coredump",
                _ => "/tmp",
            }
            .into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::support::testing::{FakeTools, answered, refused, scope};
    use super::*;

    const DRY: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/managers/tmpfiles-dry-run.txt"
    ));
    const CRASH: &str =
        "systemd-tmpfiles --clean --dry-run --prefix=/var/crash --prefix=/var/lib/systemd/coredump";
    const SYSTEM: &str = "systemd-tmpfiles --clean --dry-run";
    const USER: &str = "systemd-tmpfiles --user --clean --dry-run";

    fn adapter(answers: &'static [(&str, &str)]) -> TmpfilesAdapter {
        let tools = FakeTools::new(|command, _| {
            let found = answers.iter().find(|(asked, _)| *asked == command);
            found.map(|(_, stderr)| ToolOutput {
                stderr: (*stderr).into(),
                ..answered("")
            })
        });
        TmpfilesAdapter::new(Arc::new(tools), Arc::new(|_| true))
    }

    fn proposals(answers: &'static [(&str, &str)]) -> Vec<ManagerProposal> {
        let discovery = adapter(answers).discover(&CancelToken::new()).unwrap();
        assert_eq!(discovery.proposals.len(), 3);
        discovery.proposals
    }

    #[test]
    fn a_dry_run_is_counted_and_an_unreadable_directory_makes_it_a_floor() {
        let [user, system, crash] =
            <[_; 3]>::try_from(proposals(&[(CRASH, DRY), (SYSTEM, DRY), (USER, "")])).unwrap();
        assert_eq!(crash.action, ManagerActionId::TmpfilesCleanCrash);
        assert_eq!(crash.count, ManagerCount::Estimated(2));
        assert_eq!(crash.preview, ManagerPreview::Simulated);
        assert!(crash.offered);
        assert_eq!(
            crash.evidence[1],
            "A dry run says 2 entries would be removed."
        );
        assert!(system.evidence[2].contains("could not be read"));
        assert_eq!(user.count, ManagerCount::Estimated(0));
        assert!(!user.offered);
    }

    #[test]
    fn a_systemd_without_dry_run_offers_the_policy_uncounted() {
        for proposal in proposals(&[]) {
            assert_eq!(proposal.preview, ManagerPreview::None);
            assert_eq!(proposal.count, ManagerCount::Unknown);
            assert!(proposal.offered);
        }
    }

    #[test]
    fn a_denied_dry_run_is_a_permission_error_and_an_absent_tool_is_missing() {
        let denied = Arc::new(FakeTools::new(|_, _| {
            Some(refused(CapabilityStatus::PermissionDenied, ""))
        }));
        let adapter = TmpfilesAdapter::new(denied, Arc::new(|_| true));
        assert!(matches!(
            adapter.discover(&CancelToken::new()),
            Err(Error::CapabilityUnavailable(_))
        ));
        let absent = TmpfilesAdapter::new(FakeTools::table(&[]), Arc::new(|_| false));
        let discovery = absent.discover(&CancelToken::new()).unwrap();
        assert_eq!(discovery.capability.status, CapabilityStatus::MissingTool);
    }

    #[test]
    fn a_clean_is_verified_by_another_dry_run() {
        let scope = scope(ManagerActionId::TmpfilesCleanCrash, &[]);
        let one: &[(&str, &str)] = &[(CRASH, "Would remove \"/var/crash/a\"")];
        for (answers, outcome, detail) in [
            (
                &[(CRASH, "")][..],
                VerificationOutcome::Passed,
                "nothing more",
            ),
            (one, VerificationOutcome::Failed, "still finds 1 entry the"),
            (&[], VerificationOutcome::Unavailable, "cannot preview"),
        ] {
            let verification = adapter(answers)
                .verify(&scope, &BTreeSet::new(), &[])
                .unwrap();
            assert_eq!(verification.checks[0].outcome, outcome);
            assert!(verification.checks[0].detail.contains(detail));
        }
    }
}
