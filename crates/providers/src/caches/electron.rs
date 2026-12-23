use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::{Finding, FindingCategory};
use disktop_core::domain::models::Capability;
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{
    FindingInput, available, basename, build_finding, child_directories, exists, join_path,
    missing_tool, slug_for_path, under_home,
};

const ID: &str = "cache.electron";
const VERSION: u32 = 1;

const CACHE_NAMES: [&str; 5] = [
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "ShaderCache",
];
const APPLICATION_ROOTS: [&str; 3] = [".config", ".local/share", ".var/app"];

#[derive(Clone, Copy, Debug, Default)]
pub struct ElectronCacheProvider;

impl ElectronCacheProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for ElectronCacheProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::AppCache]
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        for root in APPLICATION_ROOTS {
            if exists(environment, &under_home(environment, &[root]))? {
                return Ok(available("Application data directories exist."));
            }
        }
        Ok(missing_tool(
            "No application data directory exists under this home directory.",
        ))
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let mut findings = Vec::new();
        for root in APPLICATION_ROOTS {
            for application in child_directories(environment, &under_home(environment, &[root]))? {
                for name in CACHE_NAMES {
                    let path = join_path(&application, &[name]);
                    if exists(environment, &path)? {
                        findings.push(cache_finding(path, &application, name));
                    }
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

fn cache_finding(path: RawPath, application: &RawPath, name: &str) -> Finding {
    build_finding(FindingInput {
        slug: slug_for_path(&path),
        title: format!("{} {name}", basename(application)),
        evidence: vec![
            format!("A Chromium {name} directory inside {}.", application.display()),
            "Messages, settings and signed-in sessions live beside it and are not part of this finding."
                .into(),
        ],
        paths: vec![path],
        actions: vec![ActionOperation::Trash],
        regeneration_cost: Some(
            "Rebuilt as the application is used; the next launch is slower once.".into(),
        ),
        ..FindingInput::new(ID, VERSION, FindingCategory::AppCache)
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    use disktop_core::domain::models::CapabilityStatus;

    use super::*;
    use crate::support::testing::{Home, discover, environment, is_identifier};

    #[test]
    fn caches_are_found_and_named_after_their_application() {
        let home = Home::new();
        home.directory(".config/Slack/Cache")
            .directory(".config/Slack/GPUCache")
            .file(".config/quiet-app/settings.json", "{}")
            .directory(OsStr::from_bytes(b".config/app\xff/Cache"));
        let (_, result) = discover(&ElectronCacheProvider::new(), &home.environment());

        let titles: Vec<&str> = result
            .findings
            .iter()
            .map(|finding| finding.title.as_str())
            .collect();
        assert_eq!(
            titles,
            ["Slack Cache", "Slack GPUCache", "app\u{fffd} Cache"]
        );
        assert_eq!(result.findings[2].paths[0].utf8(), None);
        assert!(
            result.findings[2].paths[0]
                .bytes()
                .ends_with(b"app\xff/Cache")
        );
        assert!(
            result
                .findings
                .iter()
                .all(|finding| is_identifier(&finding.id))
        );
    }

    #[test]
    fn a_home_with_no_application_data_is_an_absent_feature() {
        let (capability, _) = discover(&ElectronCacheProvider::new(), &environment());
        assert_eq!(capability.status, CapabilityStatus::MissingTool);
    }
}
