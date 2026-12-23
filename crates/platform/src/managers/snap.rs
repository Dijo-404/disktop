use std::collections::BTreeSet;
use std::sync::Arc;

use disktop_core::domain::managers::{
    ManagerActionId, ManagerAdapterId, ManagerCount, ManagerItem, ManagerParameters,
    ManagerPreview, ManagerScope,
};
use disktop_core::domain::models::{Capability, Warning};
use disktop_core::domain::paths::{RawPath, sanitize_text};
use disktop_core::ports::managers::{
    BytesBasis, CommandRun, ManagerAdapter, ManagerDiscovery, ManagerPreviewOutcome,
    ManagerProposal, ManagerVerification, PreflightResult,
};
use disktop_core::ports::providers::{PathProbe, ToolPort};
use disktop_core::{CancelToken, Result};

use super::support::{
    ask, check, discovered, is_available, listed_again, preview_from, proposal, refusal,
    skip_absent, total_bytes, unavailable,
};

const SNAPS: &str = "/var/lib/snapd/snaps";

#[derive(Debug, Default)]
struct Revisions {
    disabled: Vec<String>,
    all: BTreeSet<String>,
    unreadable: Vec<String>,
}

fn parse_snap_revisions(text: &str) -> Revisions {
    let accepts = ManagerActionId::SnapRemoveDisabled.spec().item_pattern;
    let mut revisions = Revisions::default();
    for line in text.split('\n').skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [name, _, revision, _, _, .., notes] = fields[..] else {
            continue;
        };
        let id = format!("{name}={revision}");
        if !accepts.is_some_and(|accepts| accepts(&id)) {
            revisions.unreadable.push(id);
            continue;
        }
        if notes.split(',').any(|note| note == "disabled") {
            revisions.disabled.push(id.clone());
        }
        revisions.all.insert(id);
    }
    revisions
}

pub struct SnapAdapter {
    tools: Arc<dyn ToolPort>,
    paths: Arc<dyn PathProbe>,
}

impl SnapAdapter {
    pub fn new(tools: Arc<dyn ToolPort>, paths: Arc<dyn PathProbe>) -> Self {
        Self { tools, paths }
    }

    fn revisions(
        &self,
        cancel: &CancelToken,
    ) -> Result<std::result::Result<Revisions, Capability>> {
        let answer = ask(&*self.tools, "snap", &["list", "--all"], cancel)?;
        Ok(if is_available(&answer) {
            Ok(parse_snap_revisions(&answer.stdout))
        } else {
            Err(answer.capability)
        })
    }
}

impl ManagerAdapter for SnapAdapter {
    fn id(&self) -> ManagerAdapterId {
        ManagerAdapterId::Snap
    }

    fn discover(&self, cancel: &CancelToken) -> Result<ManagerDiscovery> {
        let revisions = match self.revisions(cancel)? {
            Ok(revisions) => revisions,
            Err(capability) => return Ok(unavailable(self.id(), capability)),
        };
        let mut items = vec![];
        for id in revisions.disabled {
            check(cancel)?;
            let file = format!("{SNAPS}/{}.snap", id.replace('=', "_"));
            let facts = self.paths.facts(&RawPath::from_utf8(&file))?;
            items.push(ManagerItem {
                id,
                bytes: facts.map(|facts| facts.allocated_bytes),
            });
        }
        let warnings = revisions
            .unreadable
            .iter()
            .map(|id| {
                Warning::new(
                    "manager-item-skipped",
                    format!(
                        "{} was left out: it is not a name Disktop will hand to snap.",
                        sanitize_text(id)
                    ),
                )
            })
            .collect();
        let estimated_bytes = total_bytes(&items);
        let disabled = ManagerProposal {
            evidence: vec![
                format!(
                    "{} revision(s) are installed and disabled; snapd keeps them so a refresh can be reverted.",
                    items.len()
                ),
                "Each is removed by its own `snap remove NAME --revision=REV`, so the active revision is never named.".into(),
            ],
            count: ManagerCount::Exact(items.len() as u64),
            estimated_bytes,
            bytes_basis: estimated_bytes.map_or(BytesBasis::Unknown, |_| BytesBasis::Stat),
            preview: ManagerPreview::Listed,
            offered: !items.is_empty(),
            items,
            ..proposal(ManagerActionId::SnapRemoveDisabled, "Disabled snap revisions")
        };
        Ok(discovered(
            self.id(),
            "snap answered.",
            vec![disabled],
            warnings,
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

    fn preflight(&self, scope: &ManagerScope, cancel: &CancelToken) -> Result<PreflightResult> {
        Ok(match self.revisions(cancel)? {
            Ok(revisions) => skip_absent(
                scope,
                &revisions.disabled.into_iter().collect(),
                "That revision is no longer an installed, disabled one.",
            ),
            Err(_) => refusal("snap could not be asked which revisions are disabled now."),
        })
    }

    fn verify(
        &self,
        scope: &ManagerScope,
        attempted: &BTreeSet<usize>,
        _: &[CommandRun],
    ) -> Result<ManagerVerification> {
        let present = self
            .revisions(&CancelToken::new())?
            .ok()
            .map(|revisions| revisions.all);
        Ok(listed_again(scope, attempted, present.as_ref(), "snap"))
    }

    fn space_path(&self, _: &ManagerScope) -> Option<String> {
        Some(SNAPS.into())
    }
}

#[cfg(test)]
mod tests {
    use super::super::support::testing::{FakePaths, FakeTools, outcomes, scope};
    use super::*;
    use disktop_core::ports::managers::VerdictOutcome;

    const LIST: &str = "Name    Version    Rev    Tracking       Publisher   Notes
core20  20240416   2318   latest/stable  canonical✓  base,disabled
core20  20240705   2379   latest/stable  canonical✓  base
firefox 129.0      4757   latest/stable  mozilla✓    disabled
firefox 130.0      4793   latest/stable  mozilla✓    -
Bad_Name 1.0       12     latest/stable  someone     disabled
";

    fn adapter(list: &str) -> SnapAdapter {
        SnapAdapter::new(
            FakeTools::table(&[("snap list --all", list)]),
            Arc::new(FakePaths::new([
                ("/var/lib/snapd/snaps/core20_2318.snap", 65_536_000),
                ("/var/lib/snapd/snaps/firefox_4757.snap", 250_000_000),
            ])),
        )
    }

    fn reviewed() -> ManagerScope {
        scope(
            ManagerActionId::SnapRemoveDisabled,
            &["core20=2318", "firefox=4757"],
        )
    }

    #[test]
    fn only_disabled_revisions_are_proposed_and_an_odd_name_is_reported() {
        let discovery = adapter(LIST).discover(&CancelToken::new()).unwrap();
        let proposal = &discovery.proposals[0];
        let items: Vec<_> = proposal
            .items
            .iter()
            .map(|item| (item.id.as_str(), item.bytes))
            .collect();
        assert_eq!(
            items,
            [
                ("core20=2318", Some(65_536_000)),
                ("firefox=4757", Some(250_000_000))
            ]
        );
        assert_eq!(proposal.count, ManagerCount::Exact(2));
        assert_eq!(proposal.estimated_bytes, Some(315_536_000));
        assert_eq!(discovery.warnings.len(), 1);
        assert_eq!(discovery.warnings[0].code, "manager-item-skipped");
    }

    #[test]
    fn a_revision_that_is_enabled_again_is_skipped() {
        let preflight = adapter(&LIST.replace("base,disabled", "base"))
            .preflight(&reviewed(), &CancelToken::new())
            .unwrap();
        assert_eq!(preflight.refusal, None);
        assert!(preflight.skipped.keys().eq(&[0]));
    }

    #[test]
    fn a_revision_still_listed_after_removal_is_a_failure() {
        let after: Vec<&str> = LIST.lines().filter(|line| !line.contains("2318")).collect();
        let verification = adapter(&after.join("\n"))
            .verify(&reviewed(), &BTreeSet::from([0, 1]), &[])
            .unwrap();
        assert_eq!(
            outcomes(&verification),
            [VerdictOutcome::Completed, VerdictOutcome::Failed]
        );
    }
}
