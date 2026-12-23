use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::FindingCategory;
use disktop_core::domain::models::Capability;
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{
    FindingInput, available, build_finding, existing_paths, missing_tool, slug_for_path, under_home,
};

const ID: &str = "diagnostic.crash";
const VERSION: u32 = 1;

const SYSTEM_ROOTS: [&str; 3] = ["/var/crash", "/var/lib/systemd/coredump", "/var/spool/abrt"];
const USER_ROOTS: [&[&str]; 2] = [&[".cache", "abrt"], &[".local", "share", "crash"]];

#[derive(Clone, Copy, Debug, Default)]
pub struct CrashProvider;

impl CrashProvider {
    pub fn new() -> Self {
        Self
    }
}

fn present_roots(environment: &DiscoveryEnvironment) -> Result<Vec<RawPath>> {
    let user_roots = USER_ROOTS
        .iter()
        .map(|segments| under_home(environment, segments));
    existing_paths(
        environment,
        SYSTEM_ROOTS
            .map(RawPath::from_utf8)
            .into_iter()
            .chain(user_roots)
            .collect(),
    )
}

impl FindingProvider for CrashProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::CrashDump]
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        let present = present_roots(environment)?.len();
        Ok(if present > 0 {
            available(format!("{present} crash directories exist."))
        } else {
            missing_tool("No crash or core dump directory exists on this machine.")
        })
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let mut findings = Vec::new();
        for root in present_roots(environment)? {
            let owned = environment
                .paths
                .facts(&root)?
                .is_some_and(|facts| facts.owner_id == environment.user_id);
            findings.push(build_finding(FindingInput {
                slug: slug_for_path(&root),
                title: format!("Crash dumps in {}", root.display()),
                evidence: vec![
                    "A core file is a copy of a process's memory, so these can hold documents, keys, or session tokens.".into(),
                    if owned {
                        "This directory belongs to you, so it can go through the ordinary reviewed Trash action."
                    } else {
                        "This directory belongs to the system crash reporter. Disktop offers its own tmpfiles.d age policy for it as managers:tmpfiles.clean-crash."
                    }
                    .into(),
                ],
                paths: vec![root],
                actions: if owned {
                    vec![ActionOperation::Trash]
                } else {
                    vec![]
                },
                regeneration_cost: Some(
                    "Crash dumps are only useful to whoever is debugging the crash that produced them.".into(),
                ),
                ..FindingInput::new(ID, VERSION, FindingCategory::CrashDump)
            }));
        }
        Ok(DiscoveryResult {
            findings,
            warnings: vec![],
            complete: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{Tree, at, discover, environment, status};
    use disktop_core::domain::models::CapabilityStatus;

    #[test]
    fn a_user_owned_crash_directory_may_go_to_trash_and_a_system_one_may_not() {
        let environment_with_both = environment(
            Tree::default()
                .dir("/var/crash")
                .edit("/var/crash", |facts| facts.owner_id = 0)
                .dir("/h/.cache/abrt"),
        );
        let found = discover(&CrashProvider, &environment_with_both).findings;
        assert_eq!(found.len(), 2);
        let owned = at(&found, "/h/.cache/abrt");
        assert_eq!(owned.available_action_ids, [ActionOperation::Trash]);
        assert!(owned.evidence[0].contains("memory"));
        assert!(at(&found, "/var/crash").available_action_ids.is_empty());
        assert_eq!(
            status(&CrashProvider, &environment(Tree::default())),
            CapabilityStatus::MissingTool
        );
    }
}
