use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::{Finding, FindingCategory, FindingConfidence};
use disktop_core::domain::models::{Capability, Warning};
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{
    FindingInput, available, basename, build_finding, exists, join_path, parent_of, slug_for_path,
    stored_scan_gap,
};

const ID: &str = "dev.project-artifacts";
const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Default)]
pub struct ProjectArtifactsProvider;

impl ProjectArtifactsProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for ProjectArtifactsProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::ProjectArtifact]
    }

    fn probe(
        &self,
        _environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        Ok(available(
            "Build output is read from the stored scan index.",
        ))
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let search = environment.index.directories_named(
            &environment.artifact_directories,
            environment.max_findings_per_provider,
            cancel,
        )?;
        let mut warnings = Vec::from_iter(stored_scan_gap(&search, "build output inside projects"));
        if search.truncated {
            warnings.push(Warning::new(
                "findings-truncated",
                "More build directories matched than this run lists. Raise providers.max_findings_per_provider to see the rest.",
            ));
        }
        Ok(DiscoveryResult {
            findings: search
                .paths
                .into_iter()
                .map(|path| artifact_finding(environment, path))
                .collect::<Result<_>>()?,
            complete: warnings.is_empty(),
            warnings,
        })
    }
}

fn rule(name: &str) -> (Option<&'static str>, &'static str) {
    match name {
        "node_modules" => (
            Some("package.json"),
            "Reinstalled by npm, yarn, or pnpm, which needs the network.",
        ),
        "target" => (
            Some("Cargo.toml"),
            "Rebuilt by cargo, which recompiles every dependency.",
        ),
        "__pycache__" => (
            None,
            "Rewritten by the interpreter the next time the module is imported.",
        ),
        ".next" | ".nuxt" => (Some("package.json"), "Rebuilt by the next build step."),
        _ => (None, "Rebuilt by whatever produced it."),
    }
}

fn artifact_finding(environment: &DiscoveryEnvironment, path: RawPath) -> Result<Finding> {
    let name = basename(&path);
    let project = parent_of(&path);
    let (sibling, rebuild) = rule(&name);
    let mut confidence = FindingConfidence::Likely;
    let mut evidence = vec![format!("{name} under {}.", project.display())];
    if let Some(sibling) = sibling {
        evidence.push(if exists(environment, &join_path(&project, &[sibling]))? {
            format!("A {sibling} beside it shows what builds it.")
        } else {
            confidence = FindingConfidence::Uncertain;
            format!("No {sibling} was found beside it, so the name is the only evidence that this is build output.")
        });
    }
    Ok(build_finding(FindingInput {
        slug: slug_for_path(&path),
        title: format!("{name} in {}", basename(&project)),
        evidence,
        paths: vec![path],
        confidence,
        actions: vec![ActionOperation::Trash],
        regeneration_cost: Some(rebuild.into()),
        ..FindingInput::new(ID, VERSION, FindingCategory::ProjectArtifact)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{
        Tree, at, codes, discover, environment, stored_scan, unfinished_scan,
    };

    fn projects() -> DiscoveryEnvironment {
        environment(
            Tree::default()
                .file("/h/api/package.json", "{}")
                .file("/h/api/Cargo.toml", ""),
        )
    }

    #[test]
    fn the_file_beside_a_directory_decides_confidence() {
        let mut environment = projects();
        environment.index = stored_scan(
            &[
                "/h/api/node_modules",
                "/h/api/target",
                "/h/api/__pycache__",
                "/h/docs/target",
            ],
            false,
        );
        let result = discover(&ProjectArtifactsProvider, &environment);
        assert!(result.complete);
        for (path, confidence) in [
            ("/h/api/node_modules", FindingConfidence::Likely),
            ("/h/api/target", FindingConfidence::Likely),
            ("/h/api/__pycache__", FindingConfidence::Likely),
            ("/h/docs/target", FindingConfidence::Uncertain),
        ] {
            assert_eq!(at(&result.findings, path).confidence, confidence, "{path}");
        }
    }

    #[test]
    fn an_absent_truncated_or_partial_search_is_incomplete() {
        let mut environment = projects();
        let result = discover(&ProjectArtifactsProvider, &environment);
        assert!(result.findings.is_empty() && !result.complete);
        assert!(
            result.warnings[0]
                .message
                .contains("Scan your home directory")
        );

        environment.index = stored_scan(&["/h/api/node_modules"], true);
        let result = discover(&ProjectArtifactsProvider, &environment);
        assert_eq!(result.findings.len(), 1);
        assert!(!result.complete);
        assert_eq!(codes(&result), ["findings-truncated"]);

        environment.index = unfinished_scan(&["/h/api/node_modules"]);
        let result = discover(&ProjectArtifactsProvider, &environment);
        assert_eq!(result.findings.len(), 1);
        assert!(!result.complete);
        assert_eq!(codes(&result), ["partial-scan"]);
    }
}
