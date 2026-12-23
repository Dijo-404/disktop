use std::cmp::Reverse;
use std::sync::Arc;

use disktop_core::domain::findings::{
    Finding, FindingCategory, FindingConfidence, FindingSize, SizeBasis, finding_size,
};
use disktop_core::domain::models::{Bytes, Capability, CapabilityStatus, EntryKind, Warning};
use disktop_core::domain::paths::is_within;
use disktop_core::ports::packages::{InstalledPackage, ManagerInventory, PackageInventoryPort};
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{
    FindingInput, available, basename, build_finding, exists, missing_tool, safe_slug, safe_text,
    slug_for_path,
};

const ID: &str = "apps.installed";
const VERSION: u32 = 1;
const PER_MANAGER: usize = 5;

pub struct InstalledAppsProvider {
    packages: Arc<dyn PackageInventoryPort>,
}

impl InstalledAppsProvider {
    pub fn new(packages: Arc<dyn PackageInventoryPort>) -> Self {
        Self { packages }
    }
}

impl FindingProvider for InstalledAppsProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::InstalledApp]
    }

    fn probe(
        &self,
        _environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<Capability> {
        let inventories = self.packages.list(cancel)?;
        let names = |wanted: fn(&ManagerInventory) -> bool| {
            let names: Vec<&str> = inventories
                .iter()
                .filter(|inventory| wanted(inventory))
                .map(|inventory| inventory.manager.as_str())
                .collect();
            (!names.is_empty()).then(|| names.join(", "))
        };
        Ok(if let Some(answered) = names(is_available) {
            available(format!("{answered} answered."))
        } else if let Some(unread) = names(|inventory| refusal(inventory).is_some()) {
            available(format!("{unread} could not be read."))
        } else {
            missing_tool("No supported package manager answered on this machine.")
        })
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let inventories = self.packages.list(cancel)?;
        let warnings: Vec<Warning> = inventories.iter().filter_map(refusal).collect();
        let answered = || {
            inventories
                .iter()
                .filter(|inventory| is_available(inventory))
        };

        let mut findings = Vec::new();
        for inventory in answered().filter(|inventory| !inventory.packages.is_empty()) {
            findings.push(summary_finding(inventory)?);
        }
        for inventory in answered() {
            for (entry, bytes) in largest(&inventory.packages) {
                findings.push(package_finding(inventory, entry, bytes)?);
            }
        }
        findings.extend(app_image_findings(environment)?);
        Ok(DiscoveryResult {
            findings,
            complete: warnings.is_empty(),
            warnings,
        })
    }
}

fn is_available(inventory: &ManagerInventory) -> bool {
    inventory.capability.status == CapabilityStatus::Available
}

fn refusal(inventory: &ManagerInventory) -> Option<Warning> {
    let (code, verb) = if inventory.capability.status == CapabilityStatus::PermissionDenied {
        ("manager-denied", "refused to list")
    } else if inventory.failed {
        ("manager-failed", "could not list")
    } else {
        return None;
    };
    Some(Warning::new(
        code,
        format!(
            "{} {verb} its packages: {}",
            inventory.manager, inventory.capability.explanation
        ),
    ))
}

fn installed(inventory: &ManagerInventory) -> FindingInput {
    FindingInput {
        confidence: FindingConfidence::Likely,
        capability: inventory.capability.clone(),
        active: true,
        ..FindingInput::new(ID, VERSION, FindingCategory::InstalledApp)
    }
}

fn manager_reported(inventory: &ManagerInventory, bytes: Bytes) -> Result<FindingSize> {
    finding_size(
        Some(bytes),
        SizeBasis::ManagerReported,
        &inventory.size_meaning,
    )
}

fn summary_slug(inventory: &ManagerInventory) -> String {
    format!("{}-installed", inventory.manager)
}

fn summary_finding(inventory: &ManagerInventory) -> Result<Finding> {
    let manager = &inventory.manager;
    let count = inventory.packages.len();
    let sizes: Vec<Bytes> = inventory
        .packages
        .iter()
        .filter_map(|entry| entry.reported_bytes)
        .collect();
    let unmeasured = count - sizes.len();
    Ok(build_finding(FindingInput {
        slug: summary_slug(inventory),
        title: format!("{count} packages installed through {manager}"),
        evidence: vec![
            inventory.size_meaning.clone(),
            if unmeasured == 0 {
                format!("All {count} packages reported a size.")
            } else {
                format!(
                    "{unmeasured} of {count} packages reported no size, so they add nothing to the total."
                )
            },
        ],
        manager_scope: Some(manager.clone()),
        size: if sizes.is_empty() {
            finding_size(
                None,
                SizeBasis::Unknown,
                &format!("{manager} reports no size for its packages."),
            )?
        } else {
            manager_reported(inventory, sizes.into_iter().fold(0, Bytes::saturating_add))?
        },
        ..installed(inventory)
    }))
}

fn package_finding(
    inventory: &ManagerInventory,
    entry: &InstalledPackage,
    bytes: Bytes,
) -> Result<Finding> {
    let manager = &inventory.manager;
    let version = entry.version.as_ref().map_or(String::new(), |version| {
        format!(" {}", safe_text(version, 32))
    });
    Ok(Finding {
        part_of: Some(format!("{ID}:{}", summary_slug(inventory))),
        ..build_finding(FindingInput {
            slug: format!("{manager}-{}", safe_slug(&entry.name, 64)),
            title: format!("{}{version} ({manager})", safe_text(&entry.name, 64)),
            evidence: vec![
                format!("One of the largest packages {manager} reports."),
                inventory.size_meaning.clone(),
                "Removing it is the manager's job, and the manager knows what else depends on it."
                    .into(),
            ],
            manager_scope: Some(format!("{manager} {}", entry.name)),
            size: manager_reported(inventory, bytes)?,
            ..installed(inventory)
        })
    })
}

fn largest(packages: &[InstalledPackage]) -> Vec<(&InstalledPackage, Bytes)> {
    let mut sized: Vec<_> = packages
        .iter()
        .filter_map(|entry| Some((entry, entry.reported_bytes?)))
        .collect();
    sized.sort_by_key(|(_, bytes)| Reverse(*bytes));
    sized.truncate(PER_MANAGER);
    sized
}

fn app_image_findings(environment: &DiscoveryEnvironment) -> Result<Vec<Finding>> {
    let mut findings = Vec::new();
    for root in &environment.app_image_roots {
        if !exists(environment, root)? {
            continue;
        }
        for entry in environment.paths.list(root)? {
            if !basename(&entry).to_lowercase().ends_with(".appimage") {
                continue;
            }
            let Some(facts) = environment
                .paths
                .facts(&entry)?
                .filter(|facts| facts.kind == EntryKind::File)
            else {
                continue;
            };
            let mine = facts.owner_id == environment.user_id
                && is_within(environment.home.bytes(), entry.bytes());
            findings.push(build_finding(FindingInput {
                slug: slug_for_path(&entry),
                title: format!("AppImage {}", basename(&entry)),
                evidence: vec![
                    "A self-contained application file with no package manager behind it.".into(),
                    "Its settings and data live elsewhere and are not part of this finding.".into(),
                    if mine {
                        "It is yours and sits in your home directory."
                    } else {
                        "It sits outside your home directory or belongs to another user, so it is reported rather than offered."
                    }
                    .into(),
                ],
                paths: vec![entry],
                size: finding_size(
                    Some(facts.allocated_bytes),
                    SizeBasis::Stat,
                    "Blocks on disk from one stat call.",
                )?,
                active: true,
                ..FindingInput::new(ID, VERSION, FindingCategory::InstalledApp)
            }));
        }
    }
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use disktop_core::domain::findings::category_totals;
    use disktop_core::domain::paths::RawPath;

    use super::*;
    use crate::storage::fixture::{self, Tree};
    use crate::support::testing::{Home, discover, environment, is_identifier};

    struct Packages(Vec<ManagerInventory>);

    impl PackageInventoryPort for Packages {
        fn list(&self, _cancel: &CancelToken) -> Result<Vec<ManagerInventory>> {
            Ok(self.0.clone())
        }
    }

    fn manager(name: &str, packages: &[(&str, Option<Bytes>)]) -> ManagerInventory {
        ManagerInventory {
            manager: name.into(),
            capability: available("responded"),
            failed: false,
            packages: packages
                .iter()
                .map(|(name, reported_bytes)| InstalledPackage {
                    name: (*name).into(),
                    version: None,
                    reported_bytes: *reported_bytes,
                })
                .collect(),
            size_meaning: format!("{name}'s own figure."),
        }
    }

    fn silent(name: &str, status: CapabilityStatus, failed: bool) -> ManagerInventory {
        ManagerInventory {
            capability: Capability {
                status,
                explanation: format!("{name} said why."),
            },
            failed,
            ..manager(name, &[])
        }
    }

    fn run(inventories: &[ManagerInventory]) -> (Capability, DiscoveryResult) {
        run_in(inventories, &environment())
    }

    fn run_in(
        inventories: &[ManagerInventory],
        environment: &DiscoveryEnvironment,
    ) -> (Capability, DiscoveryResult) {
        discover(
            &InstalledAppsProvider::new(Arc::new(Packages(inventories.to_vec()))),
            environment,
        )
    }

    #[test]
    fn each_answering_manager_gets_one_summary_with_its_own_figure() {
        let (_, result) = run(&[
            manager("dpkg", &[("bash", Some(10)), ("coreutils", None)]),
            manager("snap", &[("core22", None)]),
            silent("pacman", CapabilityStatus::MissingTool, false),
        ]);
        assert!(result.complete && result.warnings.is_empty());
        let summary: Vec<_> = result
            .findings
            .iter()
            .map(|finding| (finding.id.as_str(), finding.size.bytes, finding.size.basis))
            .collect();
        assert_eq!(
            summary,
            [
                (
                    "apps.installed:dpkg-installed",
                    Some(10),
                    SizeBasis::ManagerReported
                ),
                ("apps.installed:snap-installed", None, SizeBasis::Unknown),
                (
                    "apps.installed:dpkg-bash",
                    Some(10),
                    SizeBasis::ManagerReported
                ),
            ]
        );
        assert_eq!(
            result.findings[0].title,
            "2 packages installed through dpkg"
        );
        assert_eq!(result.findings[0].size.explanation, "dpkg's own figure.");
        assert!(
            result
                .findings
                .iter()
                .all(|finding| finding.available_action_ids.is_empty())
        );
    }

    #[test]
    fn the_largest_packages_are_not_counted_again_in_the_total() {
        let (_, result) = run(&[manager(
            "pacman",
            &[("a", Some(100)), ("b", Some(100)), ("c", Some(100))],
        )]);
        let totals = category_totals(&result.findings);
        assert_eq!((totals[0].bytes, totals[0].nested), (300, 3));
    }

    #[test]
    fn a_manager_that_refused_or_failed_makes_the_result_incomplete() {
        for (status, failed, code) in [
            (CapabilityStatus::PermissionDenied, false, "manager-denied"),
            (CapabilityStatus::MissingTool, true, "manager-failed"),
        ] {
            let broken = silent("rpm", status, failed);
            for inventories in [
                vec![manager("dpkg", &[("bash", Some(1))]), broken.clone()],
                vec![broken],
            ] {
                let (_, result) = run(&inventories);
                assert!(!result.complete);
                assert_eq!(result.warnings.len(), 1);
                assert_eq!(result.warnings[0].code, code);
                assert!(result.warnings[0].message.starts_with("rpm "));
            }
        }
    }

    #[test]
    fn a_machine_with_no_package_manager_says_so() {
        let (capability, result) = run(&[silent("rpm", CapabilityStatus::MissingTool, false)]);
        assert_eq!(capability.status, CapabilityStatus::MissingTool);
        assert!(result.findings.is_empty());
    }

    #[test]
    fn only_the_five_largest_packages_are_listed_and_hostile_names_are_safe() {
        let names: Vec<String> = (0..40).map(|index| format!("p\u{1b}[31m{index}")).collect();
        let packages: Vec<(&str, Option<Bytes>)> = names
            .iter()
            .zip(1..)
            .map(|(name, bytes)| (name.as_str(), Some(bytes)))
            .collect();
        let (_, result) = run(&[manager("dpkg", &packages)]);
        assert_eq!(result.findings.len(), 6);
        assert_eq!(result.findings[1].title, "p\u{241b}[31m39 (dpkg)");
        assert!(result.findings.iter().all(|finding| {
            is_identifier(&finding.id) && !finding.title.contains(char::is_control)
        }));
    }

    #[test]
    fn an_application_directory_that_cannot_be_listed_is_not_an_empty_one() {
        let environment = DiscoveryEnvironment {
            app_image_roots: vec![RawPath::from_utf8("/apps")],
            ..fixture::environment(Tree::default().dir("/apps").deny("/apps"))
        };
        let provider = InstalledAppsProvider::new(Arc::new(Packages(vec![manager("dpkg", &[])])));
        assert!(
            provider
                .discover(&environment, &CancelToken::new())
                .is_err()
        );
    }

    #[test]
    fn an_appimage_is_sized_by_stat_and_named_as_mine_only_in_my_home() {
        let (home, outside) = (Home::new(), Home::new());
        for root in [&home, &outside] {
            root.file("Tool.AppImage", vec![b'a'; 8192])
                .directory("Folder.AppImage")
                .file("notes.txt", "n");
        }
        let environment = DiscoveryEnvironment {
            app_image_roots: vec![home.raw(""), outside.raw(""), home.raw("missing")],
            ..home.environment()
        };
        let (_, result) = run_in(&[manager("dpkg", &[])], &environment);
        assert_eq!(result.findings.len(), 2);
        for (finding, evidence) in result
            .findings
            .iter()
            .zip(["It is yours", "It sits outside"])
        {
            assert_eq!(finding.title, "AppImage Tool.AppImage");
            assert_eq!(finding.size.basis, SizeBasis::Stat);
            assert!(finding.size.bytes >= Some(8192));
            assert!(finding.available_action_ids.is_empty());
            assert!(finding.evidence[2].starts_with(evidence));
        }
    }
}
