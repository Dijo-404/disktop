use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::FindingCategory;
use disktop_core::domain::models::Capability;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{FindingInput, build_finding, exists, roots_capability, under_home};

#[derive(Clone, Copy)]
pub struct CacheRoot {
    pub slug: &'static str,
    pub path: &'static str,
    pub title: &'static str,
    pub evidence: &'static str,
    pub regeneration_cost: &'static str,
    pub active: bool,
    pub actions: &'static [ActionOperation],
}

pub const CACHE: CacheRoot = CacheRoot {
    slug: "",
    path: "",
    title: "",
    evidence: "",
    regeneration_cost: "",
    active: false,
    actions: &[ActionOperation::Trash],
};

pub struct RootsProvider {
    pub id: &'static str,
    pub version: u32,
    pub categories: &'static [FindingCategory; 1],
    pub what: &'static str,
    pub roots: &'static [CacheRoot],
}

impl RootsProvider {
    fn present(&self, environment: &DiscoveryEnvironment) -> Result<Vec<&'static CacheRoot>> {
        let mut present = Vec::new();
        for root in self.roots {
            if exists(environment, &under_home(environment, &[root.path]))? {
                present.push(root);
            }
        }
        Ok(present)
    }
}

impl FindingProvider for RootsProvider {
    fn id(&self) -> &str {
        self.id
    }

    fn version(&self) -> u32 {
        self.version
    }

    fn categories(&self) -> &[FindingCategory] {
        self.categories
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        Ok(roots_capability(
            self.present(environment)?.len(),
            self.what,
        ))
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let [category] = *self.categories;
        let findings = self
            .present(environment)?
            .into_iter()
            .map(|root| {
                build_finding(FindingInput {
                    slug: root.slug.into(),
                    title: root.title.into(),
                    evidence: vec![root.evidence.into()],
                    paths: vec![under_home(environment, &[root.path])],
                    actions: root.actions.to_vec(),
                    regeneration_cost: Some(root.regeneration_cost.into()),
                    active: root.active,
                    ..FindingInput::new(self.id, self.version, category)
                })
            })
            .collect();
        Ok(DiscoveryResult {
            findings,
            warnings: vec![],
            complete: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use disktop_core::domain::findings::{Finding, SizeBasis};
    use disktop_core::domain::models::CapabilityStatus;

    use super::super::ai::create_ai_cache_provider;
    use super::super::ide::create_ide_cache_provider;
    use super::super::language::create_language_cache_provider;
    use super::*;
    use crate::support::testing::{Home, discover, displays, environment, is_identifier};

    fn providers() -> [Box<dyn FindingProvider>; 3] {
        [
            Box::new(create_language_cache_provider()),
            Box::new(create_ai_cache_provider()),
            Box::new(create_ide_cache_provider()),
        ]
    }

    #[test]
    fn a_root_that_exists_becomes_exactly_one_finding() {
        let roots = [
            (".npm/_cacache", false),
            (".cache/yarn", false),
            (".cache/pip", false),
            (".cargo/registry", false),
            (".cache/go-build", false),
            (".gradle/caches", false),
            (".cache/huggingface", true),
            (".ollama/models", true),
            (".cache/JetBrains", false),
            (".config/Code/Cache", false),
            (".vscode/extensions", true),
            ("Android/Sdk", true),
            (".android/avd", true),
        ];
        let home = Home::new();
        for (root, _) in roots {
            home.directory(root);
        }
        let mut findings: Vec<Finding> = Vec::new();
        for provider in providers() {
            let (_, result) = discover(&*provider, &home.environment());
            assert!(result.complete && result.warnings.is_empty());
            findings.extend(result.findings);
        }

        assert_eq!(displays(&findings).len(), roots.len());
        for (root, active) in roots {
            let path = home.raw(root);
            let finding = findings
                .iter()
                .find(|finding| finding.paths == [path.clone()])
                .unwrap_or_else(|| panic!("{root}"));
            assert_eq!(finding.active, active, "{root}");
            let expected: &[ActionOperation] = match root {
                ".ollama/models" => &[ActionOperation::Manager],
                _ if active => &[],
                _ => &[ActionOperation::Trash],
            };
            assert_eq!(finding.available_action_ids, expected, "{root}");
            assert_eq!(finding.size.basis, SizeBasis::Unknown);
            assert!(!finding.regeneration_cost.as_ref().unwrap().is_empty());
            assert!(is_identifier(&finding.id));
        }
        let ids: HashSet<&str> = findings.iter().map(|finding| finding.id.as_str()).collect();
        assert_eq!(ids.len(), findings.len());
        assert!(ids.contains("cache.language:npm"));
    }

    #[test]
    fn a_home_with_none_of_the_roots_is_an_absent_feature() {
        for provider in providers() {
            let (capability, result) = discover(&*provider, &environment());
            assert_eq!(capability.status, CapabilityStatus::MissingTool);
            assert!(result.findings.is_empty());
        }
    }
}
