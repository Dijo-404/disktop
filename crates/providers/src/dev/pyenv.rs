use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::FindingCategory;
use disktop_core::domain::models::Capability;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{
    FindingInput, available, basename, build_finding, child_directories, exists, roots_capability,
    slug_for_path, under_home,
};

const ID: &str = "dev.pyenv";
const VERSION: u32 = 1;
const VERSION_FILE_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Default)]
pub struct PyenvProvider;

impl PyenvProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for PyenvProvider {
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
        let root = under_home(environment, &[".pyenv", "versions"]);
        Ok(if exists(environment, &root)? {
            available("A pyenv versions directory exists.")
        } else {
            roots_capability(0, "pyenv installations")
        })
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let version_file = under_home(environment, &[".pyenv", "version"]);
        let selected = environment
            .paths
            .read_text(&version_file, VERSION_FILE_BYTES)?;
        let unknown = selected.is_none() && exists(environment, &version_file)?;
        let selected = selected.unwrap_or_default();
        let mut findings = Vec::new();

        for version in child_directories(
            environment,
            &under_home(environment, &[".pyenv", "versions"]),
        )? {
            let name = basename(&version);
            let active = unknown || is_selected(&selected, &name);
            findings.push(build_finding(FindingInput {
                slug: slug_for_path(&version),
                title: format!("Python {name} built by pyenv"),
                evidence: vec![
                    "A compiled interpreter, not a cache: rebuilding it is a full compile.".into(),
                    if unknown {
                        "~/.pyenv/version could not be read, so whether it is the global default is unknown."
                    } else if active {
                        "~/.pyenv/version names it, so it is the global default."
                    } else {
                        "Nothing in pyenv's configuration names it as the default."
                    }
                    .into(),
                ],
                paths: vec![version],
                active,
                actions: vec![ActionOperation::Trash],
                regeneration_cost: Some(
                    "pyenv install rebuilds it, which takes minutes and the build dependencies."
                        .into(),
                ),
                ..FindingInput::new(ID, VERSION, FindingCategory::DevEnvironment)
            }));
        }

        let cache = under_home(environment, &[".pyenv", "cache"]);
        if exists(environment, &cache)? {
            findings.push(build_finding(FindingInput {
                slug: slug_for_path(&cache),
                title: "pyenv source cache".into(),
                evidence: vec![
                    "Downloaded interpreter sources kept so a reinstall skips the download.".into(),
                ],
                paths: vec![cache],
                actions: vec![ActionOperation::Trash],
                regeneration_cost: Some("Re-downloaded on the next install.".into()),
                ..FindingInput::new(ID, VERSION, FindingCategory::DevEnvironment)
            }));
        }

        Ok(DiscoveryResult {
            findings,
            warnings: vec![],
            complete: true,
        })
    }
}

fn is_selected(version_file: &str, name: &str) -> bool {
    version_file
        .lines()
        .flat_map(|line| {
            line.split('#')
                .next()
                .unwrap_or_default()
                .split_whitespace()
        })
        .map(|entry| entry.strip_prefix("python-").unwrap_or(entry))
        .map(|entry| entry.split('/').next().unwrap_or_default())
        .any(|entry| {
            !entry.is_empty()
                && name
                    .strip_prefix(entry)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '-']))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{Tree, at, discover, environment, status};
    use disktop_core::domain::models::CapabilityStatus;

    #[test]
    fn every_version_the_global_file_names_is_in_use() {
        for (text, active) in [
            ("3.13.1\n", vec!["3.13.1"]),
            ("system\n3.11.4\n3.13.1\n", vec!["3.11.4", "3.13.1"]),
            ("system 3.11.4 3.13.1", vec!["3.11.4", "3.13.1"]),
            ("# 3.11.4\n3.1 3.13 # 3.11.4\n", vec!["3.13.1"]),
            ("3.11.4/envs/api", vec!["3.11.4"]),
            ("python-3.11.4", vec!["3.11.4"]),
            ("", vec![]),
        ] {
            let tree = Tree::default()
                .dir("/h/.pyenv/versions/3.11.4")
                .dir("/h/.pyenv/versions/3.13.1")
                .file("/h/.pyenv/version", text);
            let found = discover(&PyenvProvider, &environment(tree)).findings;
            assert_eq!(found.len(), 2);
            for name in ["3.11.4", "3.13.1"] {
                let finding = at(&found, &format!("/h/.pyenv/versions/{name}"));
                assert_eq!(finding.active, active.contains(&name), "{text:?} {name}");
                assert_eq!(finding.available_action_ids.is_empty(), finding.active);
            }
        }
    }

    #[test]
    fn the_source_cache_is_reported_and_no_pyenv_is_a_missing_tool() {
        let tree = Tree::default().dir("/h/.pyenv/cache");
        let found = discover(&PyenvProvider, &environment(tree)).findings;
        assert_eq!(
            at(&found, "/h/.pyenv/cache").available_action_ids,
            [ActionOperation::Trash]
        );
        assert_eq!(
            status(&PyenvProvider, &environment(Tree::default())),
            CapabilityStatus::MissingTool
        );
    }
}
