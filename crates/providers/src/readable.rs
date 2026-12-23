use std::sync::{Arc, Mutex, PoisonError};

use disktop_core::domain::findings::FindingCategory;
use disktop_core::domain::models::{Capability, CapabilityStatus, Warning};
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{
    DiscoveryEnvironment, DiscoveryResult, FindingProvider, PathFacts, PathProbe,
};
use disktop_core::{CancelToken, Result};

use crate::support::{available, parent_of};

pub struct KeepReadable<P>(pub P);

struct ReadablePaths {
    paths: Arc<dyn PathProbe>,
    unreadable: Mutex<Vec<Warning>>,
}

impl ReadablePaths {
    fn around(environment: &DiscoveryEnvironment) -> (Arc<Self>, DiscoveryEnvironment) {
        let paths = Arc::new(Self {
            paths: environment.paths.clone(),
            unreadable: Mutex::default(),
        });
        let environment = DiscoveryEnvironment {
            paths: paths.clone(),
            ..environment.clone()
        };
        (paths, environment)
    }

    fn keep<T: Default>(&self, path: &RawPath, reading: Result<T>) -> Result<T> {
        Ok(reading.unwrap_or_else(|error| {
            let mut unreadable = self
                .unreadable
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !names(&unreadable, path) {
                unreadable.push(Warning {
                    path: Some(path.clone()),
                    ..Warning::new(
                        "cache-unreadable",
                        format!(
                            "{} could not be read, so what it holds may be missing here: {error}",
                            path.display()
                        ),
                    )
                });
            }
            T::default()
        }))
    }

    fn take(&self) -> Vec<Warning> {
        std::mem::take(
            &mut self
                .unreadable
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }
}

fn names(warnings: &[Warning], path: &RawPath) -> bool {
    warnings
        .iter()
        .any(|warning| warning.path.as_ref() == Some(path))
}

impl PathProbe for ReadablePaths {
    fn facts(&self, path: &RawPath) -> Result<Option<PathFacts>> {
        self.keep(&parent_of(path), self.paths.facts(path))
    }

    fn list(&self, path: &RawPath) -> Result<Vec<RawPath>> {
        self.keep(path, self.paths.list(path))
    }

    fn read_text(&self, path: &RawPath, max_bytes: usize) -> Result<Option<String>> {
        self.keep(path, self.paths.read_text(path, max_bytes))
    }
}

impl<P: FindingProvider> FindingProvider for KeepReadable<P> {
    fn id(&self) -> &str {
        self.0.id()
    }

    fn version(&self) -> u32 {
        self.0.version()
    }

    fn categories(&self) -> &[FindingCategory] {
        self.0.categories()
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<Capability> {
        let (paths, environment) = ReadablePaths::around(environment);
        let capability = self.0.probe(&environment, cancel)?;
        Ok(
            if capability.status == CapabilityStatus::Available || paths.take().is_empty() {
                capability
            } else {
                available("Some of the places it looks in could not be read.")
            },
        )
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let (paths, environment) = ReadablePaths::around(environment);
        let mut result = self.0.discover(&environment, cancel)?;
        for warning in paths.take() {
            result.complete = false;
            if !warning
                .path
                .as_ref()
                .is_some_and(|path| names(&result.warnings, path))
            {
                result.warnings.push(warning);
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caches::browser::BrowserCacheProvider;
    use crate::caches::electron::ElectronCacheProvider;
    use crate::caches::language::create_language_cache_provider;
    use crate::dev::conda::CondaProvider;
    use crate::dev::node_versions::NodeVersionsProvider;
    use crate::dev::pyenv::PyenvProvider;
    use crate::dev::rustup::RustupProvider;
    use crate::diagnostics::logs::LogProvider;
    use crate::storage::fixture::{Tree, at, codes, discover, displays, environment, status};
    use crate::storage::steam::SteamProvider;
    use crate::storage::wine::WineProvider;

    type Case = (
        Box<dyn FindingProvider>,
        Tree,
        &'static str,
        &'static [&'static str],
    );

    #[test]
    fn an_unreadable_directory_hides_only_itself() {
        let cases: Vec<Case> = vec![
            (
                Box::new(KeepReadable(create_language_cache_provider())),
                Tree::default()
                    .dir("/h/.cache/pip")
                    .dir("/h/.gradle/caches"),
                "/h/.gradle",
                &["/h/.cache/pip"],
            ),
            (
                Box::new(KeepReadable(BrowserCacheProvider)),
                Tree::default()
                    .dir("/h/.cache/chromium/Locked/Cache")
                    .dir("/h/.cache/chromium/Open/Cache"),
                "/h/.cache/chromium/Locked",
                &["/h/.cache/chromium/Open/Cache"],
            ),
            (
                Box::new(KeepReadable(ElectronCacheProvider)),
                Tree::default()
                    .dir("/h/.config/Locked/Cache")
                    .dir("/h/.config/Slack/Cache"),
                "/h/.config/Locked",
                &["/h/.config/Slack/Cache"],
            ),
            (
                Box::new(KeepReadable(SteamProvider)),
                Tree::default()
                    .dir("/h/.local/share/Steam/steamapps/compatdata/70")
                    .dir("/h/.steam/steam/steamapps"),
                "/h/.steam/steam/steamapps",
                &["/h/.local/share/Steam/steamapps/compatdata/70"],
            ),
            (
                Box::new(KeepReadable(CondaProvider)),
                Tree::default()
                    .dir("/h/miniconda3/conda-meta")
                    .dir("/h/miniconda3/pkgs")
                    .dir("/h/miniconda3/envs/api/conda-meta"),
                "/h/miniconda3/envs",
                &["/h/miniconda3/pkgs"],
            ),
            (
                Box::new(KeepReadable(PyenvProvider)),
                Tree::default()
                    .dir("/h/.pyenv/versions/3.12.0")
                    .dir("/h/.pyenv/cache"),
                "/h/.pyenv/versions",
                &["/h/.pyenv/cache"],
            ),
            (
                Box::new(KeepReadable(NodeVersionsProvider)),
                Tree::default()
                    .dir("/h/.nvm/versions/node/v20.0.0")
                    .dir("/h/.fnm/node-versions/v18.0.0"),
                "/h/.nvm/versions/node",
                &["/h/.fnm/node-versions/v18.0.0"],
            ),
            (
                Box::new(KeepReadable(WineProvider)),
                Tree::default()
                    .file("/h/.wine/system.reg", "")
                    .file("/h/.local/share/wineprefixes/a/system.reg", ""),
                "/h/.local/share/wineprefixes",
                &["/h/.wine"],
            ),
        ];
        for (provider, tree, denied, expected) in cases {
            let environment = environment(tree.deny(denied));
            let id = provider.id().to_owned();
            assert_eq!(
                status(&*provider, &environment),
                CapabilityStatus::Available
            );
            let result = discover(&*provider, &environment);
            assert_eq!(displays(&result.findings), expected, "{id}");
            assert!(!result.complete, "{id}");
            assert!(names(&result.warnings, &RawPath::from_utf8(denied)), "{id}");
            for warning in &result.warnings {
                assert_eq!(warning.code, "cache-unreadable", "{id}");
                assert!(warning.path.as_ref().unwrap().display().starts_with(denied));
            }
        }
    }

    #[test]
    fn a_feature_that_may_be_hidden_is_not_reported_as_absent() {
        let tree = || Tree::default().dir("/h/.config/chromium/Default");
        let hidden = environment(tree().deny("/h/.config"));
        let provider = KeepReadable(BrowserCacheProvider);
        assert_eq!(status(&provider, &hidden), CapabilityStatus::Available);
        assert!(!discover(&provider, &hidden).complete);

        let absent = environment(Tree::default());
        assert_eq!(status(&provider, &absent), CapabilityStatus::MissingTool);
    }

    #[test]
    fn a_default_that_cannot_be_read_leaves_every_version_in_use() {
        let tree = Tree::default()
            .dir("/h/.pyenv/versions/3.12.0")
            .file("/h/.pyenv/version", "3.12.0")
            .deny("/h/.pyenv/version")
            .dir("/h/.rustup/toolchains/stable")
            .file("/h/.rustup/settings.toml", "default_toolchain = \"stable\"")
            .deny("/h/.rustup/settings.toml");
        let environment = environment(tree);
        let providers: [(&dyn FindingProvider, &str); 2] = [
            (&KeepReadable(PyenvProvider), "/h/.pyenv/versions/3.12.0"),
            (
                &KeepReadable(RustupProvider),
                "/h/.rustup/toolchains/stable",
            ),
        ];
        for (provider, path) in providers {
            let result = discover(provider, &environment);
            let finding = at(&result.findings, path);
            assert!(finding.active && finding.available_action_ids.is_empty());
            assert!(finding.evidence[1].contains("could not be read"));
            assert_eq!(codes(&result), ["cache-unreadable"]);
        }
    }

    #[test]
    fn a_path_a_detector_already_warned_about_is_not_named_twice() {
        let tree = Tree::default().dir("/var/log").deny("/var/log");
        let result = discover(&KeepReadable(LogProvider), &environment(tree));
        assert_eq!(codes(&result), ["log-directory-unreadable"]);
        assert!(!result.complete);
    }
}
