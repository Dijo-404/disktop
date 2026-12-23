use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::FindingCategory;
use disktop_core::domain::models::Capability;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{
    FindingInput, available, basename, build_finding, child_directories, exists, roots_capability,
    slug_for_path, under_home,
};

const ID: &str = "dev.rustup";
const VERSION: u32 = 1;
const SETTINGS_BYTES: usize = 8192;

#[derive(Clone, Copy, Debug, Default)]
pub struct RustupProvider;

impl RustupProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for RustupProvider {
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
        Ok(
            if exists(environment, &under_home(environment, &[".rustup"]))? {
                available("A rustup directory exists.")
            } else {
                roots_capability(0, "rustup installations")
            },
        )
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let settings_file = under_home(environment, &[".rustup", "settings.toml"]);
        let settings = environment
            .paths
            .read_text(&settings_file, SETTINGS_BYTES)?;
        let unknown = settings.is_none() && exists(environment, &settings_file)?;
        let settings = settings.unwrap_or_default();
        let selected = default_toolchain(&settings);
        let mut findings = Vec::new();

        for toolchain in child_directories(
            environment,
            &under_home(environment, &[".rustup", "toolchains"]),
        )? {
            let name = basename(&toolchain);
            let active = unknown || selected == Some(&name);
            findings.push(build_finding(FindingInput {
                slug: slug_for_path(&toolchain),
                title: format!("Rust toolchain {name}"),
                evidence: vec![
                    "A toolchain carries its own standard library and every component added to it."
                        .into(),
                    if unknown {
                        "settings.toml could not be read, so whether it is the default is unknown."
                    } else if active {
                        "settings.toml names it as the default, so cargo would stop working without it."
                    } else {
                        "settings.toml does not name it as the default."
                    }
                    .into(),
                ],
                paths: vec![toolchain],
                active,
                actions: if active {
                    vec![]
                } else {
                    vec![ActionOperation::Manager]
                },
                regeneration_cost: Some(
                    "rustup toolchain install downloads it again, with its components.".into(),
                ),
                ..FindingInput::new(ID, VERSION, FindingCategory::DevEnvironment)
            }));
        }

        for (name, title, note) in [
            (
                "downloads",
                "rustup download cache",
                "Installer archives kept after a toolchain was unpacked.",
            ),
            (
                "tmp",
                "rustup temporary directory",
                "Working files left behind by an install.",
            ),
        ] {
            let path = under_home(environment, &[".rustup", name]);
            if exists(environment, &path)? {
                findings.push(build_finding(FindingInput {
                    slug: slug_for_path(&path),
                    title: title.into(),
                    evidence: vec![note.into()],
                    paths: vec![path],
                    actions: vec![ActionOperation::Trash],
                    regeneration_cost: Some("Re-downloaded on the next toolchain install.".into()),
                    ..FindingInput::new(ID, VERSION, FindingCategory::DevEnvironment)
                }));
            }
        }

        Ok(DiscoveryResult {
            findings,
            warnings: vec![],
            complete: true,
        })
    }
}

fn default_toolchain(settings: &str) -> Option<&str> {
    settings.lines().find_map(|line| {
        line.trim()
            .strip_prefix("default_toolchain")?
            .trim_start()
            .strip_prefix('=')?
            .trim_start()
            .strip_prefix('"')?
            .strip_suffix('"')
            .filter(|name| !name.is_empty() && !name.contains('"'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{Tree, assert_printable, at, discover, environment, status};
    use disktop_core::domain::models::CapabilityStatus;

    #[test]
    fn the_default_toolchain_is_in_use_and_leftovers_are_reported() {
        let stable = "/h/.rustup/toolchains/stable-x86_64-unknown-linux-gnu";
        let nightly = "/h/.rustup/toolchains/nightly-x86_64-unknown-linux-gnu";
        let tree = Tree::default()
            .dir(stable)
            .dir(nightly)
            .dir("/h/.rustup/downloads")
            .file(
                "/h/.rustup/settings.toml",
                "version = \"12\"\ndefault_toolchain = \"stable-x86_64-unknown-linux-gnu\"\n",
            );
        let found = discover(&RustupProvider, &environment(tree)).findings;
        assert_eq!(found.len(), 3);
        assert!(at(&found, stable).active);
        for (path, actions) in [
            (stable, vec![]),
            (nightly, vec![ActionOperation::Manager]),
            ("/h/.rustup/downloads", vec![ActionOperation::Trash]),
        ] {
            assert_eq!(at(&found, path).available_action_ids, actions, "{path}");
        }
        assert_printable(&found);
    }

    #[test]
    fn only_one_quoted_value_names_the_default() {
        for (settings, expected) in [
            ("  default_toolchain=\"beta\"  ", Some("beta")),
            ("default_toolchain = beta", None),
            ("default_toolchain = \"\"", None),
            ("default_toolchain_old = \"beta\"", None),
            ("default_toolchain = \"a\" \"b\"", None),
            ("", None),
        ] {
            assert_eq!(default_toolchain(settings), expected, "{settings}");
        }
        assert_eq!(
            status(&RustupProvider, &environment(Tree::default())),
            CapabilityStatus::MissingTool
        );
    }
}
