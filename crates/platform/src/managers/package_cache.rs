use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use disktop_core::domain::managers::{
    ManagerActionId, ManagerAdapterId, ManagerCount, ManagerItem, ManagerParameters,
    ManagerPreview, ManagerScope,
};
use disktop_core::domain::models::{EntryKind, Warning};
use disktop_core::domain::paths::{RawPath, sanitize_text};
use disktop_core::ports::managers::{
    BytesBasis, CommandRun, ManagerAdapter, ManagerDiscovery, ManagerPreviewOutcome,
    ManagerProposal, ManagerVerification, PreflightResult,
};
use disktop_core::ports::providers::{PathProbe, ToolPort};
use disktop_core::{CancelToken, Error, Result};

use super::support::{
    Installed, ask, check, compare_listing, discovered, is_available, missing, preview_from,
    proposal, skip_absent, total_bytes, unavailable,
};

struct CacheSpec {
    adapter: ManagerAdapterId,
    tool: &'static str,
    action: ManagerActionId,
    title: &'static str,
    space_path: &'static str,
    roots: &'static [&'static str],
}

const SPECS: [CacheSpec; 3] = [
    CacheSpec {
        adapter: ManagerAdapterId::Apt,
        tool: "apt-get",
        action: ManagerActionId::AptClean,
        title: "Package files apt downloaded",
        space_path: "/var/cache/apt/archives",
        roots: &["/var/cache/apt/archives"],
    },
    CacheSpec {
        adapter: ManagerAdapterId::Dnf,
        tool: "dnf",
        action: ManagerActionId::DnfCleanPackages,
        title: "Package files dnf keeps in its cache",
        space_path: "/var/cache",
        roots: &["/var/cache/dnf", "/var/cache/libdnf5"],
    },
    CacheSpec {
        adapter: ManagerAdapterId::Pacman,
        tool: "pacman",
        action: ManagerActionId::PacmanCleanUninstalled,
        title: "Cached pacman packages that are not installed",
        space_path: "/var/cache/pacman/pkg",
        roots: &["/var/cache/pacman/pkg"],
    },
];

pub struct PackageCacheAdapter {
    spec: CacheSpec,
    tools: Arc<dyn ToolPort>,
    paths: Arc<dyn PathProbe>,
    installed: Installed,
}

pub fn create_package_cache_adapters(
    tools: Arc<dyn ToolPort>,
    paths: Arc<dyn PathProbe>,
    installed: Installed,
) -> Vec<Arc<dyn ManagerAdapter>> {
    SPECS
        .into_iter()
        .map(|spec| -> Arc<dyn ManagerAdapter> {
            Arc::new(PackageCacheAdapter {
                spec,
                tools: tools.clone(),
                paths: paths.clone(),
                installed: installed.clone(),
            })
        })
        .collect()
}

impl PackageCacheAdapter {
    fn directories(&self, cancel: &CancelToken) -> Result<Vec<RawPath>> {
        let roots = self.spec.roots.iter().copied().map(RawPath::from_utf8);
        if self.spec.adapter != ManagerAdapterId::Dnf {
            return Ok(roots.collect());
        }
        let mut found = vec![];
        for root in roots {
            check(cancel)?;
            for repository in self.paths.list(&root)? {
                check(cancel)?;
                let packages = RawPath::from_bytes([repository.bytes(), b"/packages"].concat());
                if self.is_kind(&packages, EntryKind::Directory)?.is_some() {
                    found.push(packages);
                }
            }
        }
        Ok(found)
    }

    fn is_kind(&self, path: &RawPath, kind: EntryKind) -> Result<Option<u64>> {
        Ok(self
            .paths
            .facts(path)?
            .filter(|facts| facts.kind == kind)
            .map(|facts| facts.allocated_bytes))
    }

    fn list(&self, cancel: &CancelToken) -> Result<(Vec<ManagerItem>, Vec<Warning>)> {
        let spec = self.spec.action.spec();
        let (mut items, mut warnings) = (vec![], vec![]);
        let mut seen = HashSet::new();
        let mut inspected = 0;
        for directory in self.directories(cancel)? {
            check(cancel)?;
            for entry in self.paths.list(&directory)? {
                check(cancel)?;
                if inspected == spec.max_items {
                    return Err(Error::Internal(format!(
                        "Package-cache discovery for {} encountered more than {} entries across its cache directories (at {}); it cannot report a complete count within its bound. Use 'disktop scan' and 'disktop explore' for larger caches.",
                        spec.action.as_str(),
                        spec.max_items,
                        directory.display()
                    )));
                }
                inspected += 1;
                let name = entry.bytes().rsplit(|byte| *byte == b'/').next();
                let Some(name) = name
                    .and_then(|name| std::str::from_utf8(name).ok())
                    .filter(|name| is_package_file(name))
                else {
                    continue;
                };
                let Some(bytes) = self.is_kind(&entry, EntryKind::File)? else {
                    continue;
                };
                let accepted = spec.item_pattern.is_some_and(|accepts| accepts(name));
                if !accepted || !seen.insert(name.to_owned()) {
                    warnings.push(Warning::new(
                        "manager-item-skipped",
                        format!(
                            "{} was left out: it is not a name Disktop will hand to a package manager.",
                            sanitize_text(name)
                        ),
                    ));
                    continue;
                }
                items.push(ManagerItem {
                    id: name.to_owned(),
                    bytes: Some(bytes),
                });
            }
        }
        Ok((items, warnings))
    }

    fn present(&self, cancel: &CancelToken) -> Result<BTreeSet<String>> {
        Ok(self
            .list(cancel)?
            .0
            .into_iter()
            .map(|item| item.id)
            .collect())
    }
}

fn is_package_file(name: &str) -> bool {
    !name.ends_with(".sig")
        && (name.ends_with(".deb") || name.ends_with(".rpm") || name.contains(".pkg.tar"))
}

fn package_key(file: &str) -> Option<&str> {
    let stem = &file[..file.rfind(".pkg.tar")?];
    let (key, _architecture) = stem.rsplit_once('-')?;
    (key.matches('-').count() >= 2).then_some(key)
}

impl ManagerAdapter for PackageCacheAdapter {
    fn id(&self) -> ManagerAdapterId {
        self.spec.adapter
    }

    fn discover(&self, cancel: &CancelToken) -> Result<ManagerDiscovery> {
        check(cancel)?;
        let tool = self.spec.tool;
        if !(self.installed)(tool) {
            return Ok(missing(
                self.id(),
                format!("{tool} is not installed on this machine."),
            ));
        }
        let (mut items, warnings) = self.list(cancel)?;
        let cached = items.len();
        let mut estimated = false;
        let evidence = match self.id() {
            ManagerAdapterId::Apt => vec![
                format!("{cached} package file(s) in {}.", self.spec.space_path),
                "apt-get clean removes every downloaded package file, including any that arrive after this review.".into(),
            ],
            ManagerAdapterId::Pacman => {
                let answer = ask(&*self.tools, "pacman", &["-Q"], cancel)?;
                if !is_available(&answer) {
                    return Ok(ManagerDiscovery {
                        warnings,
                        ..unavailable(self.id(), answer.capability)
                    });
                }
                let installed: HashSet<String> = answer
                    .stdout
                    .split('\n')
                    .filter_map(|line| line.trim().split_once(char::is_whitespace))
                    .map(|(name, version)| format!("{name}-{}", version.trim_start()))
                    .collect();
                items.retain(|item| {
                    package_key(&item.id).is_some_and(|key| !installed.contains(key))
                });
                estimated = !items.is_empty();
                vec![
                    format!(
                        "{} of {cached} cached package(s) are versions that are not installed.",
                        items.len()
                    ),
                    "pacman makes the final choice of which cached files go.".into(),
                ]
            }
            _ => vec![format!("{cached} package file(s) in dnf's cache.")],
        };
        let count = items.len() as u64;
        let cache = ManagerProposal {
            evidence,
            count: if estimated {
                ManagerCount::Estimated(count)
            } else {
                ManagerCount::Exact(count)
            },
            estimated_bytes: total_bytes(&items),
            bytes_basis: BytesBasis::Stat,
            preview: ManagerPreview::Listed,
            offered: !items.is_empty(),
            items,
            ..proposal(self.spec.action, self.spec.title)
        };
        let nothing = cached == 0 && self.id() == ManagerAdapterId::Dnf;
        Ok(discovered(
            self.id(),
            format!("{tool} is installed."),
            if nothing { vec![] } else { vec![cache] },
            warnings,
        ))
    }

    fn preview(
        &self,
        action: ManagerActionId,
        _: &ManagerParameters,
        cancel: &CancelToken,
    ) -> Result<ManagerPreviewOutcome> {
        Ok(preview_from(self.discover(cancel)?, action))
    }

    fn preflight(&self, scope: &ManagerScope, cancel: &CancelToken) -> Result<PreflightResult> {
        Ok(skip_absent(
            scope,
            &self.present(cancel)?,
            "It is no longer in the cache.",
        ))
    }

    fn verify(
        &self,
        scope: &ManagerScope,
        attempted: &BTreeSet<usize>,
        _: &[CommandRun],
    ) -> Result<ManagerVerification> {
        Ok(compare_listing(
            scope,
            attempted,
            &self.present(&CancelToken::new())?,
            "It is still in the cache.",
            "The cache was listed again and no reviewed file remains.",
            |left| format!("{left} reviewed file(s) are still in the cache."),
        ))
    }

    fn space_path(&self, _: &ManagerScope) -> Option<String> {
        Some(self.spec.space_path.into())
    }
}

#[cfg(test)]
mod tests {
    use super::super::support::testing::{FakePaths, FakeTools, ids, outcomes, scope};
    use super::super::{ManagerInventory, support};
    use super::*;
    use disktop_core::domain::actions::VerificationOutcome;
    use disktop_core::domain::models::{Capability, CapabilityStatus};
    use disktop_core::ports::managers::{ManagerInventoryPort, VerdictOutcome};
    use disktop_core::ports::providers::PathFacts;

    const APT: &str = "/var/cache/apt/archives";
    const PACMAN: &str = "/var/cache/pacman/pkg";

    fn adapter(
        id: ManagerAdapterId,
        paths: Arc<FakePaths>,
        outputs: &[(&str, &str)],
    ) -> Arc<dyn ManagerAdapter> {
        create_package_cache_adapters(FakeTools::table(outputs), paths, Arc::new(|_| true))
            .into_iter()
            .find(|adapter| adapter.id() == id)
            .unwrap()
    }

    fn files(directory: &str, names: &[(&str, u64)]) -> Arc<FakePaths> {
        Arc::new(FakePaths::new(
            names
                .iter()
                .map(|(name, bytes)| (format!("{directory}/{name}"), *bytes)),
        ))
    }

    fn discover(adapter: &dyn ManagerAdapter) -> ManagerDiscovery {
        adapter.discover(&CancelToken::new()).unwrap()
    }

    #[test]
    fn apt_proposes_the_package_files_it_downloaded_sized_by_stat() {
        let paths = files(
            APT,
            &[
                ("curl_8.5.0-2_amd64.deb", 400),
                ("zlib1g_1.3_amd64.deb", 100),
                ("--evil.deb", 1),
                ("lock", 0),
                ("partial/half_1_all.deb", 9),
            ],
        );
        let discovery = discover(&*adapter(ManagerAdapterId::Apt, paths, &[]));
        assert_eq!(discovery.capability.status, CapabilityStatus::Available);
        let proposal = &discovery.proposals[0];
        assert_eq!(
            ids(proposal),
            ["curl_8.5.0-2_amd64.deb", "zlib1g_1.3_amd64.deb"]
        );
        assert_eq!(proposal.estimated_bytes, Some(500));
        assert_eq!(proposal.count, ManagerCount::Exact(2));
        assert_eq!(proposal.bytes_basis, BytesBasis::Stat);
        assert!(proposal.offered);
        assert_eq!(
            proposal.evidence[0],
            "2 package file(s) in /var/cache/apt/archives."
        );
        assert_eq!(discovery.warnings.len(), 1);
        assert_eq!(discovery.warnings[0].code, "manager-item-skipped");
    }

    #[test]
    fn a_missing_manager_is_not_an_empty_cache() {
        let paths = files(APT, &[("lock", 0)]);
        let empty = discover(&*adapter(ManagerAdapterId::Apt, paths.clone(), &[]));
        assert!(!empty.proposals[0].offered);
        assert_eq!(empty.proposals[0].estimated_bytes, Some(0));
        let installed: support::Installed = Arc::new(|_| false);
        for adapter in create_package_cache_adapters(FakeTools::table(&[]), paths, installed) {
            let discovery = discover(&*adapter);
            assert_eq!(discovery.capability.status, CapabilityStatus::MissingTool);
            assert!(discovery.proposals.is_empty());
        }
    }

    #[test]
    fn pacman_proposes_only_versions_that_are_not_installed() {
        let paths = files(
            PACMAN,
            &[
                ("linux-6.10.1.arch1-1-x86_64.pkg.tar.zst", 100),
                ("linux-6.10.1.arch1-1-x86_64.pkg.tar.zst.sig", 1),
                ("linux-6.9.9.arch1-1-x86_64.pkg.tar.zst", 90),
                ("gnupg-2.4.5-1-x86_64.pkg.tar.zst", 10),
                ("glib2-2:1.0-1-any.pkg.tar.zst", 5),
            ],
        );
        let installed = [("pacman -Q", "linux 6.10.1.arch1-1\nglib2 2:1.0-1\n")];
        let discovery = discover(&*adapter(
            ManagerAdapterId::Pacman,
            paths.clone(),
            &installed,
        ));
        let proposal = &discovery.proposals[0];
        assert_eq!(
            ids(proposal),
            [
                "gnupg-2.4.5-1-x86_64.pkg.tar.zst",
                "linux-6.9.9.arch1-1-x86_64.pkg.tar.zst"
            ]
        );
        assert_eq!(proposal.count, ManagerCount::Estimated(2));
        assert_eq!(proposal.estimated_bytes, Some(100));

        let unlisted = discover(&*adapter(ManagerAdapterId::Pacman, paths, &[]));
        assert!(unlisted.proposals.is_empty());
        assert_ne!(unlisted.capability.status, CapabilityStatus::Available);
    }

    #[test]
    fn a_package_key_is_everything_before_the_architecture() {
        for (file, key) in [
            ("a-b-1.0-1-any.pkg.tar.zst", Some("a-b-1.0-1")),
            ("a-1.0-1-any.pkg.tar", Some("a-1.0-1")),
            ("a-1.0-any.pkg.tar.xz", None),
            ("a", None),
        ] {
            assert_eq!(package_key(file), key);
        }
    }

    #[test]
    fn dnf_reads_both_layouts_and_repository_names_that_are_not_text() {
        let file = "vim-9.1-1.fc40.x86_64.rpm";
        for repository in [
            &b"/var/cache/libdnf5/fedora-abc"[..],
            b"/var/cache/dnf/repository-\xff",
        ] {
            let path = [repository, b"/packages/", file.as_bytes()].concat();
            let paths = Arc::new(FakePaths::new([(path, 70)]));
            let discovery = discover(&*adapter(ManagerAdapterId::Dnf, paths, &[]));
            assert_eq!(ids(&discovery.proposals[0]), [file]);
            assert_eq!(discovery.proposals[0].estimated_bytes, Some(70));
        }
        let none = Arc::new(FakePaths::default());
        let discovery = discover(&*adapter(ManagerAdapterId::Dnf, none, &[]));
        assert!(discovery.proposals.is_empty());
    }

    struct Unlistable(Error);

    impl PathProbe for Unlistable {
        fn facts(&self, _: &RawPath) -> Result<Option<PathFacts>> {
            Err(self.0.clone())
        }

        fn list(&self, _: &RawPath) -> Result<Vec<RawPath>> {
            Err(self.0.clone())
        }

        fn read_text(&self, _: &RawPath, _: usize) -> Result<Option<String>> {
            Err(self.0.clone())
        }
    }

    #[test]
    fn a_cache_that_cannot_be_listed_is_denied_or_failed_and_never_empty() {
        let denied = Error::CapabilityUnavailable(Capability {
            status: CapabilityStatus::PermissionDenied,
            explanation: "The cache is unreadable".into(),
        });
        for (error, status) in [
            (denied, CapabilityStatus::PermissionDenied),
            (
                Error::Internal("more than 4096 entries".into()),
                CapabilityStatus::MissingTool,
            ),
        ] {
            let inventory = ManagerInventory::new(create_package_cache_adapters(
                FakeTools::table(&[("pacman -Q", "")]),
                Arc::new(Unlistable(error.clone())),
                Arc::new(|_| true),
            ));
            let cancel = CancelToken::new();
            for discovery in inventory.discover(&cancel).unwrap() {
                assert_eq!(discovery.capability.status, status);
                assert!(discovery.proposals.is_empty());
            }
            let preview = inventory.preview(
                ManagerActionId::AptClean,
                &ManagerParameters::new(),
                &cancel,
            );
            assert_eq!(preview, Err(error));
        }
    }

    fn dnf_cache(count: usize, name: impl Fn(usize) -> String) -> Arc<FakePaths> {
        Arc::new(FakePaths::new((0..count).map(|index| {
            let repository = index / 4000;
            let name = name(index);
            (
                format!("/var/cache/libdnf5/repository-{repository}/packages/{name}"),
                1,
            )
        })))
    }

    #[test]
    fn the_cache_bound_is_global_and_an_overflow_is_never_a_sampled_count() {
        let package = |index| format!("package-{index}-1-1.fc44.x86_64.rpm");
        let full = discover(&*adapter(
            ManagerAdapterId::Dnf,
            dnf_cache(10_000, package),
            &[],
        ));
        assert_eq!(full.warnings, []);
        assert_eq!(full.proposals[0].count, ManagerCount::Exact(10_000));

        let duplicate = |index| package(index % 4000);
        let ignored = |index| format!("note-{index}.txt");
        for (paths, file_facts) in [
            (dnf_cache(12_000, package), 10_000),
            (dnf_cache(12_000, duplicate), 10_000),
            (dnf_cache(12_000, ignored), 0),
        ] {
            let inventory =
                ManagerInventory::new(vec![adapter(ManagerAdapterId::Dnf, paths.clone(), &[])]);
            let cancel = CancelToken::new();
            let discovery = inventory.discover(&cancel).unwrap().remove(0);
            assert!(discovery.proposals.is_empty());
            assert_eq!(discovery.warnings[0].code, "manager-failed");
            assert_eq!(*paths.facts_calls.lock().unwrap(), file_facts + 3);
            let error = inventory
                .preview(
                    ManagerActionId::DnfCleanPackages,
                    &ManagerParameters::new(),
                    &cancel,
                )
                .unwrap_err()
                .to_string();
            for part in [
                "dnf.clean-packages",
                "10000",
                "/var/cache/libdnf5/repository-2/packages",
                "disktop scan",
            ] {
                assert!(error.contains(part));
                assert!(discovery.warnings[0].message.contains(part));
            }
        }
    }

    #[test]
    fn a_reviewed_file_is_skipped_when_gone_and_failed_when_left_behind() {
        let apt = adapter(
            ManagerAdapterId::Apt,
            files(APT, &[("b_1_all.deb", 1)]),
            &[],
        );
        let scope = scope(ManagerActionId::AptClean, &["a_1_all.deb", "b_1_all.deb"]);
        let preflight = apt.preflight(&scope, &CancelToken::new()).unwrap();
        assert_eq!(preflight.refusal, None);
        assert!(preflight.skipped.keys().eq(&[0]));

        let verification = apt.verify(&scope, &BTreeSet::from([0, 1]), &[]).unwrap();
        assert_eq!(
            outcomes(&verification),
            [VerdictOutcome::Completed, VerdictOutcome::Failed]
        );
        assert_eq!(verification.checks[0].outcome, VerificationOutcome::Failed);
    }
}
