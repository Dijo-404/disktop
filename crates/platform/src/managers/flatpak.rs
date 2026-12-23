use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use disktop_core::domain::actions::VerificationOutcome;
use disktop_core::domain::managers::{
    ManagerActionId, ManagerAdapterId, ManagerItem, ManagerParameters, ManagerScope,
};
use disktop_core::domain::models::CapabilityStatus;
use disktop_core::domain::paths::sanitize_text;
use disktop_core::ports::managers::{
    CommandRun, ManagerAdapter, ManagerDiscovery, ManagerPreviewOutcome, ManagerProposal,
    ManagerVerification, PreflightResult,
};
use disktop_core::ports::providers::{ToolOutput, ToolPort};
use disktop_core::{CancelToken, Error, Result};

use super::support::{ask, discovered, is_available, missing, only_check, preview_from, proposal};

type Refs = BTreeSet<String>;

pub struct FlatpakAdapter {
    tools: Arc<dyn ToolPort>,
    home: String,
    before: Mutex<BTreeMap<ManagerActionId, Option<Refs>>>,
}

impl FlatpakAdapter {
    pub fn new(tools: Arc<dyn ToolPort>, home: impl Into<String>) -> Self {
        Self {
            tools,
            home: home.into(),
            before: Mutex::default(),
        }
    }

    fn list(&self, action: ManagerActionId, cancel: &CancelToken) -> Result<ToolOutput> {
        let flag = match action {
            ManagerActionId::FlatpakRemoveUnusedUser => "--user",
            _ => "--system",
        };
        ask(
            &*self.tools,
            "flatpak",
            &["list", flag, "--columns=ref"],
            cancel,
        )
    }
}

fn refs(answer: &ToolOutput) -> Option<Refs> {
    is_available(answer).then(|| {
        answer
            .stdout
            .split('\n')
            .map(str::trim)
            .filter(|line| {
                !line.is_empty()
                    && line.len() <= 256
                    && !line.bytes().any(|byte| byte.is_ascii_control())
            })
            .map(Into::into)
            .collect()
    })
}

impl ManagerAdapter for FlatpakAdapter {
    fn id(&self) -> ManagerAdapterId {
        ManagerAdapterId::Flatpak
    }

    fn discover(&self, cancel: &CancelToken) -> Result<ManagerDiscovery> {
        let mut proposals = vec![];
        for (action, title) in [
            (
                ManagerActionId::FlatpakRemoveUnusedUser,
                "Unused Flatpak runtimes in your installation",
            ),
            (
                ManagerActionId::FlatpakRemoveUnusedSystem,
                "Unused Flatpak runtimes in the system installation",
            ),
        ] {
            let answer = self.list(action, cancel)?;
            if answer.capability.status == CapabilityStatus::PermissionDenied {
                return Err(Error::CapabilityUnavailable(answer.capability));
            }
            let Some(installed) = refs(&answer) else {
                continue;
            };
            proposals.push(ManagerProposal {
                evidence: vec![
                    format!("{} ref(s) are installed in this installation.", installed.len()),
                    "Flatpak decides which runtimes and extensions no installed application uses; Disktop lists what it removed afterwards.".into(),
                ],
                offered: !installed.is_empty(),
                ..proposal(action, title)
            });
        }
        Ok(if proposals.is_empty() {
            missing(self.id(), "flatpak is not installed or did not answer.")
        } else {
            discovered(self.id(), "flatpak answered.", proposals, vec![])
        })
    }

    fn preview(
        &self,
        action: ManagerActionId,
        _: &ManagerParameters,
        cancel: &CancelToken,
    ) -> Result<ManagerPreviewOutcome> {
        Ok(preview_from(self.discover(cancel)?, action))
    }

    fn preflight(&self, scope: &ManagerScope, cancel: &CancelToken) -> Result<PreflightResult> {
        let installed = refs(&self.list(scope.action, cancel)?);
        self.before
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(scope.action, installed);
        Ok(PreflightResult::default())
    }

    fn verify(
        &self,
        scope: &ManagerScope,
        _: &BTreeSet<usize>,
        _: &[CommandRun],
    ) -> Result<ManagerVerification> {
        let after = refs(&self.list(scope.action, &CancelToken::new())?);
        let earlier = self
            .before
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&scope.action)
            .flatten();
        let (Some(earlier), Some(after)) = (earlier, after) else {
            return Ok(only_check(
                VerificationOutcome::Unavailable,
                "Flatpak's installed refs could not be listed on both sides.",
            ));
        };
        let removed: Vec<String> = earlier.difference(&after).cloned().collect();
        let detail = if removed.is_empty() {
            "Flatpak found nothing unused.".to_owned()
        } else {
            format!(
                "Flatpak removed {} ref(s): {}{}.",
                removed.len(),
                sanitize_text(&removed[..removed.len().min(3)].join(", ")),
                if removed.len() > 3 { ", …" } else { "" }
            )
        };
        Ok(ManagerVerification {
            observed: removed
                .into_iter()
                .map(|id| ManagerItem { id, bytes: None })
                .collect(),
            ..only_check(VerificationOutcome::Passed, detail)
        })
    }

    fn space_path(&self, scope: &ManagerScope) -> Option<String> {
        Some(match scope.action {
            ManagerActionId::FlatpakRemoveUnusedUser => {
                format!("{}/.local/share/flatpak", self.home)
            }
            _ => "/var/lib/flatpak".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::support::testing::{FakeTools, answered, scope};
    use super::*;
    use disktop_core::domain::managers::{ManagerCount, ManagerPreview};

    const USER: &str = "flatpak list --user --columns=ref";
    const SYSTEM: &str = "flatpak list --system --columns=ref";
    const BEFORE: &str = "org.gnome.Platform/x86_64/45\norg.gnome.Platform/x86_64/46\norg.example.App/x86_64/stable\n";
    const AFTER: &str = "org.gnome.Platform/x86_64/46\norg.example.App/x86_64/stable\n";

    #[test]
    fn refs_without_a_kind_prefix_are_enough_to_offer_the_cleanup() {
        let tools = FakeTools::table(&[(USER, BEFORE), (SYSTEM, "")]);
        let discovery = FlatpakAdapter::new(tools, "/home/example")
            .discover(&CancelToken::new())
            .unwrap();
        let offered: Vec<bool> = discovery
            .proposals
            .iter()
            .map(|each| each.offered)
            .collect();
        assert_eq!(offered, [true, false]);
        for proposal in &discovery.proposals {
            assert_eq!(proposal.count, ManagerCount::Unknown);
            assert_eq!(proposal.preview, ManagerPreview::None);
        }
    }

    #[test]
    fn what_flatpak_removed_is_reported_as_observed() {
        let answers = Mutex::new(vec![BEFORE, AFTER]);
        let tools = Arc::new(FakeTools::new(move |command, _| {
            assert_eq!(command, USER);
            Some(answered(answers.lock().unwrap().remove(0)))
        }));
        let flatpak = FlatpakAdapter::new(tools, "/home/example");
        let scope = scope(ManagerActionId::FlatpakRemoveUnusedUser, &[]);
        flatpak.preflight(&scope, &CancelToken::new()).unwrap();
        let verification = flatpak.verify(&scope, &BTreeSet::new(), &[]).unwrap();
        assert_eq!(verification.observed.len(), 1);
        assert_eq!(verification.observed[0].id, "org.gnome.Platform/x86_64/45");
        assert_eq!(
            verification.checks[0].detail,
            "Flatpak removed 1 ref(s): org.gnome.Platform/x86_64/45."
        );
        assert_eq!(
            flatpak.space_path(&scope).unwrap(),
            "/home/example/.local/share/flatpak"
        );
    }

    #[test]
    fn an_absent_flatpak_is_a_missing_manager() {
        let discovery = FlatpakAdapter::new(FakeTools::table(&[]), "/home/example")
            .discover(&CancelToken::new())
            .unwrap();
        assert_eq!(discovery.capability.status, CapabilityStatus::MissingTool);
    }
}
