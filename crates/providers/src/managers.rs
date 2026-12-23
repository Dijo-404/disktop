use std::sync::Arc;

use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::{
    Finding, FindingCategory, FindingConfidence, SizeBasis, finding_size,
};
use disktop_core::domain::managers::{
    ManagerActionId, ManagerAdapterId, ManagerCount, ManagerPrivilege, describe_command,
};
use disktop_core::domain::models::{Capability, CapabilityStatus, Warning};
use disktop_core::ports::managers::{BytesBasis, ManagerInventoryPort, ManagerProposal};
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{FindingInput, available, build_finding, safe_text};

const ID: &str = "managers";
const VERSION: u32 = 1;

pub struct ManagerProvider {
    inventory: Arc<dyn ManagerInventoryPort>,
}

impl ManagerProvider {
    pub fn new(inventory: Arc<dyn ManagerInventoryPort>) -> Self {
        Self { inventory }
    }
}

impl FindingProvider for ManagerProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[
            FindingCategory::PackageCache,
            FindingCategory::Log,
            FindingCategory::InstalledApp,
            FindingCategory::ContainerData,
            FindingCategory::OldKernel,
            FindingCategory::Temporary,
            FindingCategory::CrashDump,
        ]
    }

    fn probe(
        &self,
        _environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        Ok(available("Manager adapters are asked during discovery."))
    }

    fn discover(
        &self,
        _environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let mut result = DiscoveryResult {
            findings: vec![],
            warnings: vec![],
            complete: true,
        };
        for discovery in self.inventory.discover(cancel)? {
            result.complete &= !discovery
                .warnings
                .iter()
                .any(|warning| warning.code == "manager-failed");
            result.warnings.extend(discovery.warnings);
            match discovery.capability.status {
                CapabilityStatus::Available => {
                    for proposal in discovery.proposals {
                        result
                            .findings
                            .push(to_finding(proposal, &discovery.capability)?);
                    }
                }
                CapabilityStatus::PermissionDenied => {
                    result.complete = false;
                    result.warnings.push(Warning::new(
                        "manager-denied",
                        discovery.capability.explanation,
                    ));
                }
                _ => {}
            }
        }
        Ok(result)
    }
}

fn category_of(action: ManagerActionId) -> FindingCategory {
    if action == ManagerActionId::TmpfilesCleanCrash {
        return FindingCategory::CrashDump;
    }
    match action.spec().adapter {
        ManagerAdapterId::Apt | ManagerAdapterId::Dnf | ManagerAdapterId::Pacman => {
            FindingCategory::PackageCache
        }
        ManagerAdapterId::Journald => FindingCategory::Log,
        ManagerAdapterId::Snap | ManagerAdapterId::Flatpak => FindingCategory::InstalledApp,
        ManagerAdapterId::Docker | ManagerAdapterId::Podman => FindingCategory::ContainerData,
        ManagerAdapterId::Kernels => FindingCategory::OldKernel,
        ManagerAdapterId::Tmpfiles => FindingCategory::Temporary,
    }
}

fn to_finding(proposal: ManagerProposal, capability: &Capability) -> Result<Finding> {
    let action = proposal.action;
    let spec = action.spec();
    let commands = (spec.commands)(&proposal.items, &proposal.parameters);
    let described = |count: usize| {
        let described: Vec<String> = commands[..count]
            .iter()
            .map(|command| describe_command(command, spec.privilege))
            .collect();
        described.join("; ")
    };
    let scope = if commands.len() <= 3 {
        described(commands.len())
    } else {
        format!(
            "{}; and {} more, one per item",
            described(1),
            commands.len() - 1
        )
    };
    let count = match proposal.count {
        ManagerCount::Exact(count) => format!("Exactly {count} item(s)."),
        ManagerCount::Estimated(count) => format!("About {count} item(s)."),
        ManagerCount::Unknown => {
            "How many entries go is the manager's decision and is not known beforehand.".into()
        }
    };
    let (basis, explanation) = match (proposal.estimated_bytes, proposal.bytes_basis) {
        (None, _) => (
            SizeBasis::Unknown,
            "The manager does not say beforehand how much it would remove.",
        ),
        (Some(_), BytesBasis::Stat) => (
            SizeBasis::Stat,
            "Blocks on disk of the files listed, from one stat each.",
        ),
        (Some(_), _) => (
            SizeBasis::ManagerReported,
            "The manager's own figure, which is an estimate of what it would free.",
        ),
    };
    let privilege = match spec.privilege {
        ManagerPrivilege::Root => {
            "Needs administrator rights; Disktop asks sudo or pkexec for these commands only, after you confirm."
        }
        ManagerPrivilege::User => "Runs as you, with no extra rights.",
    };

    Ok(Finding {
        manager_action: Some(action.as_str().into()),
        ..build_finding(FindingInput {
            slug: proposal.slug.unwrap_or_else(|| action.as_str().into()),
            title: safe_text(&proposal.title, 120),
            evidence: proposal
                .evidence
                .iter()
                .map(|line| safe_text(line, 400))
                .chain([count, privilege.into()])
                .collect(),
            manager_scope: Some(scope),
            size: finding_size(proposal.estimated_bytes, basis, explanation)?,
            confidence: FindingConfidence::Likely,
            capability: capability.clone(),
            actions: if proposal.offered {
                vec![ActionOperation::Manager]
            } else {
                vec![]
            },
            regeneration_cost: spec.regeneration_cost.map(Into::into),
            ..FindingInput::new(ID, VERSION, category_of(action))
        })
    })
}

#[cfg(test)]
mod tests {
    use disktop_core::domain::managers::{ManagerItem, ManagerParameters, ManagerPreview};
    use disktop_core::ports::managers::{ManagerDiscovery, ManagerPreviewOutcome};

    use super::*;
    use crate::support::testing::{discover, environment};

    struct Inventory(Vec<ManagerDiscovery>);

    impl ManagerInventoryPort for Inventory {
        fn discover(&self, _cancel: &CancelToken) -> Result<Vec<ManagerDiscovery>> {
            Ok(self.0.clone())
        }

        fn preview(
            &self,
            _action: ManagerActionId,
            _parameters: &ManagerParameters,
            _cancel: &CancelToken,
        ) -> Result<ManagerPreviewOutcome> {
            unreachable!()
        }
    }

    fn proposal(action: ManagerActionId, ids: &[String]) -> ManagerProposal {
        ManagerProposal {
            action,
            slug: None,
            title: "Stopped\u{1b}[31m containers".into(),
            evidence: vec!["1 container(s) have exited.".into()],
            items: ids
                .iter()
                .map(|id| ManagerItem {
                    id: id.clone(),
                    bytes: None,
                })
                .collect(),
            count: ManagerCount::Exact(ids.len() as u64),
            estimated_bytes: None,
            bytes_basis: BytesBasis::Unknown,
            preview: ManagerPreview::Listed,
            offered: true,
            parameters: ManagerParameters::new(),
        }
    }

    fn discovery(
        adapter: ManagerAdapterId,
        status: CapabilityStatus,
        proposals: Vec<ManagerProposal>,
    ) -> ManagerDiscovery {
        ManagerDiscovery {
            adapter,
            capability: Capability {
                status,
                explanation: "Join the docker group.".into(),
            },
            proposals,
            warnings: vec![],
        }
    }

    fn run(discoveries: Vec<ManagerDiscovery>) -> DiscoveryResult {
        let provider = ManagerProvider::new(Arc::new(Inventory(discoveries)));
        discover(&provider, &environment()).1
    }

    fn found(proposal: ManagerProposal) -> Finding {
        let result = run(vec![discovery(
            proposal.action.spec().adapter,
            CapabilityStatus::Available,
            vec![proposal],
        )]);
        assert!(result.complete);
        result.findings.into_iter().next().unwrap()
    }

    #[test]
    fn an_offered_proposal_shows_its_command_and_offers_only_a_manager_action() {
        let id = "c".repeat(64);
        let action = ManagerActionId::DockerRemoveStoppedContainers;
        let finding = found(proposal(action, std::slice::from_ref(&id)));
        assert_eq!(finding.id, "managers:docker.remove-stopped-containers");
        assert_eq!(finding.manager_action.as_deref(), Some(action.as_str()));
        assert_eq!(finding.category, FindingCategory::ContainerData);
        assert_eq!(finding.available_action_ids, [ActionOperation::Manager]);
        assert!(finding.paths.is_empty());
        assert_eq!(
            finding.manager_scope,
            Some(format!("docker container rm -- {id}"))
        );
        assert_eq!(finding.size.basis, SizeBasis::Unknown);
        assert_eq!(finding.title, "Stopped\u{241b}[31m containers");
        assert_eq!(
            finding.evidence,
            [
                "1 container(s) have exited.",
                "Exactly 1 item(s).",
                "Runs as you, with no extra rights."
            ]
        );
    }

    #[test]
    fn a_reported_proposal_offers_nothing_and_keeps_its_own_id() {
        let finding = found(ManagerProposal {
            slug: Some("docker.named-volumes".into()),
            offered: false,
            count: ManagerCount::Unknown,
            ..proposal(ManagerActionId::DockerRemoveAnonymousVolumes, &[])
        });
        assert_eq!(finding.id, "managers:docker.named-volumes");
        assert!(finding.available_action_ids.is_empty());
        assert!(finding.evidence[1].starts_with("How many"));
    }

    #[test]
    fn a_root_action_says_so_and_a_size_keeps_its_basis() {
        for (basis, expected) in [
            (BytesBasis::Stat, SizeBasis::Stat),
            (BytesBasis::ManagerReported, SizeBasis::ManagerReported),
            (BytesBasis::Unknown, SizeBasis::ManagerReported),
        ] {
            let finding = found(ManagerProposal {
                estimated_bytes: Some(10),
                bytes_basis: basis,
                ..proposal(ManagerActionId::AptClean, &["a_1_all.deb".into()])
            });
            assert_eq!(finding.category, FindingCategory::PackageCache);
            assert_eq!(
                (finding.size.bytes, finding.size.basis),
                (Some(10), expected)
            );
            assert!(finding.evidence[2].contains("administrator rights"));
            assert_eq!(finding.manager_scope.as_deref(), Some("sudo apt-get clean"));
        }
        let crash = found(proposal(ManagerActionId::TmpfilesCleanCrash, &[]));
        assert_eq!(crash.category, FindingCategory::CrashDump);
    }

    #[test]
    fn a_denied_or_failed_manager_makes_the_result_incomplete_and_a_missing_one_does_not() {
        use CapabilityStatus::{Available, MissingTool, PermissionDenied};
        let failed = ManagerDiscovery {
            warnings: vec![Warning::new("manager-failed", "snap broke")],
            ..discovery(ManagerAdapterId::Snap, Available, vec![])
        };
        for (entry, code) in [
            (
                discovery(ManagerAdapterId::Docker, PermissionDenied, vec![]),
                Some("manager-denied"),
            ),
            (failed, Some("manager-failed")),
            (discovery(ManagerAdapterId::Snap, MissingTool, vec![]), None),
        ] {
            let result = run(vec![entry]);
            assert_eq!(result.complete, code.is_none());
            let codes: Vec<&str> = result
                .warnings
                .iter()
                .map(|warning| warning.code.as_str())
                .collect();
            assert_eq!(codes, Vec::from_iter(code));
        }
    }
}
