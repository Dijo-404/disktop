use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::{Finding, FindingCategory};
use disktop_core::domain::models::Capability;
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{
    FindingInput, available, basename, build_finding, child_directories, existing_paths, exists,
    join_path, missing_tool, slug_for_path, under_home,
};

const ID: &str = "cache.browser";
const VERSION: u32 = 1;

const CHROMIUM_CACHES: [&str; 5] = [
    "Cache",
    "Code Cache",
    "GPUCache",
    "Service Worker",
    "DawnCache",
];
const CHROMIUM_PROFILE_MARKERS: [&str; 3] = ["History", "Preferences", "Bookmarks"];
const FIREFOX_PROFILE_MARKERS: [&str; 3] = ["places.sqlite", "prefs.js", "logins.json"];

const CHROMIUM_BROWSERS: [(&str, &str, &str); 5] = [
    (
        "Google Chrome",
        ".config/google-chrome",
        ".cache/google-chrome",
    ),
    ("Chromium", ".config/chromium", ".cache/chromium"),
    (
        "Brave",
        ".config/BraveSoftware/Brave-Browser",
        ".cache/BraveSoftware/Brave-Browser",
    ),
    (
        "Microsoft Edge",
        ".config/microsoft-edge",
        ".cache/microsoft-edge",
    ),
    ("Vivaldi", ".config/vivaldi", ".cache/vivaldi"),
];

const FIREFOX_ROOTS: [(&str, &str); 2] = [
    (".mozilla/firefox", ".cache/mozilla/firefox"),
    (".librewolf", ".cache/librewolf"),
];

#[derive(Clone, Copy, Debug, Default)]
pub struct BrowserCacheProvider;

impl BrowserCacheProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for BrowserCacheProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::BrowserCache]
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        let candidates = CHROMIUM_BROWSERS
            .iter()
            .map(|(_, config, cache)| (config, cache))
            .chain(
                FIREFOX_ROOTS
                    .iter()
                    .map(|(profiles, cache)| (profiles, cache)),
            )
            .flat_map(|(data, cache)| [data, cache])
            .map(|root| under_home(environment, &[root]))
            .collect();
        let roots = existing_paths(environment, candidates)?.len();
        Ok(if roots > 0 {
            available(format!("{roots} browser directories exist."))
        } else {
            missing_tool("No browser profile or cache directory exists under this home directory.")
        })
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let mut findings = Vec::new();
        for (browser, config, cache) in CHROMIUM_BROWSERS {
            for profile in child_directories(environment, &under_home(environment, &[config]))? {
                if has_any(environment, &profile, &CHROMIUM_PROFILE_MARKERS)? {
                    findings.push(profile_finding(
                        &profile,
                        browser,
                        "history, bookmarks, cookies and saved passwords",
                    ));
                    push_chromium_caches(environment, browser, &profile, &mut findings)?;
                }
            }
            for profile in child_directories(environment, &under_home(environment, &[cache]))? {
                push_chromium_caches(environment, browser, &profile, &mut findings)?;
            }
        }
        for (profiles, caches) in FIREFOX_ROOTS {
            for profile in child_directories(environment, &under_home(environment, &[profiles]))? {
                if has_any(environment, &profile, &FIREFOX_PROFILE_MARKERS)? {
                    findings.push(profile_finding(
                        &profile,
                        "Firefox",
                        "history, bookmarks, cookies and saved logins",
                    ));
                }
            }
            for cache in child_directories(environment, &under_home(environment, &[caches]))? {
                let title = format!("Firefox cache for {}", basename(&cache));
                findings.push(cache_finding(cache, title));
            }
        }
        Ok(DiscoveryResult {
            findings,
            warnings: vec![],
            complete: true,
        })
    }
}

fn push_chromium_caches(
    environment: &DiscoveryEnvironment,
    browser: &str,
    profile: &RawPath,
    findings: &mut Vec<Finding>,
) -> Result<()> {
    for cache in CHROMIUM_CACHES {
        let path = join_path(profile, &[cache]);
        if exists(environment, &path)? {
            let title = format!("{browser} {cache} for {}", basename(profile));
            findings.push(cache_finding(path, title));
        }
    }
    Ok(())
}

fn has_any(
    environment: &DiscoveryEnvironment,
    directory: &RawPath,
    markers: &[&str],
) -> Result<bool> {
    for marker in markers {
        if exists(environment, &join_path(directory, &[marker]))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn profile_finding(path: &RawPath, browser: &str, holds: &str) -> Finding {
    build_finding(FindingInput {
        slug: slug_for_path(path),
        title: format!("{browser} profile {}", basename(path)),
        evidence: vec![
            format!("A profile, not a cache: it holds {holds}."),
            "Its cache directories are reported separately, and only those can be cleared.".into(),
        ],
        paths: vec![path.clone()],
        active: true,
        ..FindingInput::new(ID, VERSION, FindingCategory::BrowserCache)
    })
}

fn cache_finding(path: RawPath, title: String) -> Finding {
    build_finding(FindingInput {
        slug: slug_for_path(&path),
        title,
        evidence: vec![
            "Cached responses and compiled scripts the browser refetches or rebuilds when it needs them."
                .into(),
        ],
        paths: vec![path],
        actions: vec![ActionOperation::Trash],
        regeneration_cost: Some(
            "Refetched as pages are visited again; the first visit to each site is slower.".into(),
        ),
        ..FindingInput::new(ID, VERSION, FindingCategory::BrowserCache)
    })
}

#[cfg(test)]
mod tests {
    use disktop_core::domain::findings::SizeBasis;
    use disktop_core::domain::models::CapabilityStatus;

    use super::*;
    use crate::support::testing::{Home, discover, environment};

    #[test]
    fn profiles_are_in_use_and_only_their_caches_are_offered() {
        let home = Home::new();
        home.file(".config/google-chrome/Default/History", "h")
            .directory(".config/google-chrome/Default/Cache")
            .directory(".config/google-chrome/Stray/Cache")
            .directory(".cache/google-chrome/Default/Cache")
            .file(".mozilla/firefox/abc.default/places.sqlite", "p")
            .directory(".cache/mozilla/firefox/abc.default");
        let (_, result) = discover(&BrowserCacheProvider::new(), &home.environment());

        let summary: Vec<_> = result
            .findings
            .iter()
            .map(|finding| {
                (
                    finding.paths[0].clone(),
                    finding.title.as_str(),
                    finding.active,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (
                    home.raw(".config/google-chrome/Default"),
                    "Google Chrome profile Default",
                    true
                ),
                (
                    home.raw(".config/google-chrome/Default/Cache"),
                    "Google Chrome Cache for Default",
                    false
                ),
                (
                    home.raw(".cache/google-chrome/Default/Cache"),
                    "Google Chrome Cache for Default",
                    false
                ),
                (
                    home.raw(".mozilla/firefox/abc.default"),
                    "Firefox profile abc.default",
                    true
                ),
                (
                    home.raw(".cache/mozilla/firefox/abc.default"),
                    "Firefox cache for abc.default",
                    false
                ),
            ]
        );
        for finding in &result.findings {
            let expected: &[ActionOperation] = if finding.active {
                assert!(finding.evidence[0].contains("history"));
                &[]
            } else {
                &[ActionOperation::Trash]
            };
            assert_eq!(finding.available_action_ids, expected);
            assert_eq!(finding.size.basis, SizeBasis::Unknown);
        }
        assert_ne!(result.findings[1].id, result.findings[2].id);
    }

    #[test]
    fn a_home_with_only_a_librewolf_cache_is_searched_and_one_with_no_browser_is_not() {
        let (capability, _) = discover(&BrowserCacheProvider::new(), &environment());
        assert_eq!(capability.status, CapabilityStatus::MissingTool);

        let home = Home::new();
        home.directory(".cache/librewolf/abc.default");
        let (_, result) = discover(&BrowserCacheProvider::new(), &home.environment());
        assert_eq!(result.findings.len(), 1);
    }
}
