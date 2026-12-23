use std::collections::BTreeSet;

use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::{Finding, FindingCategory};
use disktop_core::domain::models::{Capability, Warning};
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{
    FindingInput, available, basename, build_finding, child_directories, existing_paths, exists,
    join_path, parent_of, roots_capability, slug_for_path, stored_scan_gap, under_home,
};

const ID: &str = "dev.python-envs";
const VERSION: u32 = 1;
const MARKER: &str = "pyvenv.cfg";

const COLLECTIONS: [&[&str]; 4] = [
    &[".virtualenvs"],
    &[".local", "share", "virtualenvs"],
    &[".cache", "pypoetry", "virtualenvs"],
    &[".cache", "pipenv", "venvs"],
];

const PROJECT_NAMES: [&str; 3] = [".venv", "venv", "env"];

#[derive(Clone, Copy, Debug, Default)]
pub struct PythonEnvsProvider;

impl PythonEnvsProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for PythonEnvsProvider {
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
        let collections = present_collections(environment)?.len();
        Ok(if collections > 0 {
            available(format!(
                "{collections} virtual environment directories exist."
            ))
        } else {
            roots_capability(1, "home directories")
        })
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let mut candidates = Vec::new();
        for collection in present_collections(environment)? {
            candidates.extend(child_directories(environment, &collection)?);
        }

        let search = environment.index.directories_named(
            &PROJECT_NAMES.map(String::from),
            environment.max_findings_per_provider,
            cancel,
        )?;
        let mut warnings = Vec::from_iter(stored_scan_gap(
            &search,
            "virtual environments inside projects",
        ));
        if search.truncated {
            warnings.push(Warning::new(
                "findings-truncated",
                "More project directories matched than this run looked at. Raise providers.max_findings_per_provider to see the rest.",
            ));
        }
        candidates.extend(search.paths);

        let mut seen = BTreeSet::new();
        let mut findings = Vec::new();
        for candidate in candidates {
            if exists(environment, &join_path(&candidate, &[MARKER]))?
                && seen.insert(candidate.clone())
            {
                findings.push(finding(candidate));
            }
        }
        Ok(DiscoveryResult {
            findings,
            complete: warnings.is_empty(),
            warnings,
        })
    }
}

fn finding(path: RawPath) -> Finding {
    build_finding(FindingInput {
        slug: slug_for_path(&path),
        title: format!(
            "Python environment {} in {}",
            basename(&path),
            basename(&parent_of(&path))
        ),
        evidence: vec![
            format!("A {MARKER} file written by the interpreter proves this is an environment."),
            "Rebuilding it needs the requirements file the project keeps, and the network.".into(),
        ],
        paths: vec![path],
        actions: vec![ActionOperation::Trash],
        regeneration_cost: Some(
            "Recreated by the project's own setup step, if its requirements are pinned.".into(),
        ),
        ..FindingInput::new(ID, VERSION, FindingCategory::DevEnvironment)
    })
}

fn present_collections(environment: &DiscoveryEnvironment) -> Result<Vec<RawPath>> {
    existing_paths(
        environment,
        COLLECTIONS
            .iter()
            .map(|segments| under_home(environment, segments))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{
        Tree, codes, discover, displays, environment, stored_scan, unfinished_scan,
    };

    #[test]
    fn an_environment_is_proven_by_its_marker_and_listed_once() {
        let mut environment = environment(
            Tree::default()
                .file("/h/.virtualenvs/api/pyvenv.cfg", "home = /usr/bin")
                .dir("/h/.virtualenvs/empty")
                .file("/h/.virtualenvs/env/pyvenv.cfg", "")
                .file("/h/p/.venv/pyvenv.cfg", "")
                .dir("/h/q/venv"),
        );
        let found = ["/h/.virtualenvs/api", "/h/.virtualenvs/env", "/h/p/.venv"];

        let result = discover(&PythonEnvsProvider, &environment);
        assert_eq!(displays(&result.findings), found[..2]);
        assert!(result.findings[0].evidence[0].contains(MARKER));
        assert!(!result.complete);
        assert_eq!(codes(&result), ["no-stored-scan"]);

        let paths = ["/h/.virtualenvs/env", "/h/p/.venv", "/h/q/venv"];
        environment.index = stored_scan(&paths, false);
        let result = discover(&PythonEnvsProvider, &environment);
        assert_eq!(displays(&result.findings), found);
        assert!(result.complete);

        environment.index = stored_scan(&paths, true);
        let result = discover(&PythonEnvsProvider, &environment);
        assert!(!result.complete);
        assert_eq!(codes(&result), ["findings-truncated"]);

        environment.index = unfinished_scan(&paths);
        let result = discover(&PythonEnvsProvider, &environment);
        assert_eq!(displays(&result.findings), found);
        assert!(!result.complete);
        assert_eq!(codes(&result), ["partial-scan"]);
    }
}
