use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::sync::Arc;

use disktop_core::domain::managers::{
    ManagerActionId, ManagerAdapterId, ManagerCount, ManagerItem, ManagerParameters,
    ManagerPreview, ManagerScope,
};
use disktop_core::domain::models::Bytes;
use disktop_core::domain::paths::sanitize_text;
use disktop_core::ports::managers::{
    BytesBasis, CommandRun, ManagerAdapter, ManagerDiscovery, ManagerPreviewOutcome,
    ManagerProposal, ManagerVerification, PreflightResult,
};
use disktop_core::ports::providers::ToolPort;
use disktop_core::{CancelToken, Result};

use super::support::{
    Installed, ask, check, discovered, is_available, listed_again, missing, preview_from, proposal,
    refusal, total_bytes,
};

pub struct KernelPorts {
    pub tools: Arc<dyn ToolPort>,
    pub running_release: Arc<dyn Fn() -> String + Send + Sync>,
    pub installed: Installed,
    pub kernel_releases: Arc<dyn Fn() -> Result<BTreeSet<String>> + Send + Sync>,
}

pub struct KernelAdapter {
    ports: KernelPorts,
}

struct KernelPackage {
    name: String,
    release: String,
    bytes: Option<Bytes>,
}

#[derive(Clone, Copy)]
enum Family {
    Debian,
    Fedora,
}

const DPKG_FORMAT: &str = "-f=${Package}\t${Status}\t${Installed-Size}\n";
const RPM_FORMAT: &str = "%{NAME}\t%{VERSION}-%{RELEASE}.%{ARCH}\t%{SIZE}\n";
const DEBIAN_PREFIXES: [&str; 5] = [
    "linux-image-unsigned-",
    "linux-image-",
    "linux-modules-extra-",
    "linux-modules-",
    "linux-headers-",
];
const FEDORA_NAMES: [&str; 8] = [
    "kernel",
    "kernel-core",
    "kernel-modules",
    "kernel-modules-core",
    "kernel-modules-extra",
    "kernel-modules-internal",
    "kernel-devel",
    "kernel-devel-matched",
];

fn normalize_release(release: &str) -> &str {
    let mut release = release;
    while let Some(shorter) = ["-unsigned", "-dbgsym", "-dbg"]
        .iter()
        .find_map(|suffix| release.strip_suffix(suffix))
    {
        release = shorter;
    }
    release
}

fn compare_releases(left: &str, right: &str) -> Ordering {
    let numbers = |release: &str| -> Vec<u64> {
        release
            .split(|character: char| !character.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .map(|part| part.parse().unwrap_or(u64::MAX))
            .collect()
    };
    numbers(left)
        .cmp(&numbers(right))
        .then_with(|| left.cmp(right))
}

fn without_flavour(release: &str) -> &str {
    match release.rsplit_once('-') {
        Some((base, flavour))
            if flavour.starts_with(|first: char| first.is_ascii_lowercase())
                && flavour
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()) =>
        {
            base
        }
        _ => release,
    }
}

fn debian_package(line: &str) -> Option<KernelPackage> {
    let mut fields = line.split('\t');
    let name = fields.next()?;
    if fields.next()? != "install ok installed" {
        return None;
    }
    let release = DEBIAN_PREFIXES.iter().find_map(|prefix| {
        name.strip_prefix(prefix)
            .filter(|rest| rest.starts_with(|first: char| first.is_ascii_digit()))
    })?;
    let kibibytes: Option<Bytes> = fields.next().and_then(|size| size.parse().ok());
    Some(KernelPackage {
        name: name.into(),
        release: normalize_release(release).into(),
        bytes: kibibytes.map(|size| size.saturating_mul(1024)),
    })
}

fn fedora_package(line: &str) -> Option<KernelPackage> {
    let mut fields = line.split('\t');
    let name = fields.next().filter(|name| FEDORA_NAMES.contains(name))?;
    let release = fields.next()?;
    Some(KernelPackage {
        name: format!("{name}-{release}"),
        release: release.into(),
        bytes: fields.next().and_then(|size| size.parse().ok()),
    })
}

fn select(
    packages: Vec<KernelPackage>,
    running: &str,
    verified: &BTreeSet<String>,
) -> Vec<KernelPackage> {
    let is_headers = |package: &KernelPackage| package.name.starts_with("linux-headers-");
    let releases: BTreeSet<String> = packages
        .iter()
        .filter(|package| !is_headers(package) && verified.contains(&package.release))
        .map(|package| package.release.clone())
        .collect();
    let newest = releases
        .iter()
        .max_by(|left, right| compare_releases(left, right));
    let Some(newest) = newest.filter(|_| releases.len() >= 2) else {
        return vec![];
    };
    let kept = [running, newest.as_str()];
    let mut selected: Vec<KernelPackage> = packages
        .into_iter()
        .filter(|package| {
            let release = package.release.as_str();
            if kept.contains(&release) {
                return false;
            }
            releases.contains(release)
                || is_headers(package)
                    && kept.iter().all(|kept| without_flavour(kept) != release)
                    && releases
                        .iter()
                        .any(|candidate| without_flavour(candidate) == release)
        })
        .collect();
    selected.sort_by(|left, right| left.name.cmp(&right.name));
    selected
}

impl Family {
    fn action(self) -> ManagerActionId {
        match self {
            Self::Debian => ManagerActionId::KernelsDpkgPurge,
            Self::Fedora => ManagerActionId::KernelsRpmErase,
        }
    }

    fn list(
        self,
        tools: &dyn ToolPort,
        cancel: &CancelToken,
    ) -> Result<Option<Vec<KernelPackage>>> {
        type Parse = fn(&str) -> Option<KernelPackage>;
        let (tool, arguments, parse): (_, &[&str], Parse) = match self {
            Self::Debian => ("dpkg-query", &["-W", DPKG_FORMAT], debian_package),
            Self::Fedora => ("rpm", &["-qa", "--qf", RPM_FORMAT], fedora_package),
        };
        let answer = ask(tools, tool, arguments, cancel)?;
        Ok(is_available(&answer).then(|| answer.stdout.split('\n').filter_map(parse).collect()))
    }

    fn simulate(
        self,
        tools: &dyn ToolPort,
        names: &[&str],
        cancel: &CancelToken,
    ) -> Result<Option<Vec<String>>> {
        let (tool, prefix): (_, &[&str]) = match self {
            Self::Debian => ("apt-get", &["-s", "purge"]),
            Self::Fedora => ("rpm", &["-e", "--test", "--"]),
        };
        let answer = ask(tools, tool, &[prefix, names].concat(), cancel)?;
        Ok(match self {
            Self::Debian => is_available(&answer).then(|| {
                answer
                    .stdout
                    .lines()
                    .filter_map(|line| {
                        line.strip_prefix("Purg ")
                            .or_else(|| line.strip_prefix("Remv "))?
                            .split_whitespace()
                            .next()
                    })
                    .filter(|name| !names.contains(name))
                    .map(Into::into)
                    .collect()
            }),
            Self::Fedora if is_available(&answer) && answer.stderr.trim().is_empty() => {
                Some(vec![])
            }
            Self::Fedora => answer
                .stderr
                .contains("Failed dependencies")
                .then(|| vec!["something that depends on them".into()]),
        })
    }
}

impl KernelAdapter {
    pub fn new(ports: KernelPorts) -> Self {
        Self { ports }
    }

    fn family(&self) -> std::result::Result<Family, &'static str> {
        let installed = &self.ports.installed;
        if installed("dpkg-query") && installed("dpkg") {
            Ok(Family::Debian)
        } else if installed("rpm") {
            Ok(Family::Fedora)
        } else if installed("pacman") {
            Err(
                "pacman keeps one version of each kernel package, so there are no old kernels to remove.",
            )
        } else {
            Err(
                "Neither dpkg nor rpm is installed, so Disktop cannot tell which kernels are packaged here.",
            )
        }
    }
}

impl ManagerAdapter for KernelAdapter {
    fn id(&self) -> ManagerAdapterId {
        ManagerAdapterId::Kernels
    }

    fn discover(&self, cancel: &CancelToken) -> Result<ManagerDiscovery> {
        check(cancel)?;
        let family = match self.family() {
            Ok(family) => family,
            Err(explanation) => return Ok(missing(self.id(), explanation)),
        };
        let tools = &*self.ports.tools;
        let Some(packages) = family.list(tools, cancel)? else {
            return Ok(missing(
                self.id(),
                "The package database could not be read.",
            ));
        };
        let running = (self.ports.running_release)();
        let accepts = family.action().spec().item_pattern;
        let items: Vec<ManagerItem> = select(packages, &running, &(self.ports.kernel_releases)()?)
            .into_iter()
            .filter(|package| accepts.is_some_and(|accepts| accepts(&package.name)))
            .map(|package| ManagerItem {
                id: package.name,
                bytes: package.bytes,
            })
            .collect();
        if items.is_empty() {
            return Ok(discovered(
                self.id(),
                "Only the running and the newest kernel are installed.",
                vec![],
                vec![],
            ));
        }
        let names: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
        let simulation = family.simulate(tools, &names, cancel)?;
        let outcome = match simulation.as_deref() {
            None => {
                "The package manager could not simulate the removal, so it is not offered.".into()
            }
            Some([]) => "A simulated removal takes exactly these packages and nothing else.".into(),
            Some(extra) => format!(
                "Removing these would also take {}, so it is not offered.",
                sanitize_text(&extra.join(", "))
            ),
        };
        let estimated_bytes = total_bytes(&items);
        let old = ManagerProposal {
            evidence: vec![
                format!(
                    "The running kernel is {}; it and the newest installed one are kept.",
                    sanitize_text(&running)
                ),
                outcome,
            ],
            count: ManagerCount::Exact(items.len() as u64),
            estimated_bytes,
            bytes_basis: estimated_bytes
                .map_or(BytesBasis::Unknown, |_| BytesBasis::ManagerReported),
            preview: ManagerPreview::Simulated,
            offered: simulation.is_some_and(|extra| extra.is_empty()),
            items,
            ..proposal(family.action(), "Old kernels")
        };
        Ok(discovered(
            self.id(),
            "The package database was read.",
            vec![old],
            vec![],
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
        check(cancel)?;
        let running = (self.ports.running_release)();
        let names: Vec<&str> = scope.items.iter().map(|item| item.id.as_str()).collect();
        if names
            .iter()
            .any(|name| name.ends_with(&format!("-{running}")))
        {
            return Ok(refusal(format!(
                "The running kernel, {}, is one of the reviewed packages now.",
                sanitize_text(&running)
            )));
        }
        let family = match self.family() {
            Ok(family) => family,
            Err(explanation) => return Ok(refusal(explanation)),
        };
        let tools = &*self.ports.tools;
        let Some(packages) = family.list(tools, cancel)? else {
            return Ok(refusal(
                "The package database could not be read, so nothing was run.",
            ));
        };
        let current = select(packages, &running, &(self.ports.kernel_releases)()?);
        if let Some(stale) = names
            .iter()
            .find(|name| !current.iter().any(|package| package.name == **name))
        {
            return Ok(refusal(format!(
                "{} is no longer an old kernel here: it may be the running or the newest one now. Nothing was run.",
                sanitize_text(stale)
            )));
        }
        let simulation = family.simulate(tools, &names, cancel)?;
        Ok(if simulation.is_some_and(|extra| extra.is_empty()) {
            PreflightResult::default()
        } else {
            refusal("What removing these would take has changed since review, so nothing was run.")
        })
    }

    fn verify(
        &self,
        scope: &ManagerScope,
        attempted: &BTreeSet<usize>,
        _: &[CommandRun],
    ) -> Result<ManagerVerification> {
        let packages = match self.family() {
            Ok(family) => family.list(&*self.ports.tools, &CancelToken::new())?,
            Err(_) => None,
        };
        let present = packages.map(|packages| {
            packages
                .into_iter()
                .map(|package| package.name)
                .collect::<BTreeSet<_>>()
        });
        Ok(listed_again(
            scope,
            attempted,
            present.as_ref(),
            "the package database",
        ))
    }

    fn space_path(&self, _: &ManagerScope) -> Option<String> {
        Some("/boot".into())
    }
}

#[cfg(test)]
mod tests {
    use super::super::support::testing::{FakeTools, answered, ids, outcomes, refused, scope};
    use super::*;
    use disktop_core::domain::models::CapabilityStatus;
    use disktop_core::ports::managers::VerdictOutcome;

    macro_rules! fixture {
        ($name:literal) => {
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/managers/",
                $name
            ))
        };
    }

    const PACKAGES: &str = fixture!("dpkg-packages.txt");
    const PURGE: &str = fixture!("apt-get-s-purge.txt");
    const RPMS: &str = fixture!("rpm-packages.txt");
    const OLD: [&str; 4] = [
        "linux-headers-6.8.0-40",
        "linux-headers-6.8.0-40-generic",
        "linux-image-6.8.0-40-generic",
        "linux-modules-6.8.0-40-generic",
    ];
    const UBUNTU: [&str; 3] = ["6.8.0-40-generic", "6.8.0-45-generic", "6.8.0-47-generic"];
    const FEDORA: [&str; 3] = [
        "6.10.6-200.fc40.x86_64",
        "6.10.9-200.fc40.x86_64",
        "6.10.12-200.fc40.x86_64",
    ];

    fn adapter(
        tools: FakeTools,
        installed: &'static [&str],
        running: &'static str,
        releases: &'static [&str],
    ) -> KernelAdapter {
        KernelAdapter::new(KernelPorts {
            tools: Arc::new(tools),
            running_release: Arc::new(|| running.into()),
            installed: Arc::new(|tool| installed.contains(&tool)),
            kernel_releases: Arc::new(|| {
                Ok(releases.iter().map(|release| (*release).into()).collect())
            }),
        })
    }

    fn debian(
        packages: impl Into<String>,
        running: &'static str,
        releases: &'static [&str],
        simulation: impl Into<String>,
    ) -> KernelAdapter {
        let (packages, simulation) = (packages.into(), simulation.into());
        let tools = FakeTools::new(move |command, _| {
            if command == format!("dpkg-query -W {DPKG_FORMAT}") {
                Some(answered(&packages))
            } else {
                command
                    .starts_with("apt-get -s purge ")
                    .then(|| answered(&simulation))
            }
        });
        adapter(tools, &["dpkg-query", "dpkg", "apt-get"], running, releases)
    }

    fn fedora(running: &'static str, broken: bool) -> KernelAdapter {
        let tools = FakeTools::new(move |command, _| {
            if command == format!("rpm -qa --qf {RPM_FORMAT}") {
                Some(answered(RPMS))
            } else if broken {
                let stderr =
                    "error: Failed dependencies:\n\tkernel-modules-core is needed by foo\n";
                Some(refused(CapabilityStatus::MissingTool, stderr))
            } else {
                command
                    .starts_with("rpm -e --test -- ")
                    .then(|| answered(""))
            }
        });
        adapter(tools, &["rpm"], running, &FEDORA)
    }

    fn proposals(adapter: &KernelAdapter) -> Vec<ManagerProposal> {
        adapter.discover(&CancelToken::new()).unwrap().proposals
    }

    fn installed(names: &[&str]) -> String {
        names
            .iter()
            .map(|name| format!("{name}\tinstall ok installed\t1000\n"))
            .collect()
    }

    fn purge() -> ManagerScope {
        scope(ManagerActionId::KernelsDpkgPurge, &OLD)
    }

    #[test]
    fn every_package_of_a_kernel_neither_running_nor_newest_is_proposed() {
        let adapter = debian(PACKAGES, "6.8.0-45-generic", &UBUNTU, PURGE);
        let proposal = proposals(&adapter).remove(0);
        assert_eq!(proposal.action, ManagerActionId::KernelsDpkgPurge);
        assert_eq!(ids(&proposal), OLD);
        assert_eq!(proposal.count, ManagerCount::Exact(4));
        assert_eq!(proposal.preview, ManagerPreview::Simulated);
        assert!(proposal.offered);
        assert_eq!(proposal.items[2].bytes, Some(14_660 * 1024));
    }

    #[test]
    fn a_running_kernel_is_kept_even_when_it_is_the_oldest() {
        let simulation = "Purg linux-image-6.8.0-45-generic [6.8.0-45.45]\n";
        let adapter = debian(PACKAGES, "6.8.0-40-generic", &UBUNTU, simulation);
        let proposal = proposals(&adapter).remove(0);
        assert_eq!(proposal.items.len(), 4);
        assert!(ids(&proposal).iter().all(|id| id.contains("6.8.0-45")));
    }

    #[test]
    fn a_removal_that_would_take_more_is_not_offered_and_says_what() {
        let more = format!("{PURGE}Remv linux-image-generic [6.8.0-47.47]\n");
        let adapter = debian(PACKAGES, "6.8.0-45-generic", &UBUNTU, more);
        let proposal = proposals(&adapter).remove(0);
        assert!(!proposal.offered);
        assert!(proposal.evidence[1].contains("linux-image-generic"));
        let preflight = adapter.preflight(&purge(), &CancelToken::new()).unwrap();
        assert!(preflight.refusal.unwrap().contains("changed"));
    }

    #[test]
    fn what_is_not_an_old_kernel_is_never_proposed() {
        for (packages, running, releases, simulation, expected) in [
            (
                &["linux-image-6.8.0-45-generic"][..],
                "6.8.0-45-generic",
                &["6.8.0-45-generic"][..],
                "",
                None,
            ),
            (
                &[
                    "linux-image-6.1.0-15-amd64",
                    "linux-image-6.1.0-18-amd64-unsigned",
                    "linux-image-6.1.0-20-amd64",
                ],
                "6.1.0-18-amd64",
                &["6.1.0-15-amd64", "6.1.0-18-amd64", "6.1.0-20-amd64"],
                "Purg linux-image-6.1.0-15-amd64 [1]\n",
                Some("linux-image-6.1.0-15-amd64"),
            ),
            (
                &[
                    "linux-image-6.1.0-18-amd64",
                    "linux-image-6.1.0-20-amd64",
                    "linux-image-6.1.0-20-amd64-dbg",
                ],
                "6.1.0-18-amd64",
                &["6.1.0-18-amd64", "6.1.0-20-amd64"],
                "",
                None,
            ),
            (
                &[
                    "linux-image-6.1.0-10-amd64",
                    "linux-image-6.1.0-18-amd64",
                    "linux-image-6.1.0-20-amd64",
                ],
                "6.1.0-18-amd64",
                &["6.1.0-18-amd64", "6.1.0-20-amd64"],
                "",
                None,
            ),
        ] {
            let proposals = proposals(&debian(installed(packages), running, releases, simulation));
            let found: Vec<&str> = proposals.iter().flat_map(ids).collect();
            assert_eq!(found, Vec::from_iter(expected));
        }
    }

    #[test]
    fn preflight_refuses_a_kernel_that_is_now_running_or_newest() {
        let running = debian(PACKAGES, "6.8.0-40-generic", &UBUNTU, PURGE);
        let preflight = running.preflight(&purge(), &CancelToken::new()).unwrap();
        assert!(preflight.refusal.unwrap().contains("running kernel"));

        let names = [
            "linux-image-6.8.0-40-generic",
            "linux-image-6.8.0-45-generic",
        ];
        let newest = debian(installed(&names), "6.8.0-40-generic", &UBUNTU, "");
        let reviewed = scope(ManagerActionId::KernelsDpkgPurge, &names[1..]);
        let preflight = newest.preflight(&reviewed, &CancelToken::new()).unwrap();
        assert!(preflight.refusal.unwrap().contains("no longer"));

        let unchanged = debian(PACKAGES, "6.8.0-45-generic", &UBUNTU, PURGE);
        let preflight = unchanged.preflight(&purge(), &CancelToken::new()).unwrap();
        assert_eq!(preflight, PreflightResult::default());
    }

    #[test]
    fn fedora_proposes_rpm_names_unless_something_depends_on_them() {
        let proposal = proposals(&fedora("6.10.9-200.fc40.x86_64", false)).remove(0);
        assert_eq!(proposal.action, ManagerActionId::KernelsRpmErase);
        assert_eq!(
            ids(&proposal),
            [
                "kernel-6.10.6-200.fc40.x86_64",
                "kernel-core-6.10.6-200.fc40.x86_64",
                "kernel-modules-6.10.6-200.fc40.x86_64",
                "kernel-modules-core-6.10.6-200.fc40.x86_64",
            ]
        );
        assert!(proposal.offered);
        assert!(!proposals(&fedora("6.10.12-200.fc40.x86_64", true))[0].offered);
    }

    #[test]
    fn a_machine_without_kernel_packages_says_why() {
        for (tools, reason) in [
            (&["pacman"][..], "pacman keeps one version"),
            (&[], "Neither dpkg nor rpm"),
        ] {
            let adapter = adapter(FakeTools::new(|_, _| None), tools, "6.18.54-1-lts", &[]);
            let discovery = adapter.discover(&CancelToken::new()).unwrap();
            assert_eq!(discovery.capability.status, CapabilityStatus::MissingTool);
            assert!(discovery.capability.explanation.contains(reason));
        }
    }

    #[test]
    fn packages_no_longer_installed_are_verified_gone() {
        let after: Vec<&str> = PACKAGES
            .lines()
            .filter(|line| !line.contains("6.8.0-40"))
            .collect();
        let verification = debian(after.join("\n"), "6.8.0-45-generic", &UBUNTU, "")
            .verify(&purge(), &BTreeSet::from([0, 1, 2, 3]), &[])
            .unwrap();
        assert_eq!(outcomes(&verification), [VerdictOutcome::Completed; 4]);
    }

    #[test]
    fn releases_order_by_their_numbers() {
        for (older, newer) in [
            ("6.8.0-9-generic", "6.8.0-40-generic"),
            ("6.8.0", "6.8.0-1"),
            ("6.10.9-200.fc40.x86_64", "6.10.12-200.fc40.x86_64"),
            ("6.8.0-40-generic", "6.8.0-40-lowlatency"),
        ] {
            assert_eq!(compare_releases(older, newer), Ordering::Less);
        }
        assert_eq!(
            normalize_release("6.1.0-18-amd64-unsigned-dbg"),
            "6.1.0-18-amd64"
        );
        assert_eq!(without_flavour("6.8.0-40-generic"), "6.8.0-40");
        assert_eq!(without_flavour("6.8.0-40"), "6.8.0-40");
    }
}
