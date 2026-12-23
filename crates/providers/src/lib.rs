pub mod apps;
pub mod caches;
pub mod dev;
pub mod diagnostics;
pub mod managers;
pub mod readable;
pub mod rules;
pub mod storage;
pub mod support;

use std::sync::Arc;

use disktop_core::ports::managers::ManagerInventoryPort;
use disktop_core::ports::packages::PackageInventoryPort;
use disktop_core::ports::providers::FindingProvider;

use apps::installed::InstalledAppsProvider;
use caches::ai::create_ai_cache_provider;
use caches::browser::BrowserCacheProvider;
use caches::electron::ElectronCacheProvider;
use caches::ide::create_ide_cache_provider;
use caches::language::create_language_cache_provider;
use dev::conda::CondaProvider;
use dev::node_versions::NodeVersionsProvider;
use dev::project_artifacts::ProjectArtifactsProvider;
use dev::pyenv::PyenvProvider;
use dev::python_envs::PythonEnvsProvider;
use dev::rustup::RustupProvider;
use diagnostics::crash::CrashProvider;
use diagnostics::logs::LogProvider;
use diagnostics::open_deleted::OpenDeletedProvider;
use diagnostics::per_user::PerUserProvider;
use diagnostics::smart::SmartProvider;
use diagnostics::windows_subsystem::WindowsSubsystemProvider;
use managers::ManagerProvider;
use readable::KeepReadable;
use rules::RulesProvider;
use storage::steam::SteamProvider;
use storage::swap::SwapProvider;
use storage::system_snapshots::SystemSnapshotsProvider;
use storage::virtual_machines::VirtualMachineProvider;
use storage::wine::WineProvider;

pub struct BuiltInProviderPorts {
    pub packages: Arc<dyn PackageInventoryPort>,
    pub managers: Option<Arc<dyn ManagerInventoryPort>>,
}

pub fn create_built_in_providers(ports: BuiltInProviderPorts) -> Vec<Arc<dyn FindingProvider>> {
    let mut providers: Vec<Arc<dyn FindingProvider>> = vec![
        Arc::new(RulesProvider::new()),
        Arc::new(KeepReadable(CondaProvider::new())),
        Arc::new(KeepReadable(PythonEnvsProvider::new())),
        Arc::new(KeepReadable(PyenvProvider::new())),
        Arc::new(KeepReadable(NodeVersionsProvider::new())),
        Arc::new(KeepReadable(RustupProvider::new())),
        Arc::new(KeepReadable(ProjectArtifactsProvider::new())),
        Arc::new(KeepReadable(create_language_cache_provider())),
        Arc::new(KeepReadable(create_ai_cache_provider())),
        Arc::new(KeepReadable(create_ide_cache_provider())),
        Arc::new(KeepReadable(BrowserCacheProvider::new())),
        Arc::new(KeepReadable(ElectronCacheProvider::new())),
        Arc::new(KeepReadable(SteamProvider::new())),
        Arc::new(KeepReadable(WineProvider::new())),
        Arc::new(VirtualMachineProvider::new()),
        Arc::new(SystemSnapshotsProvider::new()),
        Arc::new(KeepReadable(SwapProvider::new())),
        Arc::new(KeepReadable(InstalledAppsProvider::new(ports.packages))),
        Arc::new(KeepReadable(LogProvider::new())),
        Arc::new(KeepReadable(CrashProvider::new())),
        Arc::new(OpenDeletedProvider::new()),
        Arc::new(SmartProvider::new()),
        Arc::new(WindowsSubsystemProvider::new()),
        Arc::new(PerUserProvider::new()),
    ];
    if let Some(managers) = ports.managers {
        providers.push(Arc::new(ManagerProvider::new(managers)));
    }
    providers
}

#[cfg(test)]
mod tests {
    use disktop_core::domain::actions::ActionOperation;
    use disktop_core::domain::findings::SizeBasis;
    use disktop_core::domain::paths::is_within;
    use disktop_core::ports::packages::ManagerInventory;
    use disktop_core::{CancelToken, Result};

    use super::*;
    use crate::support::testing::{Home, discover, is_identifier};

    struct NoPackages;

    impl PackageInventoryPort for NoPackages {
        fn list(&self, _cancel: &CancelToken) -> Result<Vec<ManagerInventory>> {
            Ok(vec![])
        }
    }

    fn providers() -> Vec<Arc<dyn FindingProvider>> {
        create_built_in_providers(BuiltInProviderPorts {
            packages: Arc::new(NoPackages),
            managers: None,
        })
    }

    #[test]
    fn every_detector_is_registered_once_with_rules_first() {
        let providers = providers();
        let ids: Vec<&str> = providers.iter().map(|provider| provider.id()).collect();
        assert_eq!(
            ids,
            [
                "rules",
                "dev.conda",
                "dev.python-envs",
                "dev.pyenv",
                "dev.node-versions",
                "dev.rustup",
                "dev.project-artifacts",
                "cache.language",
                "cache.ai",
                "cache.ide",
                "cache.browser",
                "cache.electron",
                "storage.steam",
                "storage.wine",
                "storage.virtual-machines",
                "storage.system-snapshots",
                "storage.swap",
                "apps.installed",
                "diagnostic.logs",
                "diagnostic.crash",
                "diagnostic.open-deleted",
                "diagnostic.smart",
                "diagnostic.windows-subsystem",
                "diagnostic.per-user",
            ]
        );
    }

    #[test]
    fn generic_actions_are_offered_only_on_idle_paths_inside_the_home() {
        let home = Home::new();
        home.directory(".npm/_cacache")
            .directory(".cache/huggingface")
            .directory(".config/Slack/Cache")
            .file(".config/google-chrome/Default/History", "h")
            .directory("miniconda3/conda-meta")
            .directory("miniconda3/pkgs")
            .directory("miniconda3/envs/old/conda-meta")
            .directory(".rustup/toolchains/stable")
            .directory(".pyenv/versions/3.12.0")
            .directory(".nvm/versions/node/v20.0.0")
            .file(".virtualenvs/api/pyvenv.cfg", "home = /usr/bin")
            .directory(".wine/drive_c")
            .file(".wine/system.reg", "WINE REGISTRY Version 2\n")
            .directory(".local/share/Steam/steamapps/common/Half-Life")
            .file("VirtualBox VMs/build/build.vdi", "v");
        let environment = home.environment();
        let findings: Vec<_> = providers()
            .iter()
            .flat_map(|provider| discover(&**provider, &environment).1.findings)
            .collect();

        assert!(findings.iter().any(|finding| finding.active));
        let mut offered = 0;
        for finding in &findings {
            assert!(is_identifier(&finding.id), "{}", finding.id);
            assert!(
                !finding.id.starts_with("dev.") && !finding.id.starts_with("cache.")
                    || finding.size.basis == SizeBasis::Unknown,
                "{}",
                finding.id
            );
            let generic = finding
                .available_action_ids
                .iter()
                .any(|action| *action != ActionOperation::Manager);
            if generic {
                offered += 1;
                assert!(
                    !finding.active && !finding.paths.is_empty(),
                    "{}",
                    finding.id
                );
                for path in &finding.paths {
                    assert!(
                        path.bytes().len() > environment.home.bytes().len()
                            && is_within(environment.home.bytes(), path.bytes()),
                        "{}",
                        finding.id
                    );
                }
            }
        }
        assert!(offered >= 3, "{offered}");
    }
}
