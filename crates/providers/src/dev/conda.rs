use std::collections::BTreeSet;

use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::{Finding, FindingCategory};
use disktop_core::domain::models::Capability;
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{
    FindingInput, absolute_path, basename, build_finding, child_directories, existing_paths,
    exists, join_path, roots_capability, slug_for_path, under_home,
};

const ID: &str = "dev.conda";
const VERSION: u32 = 1;
const ACTIVE_PREFIX: &str = "CONDA_PREFIX";

#[derive(Clone, Copy, Debug, Default)]
pub struct CondaProvider;

impl CondaProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for CondaProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::DevEnvironment]
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        Ok(roots_capability(
            installations(environment)?.len(),
            "conda installations",
        ))
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let active_prefix = environment.variables.get(ACTIVE_PREFIX).map(String::as_str);
        let mut findings = Vec::new();

        for prefix in installations(environment)? {
            let packages = join_path(&prefix, &["pkgs"]);
            if exists(environment, &packages)? {
                findings.push(build_finding(FindingInput {
                    slug: slug_for_path(&packages),
                    title: format!("conda package cache in {}", basename(&prefix)),
                    evidence: vec![
                        "Downloaded and unpacked packages conda keeps so a later environment can be built without the network.".into(),
                        "conda clean --packages removes it through conda itself.".into(),
                    ],
                    paths: vec![packages],
                    actions: vec![ActionOperation::Manager],
                    regeneration_cost: Some(
                        "Re-downloaded the next time an environment needs one of these packages."
                            .into(),
                    ),
                    ..FindingInput::new(ID, VERSION, FindingCategory::DevEnvironment)
                }));
            }

            for candidate in child_directories(environment, &join_path(&prefix, &["envs"]))? {
                if exists(environment, &join_path(&candidate, &["conda-meta"]))? {
                    let active = active_prefix.is_some() && candidate.utf8() == active_prefix;
                    findings.push(environment_finding(candidate, &prefix, active));
                }
            }
        }

        Ok(DiscoveryResult {
            findings,
            warnings: vec![],
            complete: true,
        })
    }
}

fn environment_finding(path: RawPath, prefix: &RawPath, active: bool) -> Finding {
    build_finding(FindingInput {
        slug: slug_for_path(&path),
        title: format!("conda environment {} in {}", basename(&path), basename(prefix)),
        evidence: vec![
            "A conda-meta directory proves this is an environment rather than a directory beside one.".into(),
            if active {
                "CONDA_PREFIX points at it, so it is the environment this shell is using."
            } else {
                "Rebuilding it needs its environment file and the packages it names."
            }
            .into(),
        ],
        paths: vec![path],
        active,
        actions: vec![ActionOperation::Trash],
        regeneration_cost: Some("Recreated from an environment file, if one was kept.".into()),
        ..FindingInput::new(ID, VERSION, FindingCategory::DevEnvironment)
    })
}

fn prefix_candidates(environment: &DiscoveryEnvironment) -> Vec<RawPath> {
    let mut roots: Vec<RawPath> = [
        "miniconda3",
        "anaconda3",
        "miniforge3",
        "mambaforge",
        "micromamba",
    ]
    .iter()
    .map(|name| under_home(environment, &[name]))
    .collect();
    let active = environment.variables.get(ACTIVE_PREFIX);
    roots.extend(absolute_path(active.map(
        |active| match active.rfind("/envs/") {
            Some(marker) if marker > 0 => &active[..marker],
            _ => active,
        },
    )));
    roots
}

fn installations(environment: &DiscoveryEnvironment) -> Result<Vec<RawPath>> {
    let mut seen = BTreeSet::new();
    let mut found = Vec::new();
    for candidate in existing_paths(environment, prefix_candidates(environment))? {
        if seen.insert(candidate.clone())
            && exists(environment, &join_path(&candidate, &["conda-meta"]))?
        {
            found.push(candidate);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{
        Tree, assert_printable, at, discover, displays, environment, status,
    };
    use disktop_core::domain::findings::SizeBasis;
    use disktop_core::domain::models::CapabilityStatus;

    fn installed() -> Tree {
        Tree::default()
            .dir("/h/miniconda3/conda-meta")
            .dir("/h/miniconda3/pkgs")
            .dir("/h/miniconda3/envs/base/conda-meta")
            .dir("/h/miniconda3/envs/research/conda-meta")
            .dir("/h/miniconda3/envs/notes")
    }

    #[test]
    fn the_package_cache_and_only_proven_environments_are_reported() {
        let environment = environment(installed());
        let found = discover(&CondaProvider, &environment).findings;
        assert_eq!(
            displays(&found),
            [
                "/h/miniconda3/pkgs",
                "/h/miniconda3/envs/base",
                "/h/miniconda3/envs/research"
            ]
        );
        assert!(
            found
                .iter()
                .all(|finding| finding.size.basis == SizeBasis::Unknown)
        );
        assert_printable(&found);
        assert_eq!(found, discover(&CondaProvider, &environment).findings);
    }

    #[test]
    fn the_active_environment_is_in_use_and_locates_its_installation() {
        let mut environment = environment(installed().dir("/opt/conda/conda-meta"));
        let active = "/h/miniconda3/envs/base";
        environment
            .variables
            .insert(ACTIVE_PREFIX.into(), active.into());
        let found = discover(&CondaProvider, &environment).findings;
        assert_eq!(found.len(), 3);
        assert!(at(&found, active).active);
        assert!(at(&found, active).available_action_ids.is_empty());
        let idle = at(&found, "/h/miniconda3/envs/research");
        assert!(!idle.active);
        assert_eq!(idle.available_action_ids, [ActionOperation::Trash]);

        environment
            .variables
            .insert(ACTIVE_PREFIX.into(), "/opt/conda/envs/x".into());
        assert_eq!(installations(&environment).unwrap().len(), 2);
    }

    #[test]
    fn no_installation_is_a_missing_tool() {
        assert_eq!(
            status(&CondaProvider, &environment(Tree::default())),
            CapabilityStatus::MissingTool
        );
    }
}
