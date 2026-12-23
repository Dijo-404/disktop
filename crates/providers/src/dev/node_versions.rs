use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::{Finding, FindingCategory, FindingConfidence};
use disktop_core::domain::models::Capability;
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{
    FindingInput, basename, build_finding, child_directories, existing_paths, exists, join_path,
    roots_capability, slug_for_path, under_home,
};

const ID: &str = "dev.node-versions";
const VERSION: u32 = 1;
const ALIAS_BYTES: usize = 256;

struct Manager {
    name: &'static str,
    versions: &'static [&'static str],
    alias_directory: Option<&'static [&'static str]>,
}

const MANAGERS: [Manager; 5] = [
    Manager {
        name: "nvm",
        versions: &[".nvm", "versions", "node"],
        alias_directory: Some(&[".nvm", "alias"]),
    },
    Manager {
        name: "fnm",
        versions: &[".local", "share", "fnm", "node-versions"],
        alias_directory: None,
    },
    Manager {
        name: "fnm",
        versions: &[".fnm", "node-versions"],
        alias_directory: None,
    },
    Manager {
        name: "Volta",
        versions: &[".volta", "tools", "image", "node"],
        alias_directory: None,
    },
    Manager {
        name: "asdf",
        versions: &[".asdf", "installs", "nodejs"],
        alias_directory: None,
    },
];

#[derive(Clone, Copy, PartialEq)]
enum ActiveState {
    Default,
    NotDefault,
    Unresolved,
    NoDefaultRecorded,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NodeVersionsProvider;

impl NodeVersionsProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for NodeVersionsProvider {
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
        let roots = MANAGERS
            .iter()
            .map(|manager| under_home(environment, manager.versions))
            .collect();
        Ok(roots_capability(
            existing_paths(environment, roots)?.len(),
            "Node version managers",
        ))
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let mut findings = Vec::new();
        for manager in &MANAGERS {
            let root = under_home(environment, manager.versions);
            if !exists(environment, &root)? {
                continue;
            }
            let versions = child_directories(environment, &root)?;
            let names: Vec<String> = versions.iter().map(basename).collect();
            let selected = match manager.alias_directory {
                Some(directory) => {
                    resolve_default(environment, &under_home(environment, directory), &names)?
                }
                None => None,
            };
            for (path, name) in versions.into_iter().zip(&names) {
                let state = match &selected {
                    _ if manager.alias_directory.is_none() => ActiveState::NoDefaultRecorded,
                    None => ActiveState::Unresolved,
                    Some(selected) if selected == name => ActiveState::Default,
                    Some(_) => ActiveState::NotDefault,
                };
                findings.push(version_finding(path, manager.name, name, state));
            }
        }
        Ok(DiscoveryResult {
            findings,
            warnings: vec![],
            complete: true,
        })
    }
}

fn version_finding(path: RawPath, manager: &str, name: &str, state: ActiveState) -> Finding {
    let known = state == ActiveState::NotDefault;
    let evidence = match state {
        ActiveState::Default => format!(
            "{manager}'s default alias points at it, so removing it would leave this shell without node."
        ),
        ActiveState::NotDefault => format!("{manager}'s default alias names another version."),
        ActiveState::Unresolved => format!(
            "{manager}'s default could not be established, so whether this is the version in use is unknown."
        ),
        ActiveState::NoDefaultRecorded => format!(
            "{manager} records no default, so whether this is the version in use is unknown."
        ),
    };
    build_finding(FindingInput {
        slug: slug_for_path(&path),
        title: format!("Node {name} installed by {manager}"),
        evidence: vec![
            "A complete runtime, with whatever global packages were installed into it.".into(),
            evidence,
        ],
        paths: vec![path],
        confidence: if known {
            FindingConfidence::Observed
        } else {
            FindingConfidence::Uncertain
        },
        active: !known,
        actions: vec![ActionOperation::Trash],
        regeneration_cost: Some(
            "Reinstalled by the version manager, with its global packages installed again by hand."
                .into(),
        ),
        ..FindingInput::new(ID, VERSION, FindingCategory::DevEnvironment)
    })
}

fn resolve_default(
    environment: &DiscoveryEnvironment,
    aliases: &RawPath,
    names: &[String],
) -> Result<Option<String>> {
    let mut alias = String::from("default");
    for _ in 0..4 {
        if alias.is_empty() || alias.contains("..") || alias.starts_with('/') {
            return Ok(None);
        }
        let Some(text) = environment
            .paths
            .read_text(&join_path(aliases, &[&alias]), ALIAS_BYTES)?
        else {
            return Ok(None);
        };
        alias = text.trim().lines().next().unwrap_or_default().trim().into();
        if let Some(matched) = match_version(&alias, names) {
            return Ok(Some(matched));
        }
    }
    Ok(None)
}

fn match_version(value: &str, names: &[String]) -> Option<String> {
    if names.iter().any(|name| name == value) {
        return Some(value.into());
    }
    let digits = value.strip_prefix('v').unwrap_or(value);
    let numeric = digits
        .split('.')
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
    if !numeric {
        return None;
    }
    let exact = format!("v{digits}");
    let prefix = format!("{exact}.");
    let mut matches = names
        .iter()
        .filter(|name| **name == exact || name.starts_with(&prefix));
    let matched = matches.next()?;
    matches.next().is_none().then(|| matched.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{Tree, at, discover, displays, environment, status};
    use disktop_core::domain::models::CapabilityStatus;

    const OLD: &str = "/h/.nvm/versions/node/v22.9.0";
    const CURRENT: &str = "/h/.nvm/versions/node/v24.8.0";
    const FNM: &str = "/h/.local/share/fnm/node-versions/v20.11.0";

    fn installed() -> Tree {
        Tree::default()
            .dir(OLD)
            .dir(CURRENT)
            .dir("/h/.nvm/alias")
            .dir(&format!("{FNM}/installation"))
    }

    fn idle(tree: Tree) -> Vec<String> {
        let mut found = discover(&NodeVersionsProvider, &environment(tree)).findings;
        assert_eq!(found.len(), 3);
        for finding in found.iter().filter(|finding| finding.active) {
            assert!(finding.available_action_ids.is_empty(), "{}", finding.title);
        }
        assert!(at(&found, FNM).active);
        found.retain(|finding| !finding.active);
        displays(&found)
    }

    #[test]
    fn only_a_version_known_not_to_be_the_default_is_idle() {
        let alias = "/h/.nvm/alias/default";
        for (text, expected) in [
            ("v24.8.0\n", vec![OLD]),
            ("24\n", vec![OLD]),
            ("24.8.0", vec![OLD]),
            ("22", vec![CURRENT]),
            ("lts/iron\n", vec![]),
            ("lts/current\n", vec![OLD]),
            ("../../secret", vec![]),
            ("default", vec![]),
            ("", vec![]),
        ] {
            let tree = installed()
                .file(alias, text)
                .file("/h/.nvm/alias/lts/current", "v24.8.0\n");
            assert_eq!(idle(tree), expected, "{text:?}");
        }
    }

    #[test]
    fn an_absent_alias_calls_no_version_idle_and_says_why() {
        assert!(idle(installed()).is_empty());
        let found = discover(&NodeVersionsProvider, &environment(installed())).findings;
        assert!(at(&found, CURRENT).evidence[1].contains("could not be established"));
        assert!(at(&found, FNM).evidence[1].contains("records no default"));
    }

    #[test]
    fn a_partial_number_matching_two_versions_is_unresolved() {
        let tree = installed()
            .dir("/h/.nvm/versions/node/v24.9.0")
            .file("/h/.nvm/alias/default", "24");
        let found = discover(&NodeVersionsProvider, &environment(tree)).findings;
        assert!(found.iter().all(|finding| finding.active));
    }

    #[test]
    fn no_manager_is_a_missing_tool() {
        assert_eq!(
            status(&NodeVersionsProvider, &environment(Tree::default())),
            CapabilityStatus::MissingTool
        );
    }
}
