use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::{Finding, FindingCategory, FindingConfidence};
use disktop_core::domain::models::Capability;
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{
    FindingInput, available, basename, build_finding, child_directories, exists, join_path,
    missing_tool, parent_of, slug_for_path, under_home,
};

const ID: &str = "storage.wine";
const VERSION: u32 = 1;
const MARKER: &str = "system.reg";

const SINGLE_PREFIXES: [&str; 3] = [".wine", ".wine32", ".wine64"];
const PREFIX_COLLECTIONS: [&[&str]; 4] = [
    &[".local", "share", "wineprefixes"],
    &[".local", "share", "lutris", "prefixes"],
    &[".local", "share", "bottles", "bottles"],
    &[".PlayOnLinux", "wineprefix"],
];

#[derive(Clone, Copy, Debug, Default)]
pub struct WineProvider;

impl WineProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for WineProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::GameData]
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        let found = prefixes(environment)?.len();
        Ok(if found > 0 {
            available(format!("{found} Wine prefixes exist."))
        } else {
            missing_tool("No Wine prefix exists under this home directory.")
        })
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        Ok(DiscoveryResult {
            findings: prefixes(environment)?
                .into_iter()
                .map(prefix_finding)
                .collect(),
            warnings: vec![],
            complete: true,
        })
    }
}

fn prefix_finding(prefix: RawPath) -> Finding {
    build_finding(FindingInput {
        slug: slug_for_path(&prefix),
        title: format!(
            "Wine prefix {} in {}",
            basename(&prefix),
            basename(&parent_of(&prefix))
        ),
        evidence: vec![
            format!(
                "A {MARKER} file proves this is a Wine prefix: a whole Windows installation with its own registry."
            ),
            "Whatever was installed into it, and whatever it saved, is inside.".into(),
        ],
        paths: vec![prefix],
        confidence: FindingConfidence::Uncertain,
        actions: vec![ActionOperation::Trash],
        regeneration_cost: Some("Rebuilt only by running the original installer again.".into()),
        ..FindingInput::new(ID, VERSION, FindingCategory::GameData)
    })
}

fn prefixes(environment: &DiscoveryEnvironment) -> Result<Vec<RawPath>> {
    let mut candidates: Vec<RawPath> = SINGLE_PREFIXES
        .iter()
        .map(|name| under_home(environment, &[name]))
        .collect();
    for segments in PREFIX_COLLECTIONS {
        candidates.extend(child_directories(
            environment,
            &under_home(environment, segments),
        )?);
    }
    let mut found = Vec::new();
    for candidate in candidates {
        if exists(environment, &join_path(&candidate, &[MARKER]))? {
            found.push(candidate);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{Tree, discover, displays, environment, status};
    use disktop_core::domain::models::CapabilityStatus;

    #[test]
    fn a_prefix_is_found_by_its_registry_file() {
        let tree = Tree::default()
            .file("/h/.wine/system.reg", "")
            .dir("/h/.wine64/drive_c")
            .file("/h/.local/share/bottles/bottles/office/system.reg", "")
            .dir("/h/.local/share/bottles/bottles/empty");
        let found = discover(&WineProvider, &environment(tree)).findings;
        assert_eq!(
            displays(&found),
            ["/h/.wine", "/h/.local/share/bottles/bottles/office"]
        );
        assert!(found[0].evidence[0].contains(MARKER));
        assert_eq!(found[1].title, "Wine prefix office in bottles");
        assert_eq!(
            status(&WineProvider, &environment(Tree::default())),
            CapabilityStatus::MissingTool
        );
    }
}
