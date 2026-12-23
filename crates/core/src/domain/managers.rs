use std::collections::{BTreeMap, HashSet};

use super::actions::is_lowercase_hex;
use super::errors::{Error, Result};
use super::models::Bytes;
use super::paths::sanitize_text;

crate::string_enum!(ManagerAdapterId {
    Apt => "apt",
    Dnf => "dnf",
    Pacman => "pacman",
    Journald => "journald",
    Snap => "snap",
    Flatpak => "flatpak",
    Docker => "docker",
    Podman => "podman",
    Kernels => "kernels",
    Tmpfiles => "tmpfiles",
});

crate::string_enum!(ManagerActionId {
    AptClean => "apt.clean",
    DnfCleanPackages => "dnf.clean-packages",
    PacmanCleanUninstalled => "pacman.clean-uninstalled",
    JournaldVacuum => "journald.vacuum",
    SnapRemoveDisabled => "snap.remove-disabled",
    FlatpakRemoveUnusedUser => "flatpak.remove-unused-user",
    FlatpakRemoveUnusedSystem => "flatpak.remove-unused-system",
    DockerRemoveDanglingImages => "docker.remove-dangling-images",
    DockerRemoveStoppedContainers => "docker.remove-stopped-containers",
    DockerRemoveAnonymousVolumes => "docker.remove-anonymous-volumes",
    DockerPruneBuildCache => "docker.prune-build-cache",
    PodmanRemoveDanglingImages => "podman.remove-dangling-images",
    PodmanRemoveStoppedContainers => "podman.remove-stopped-containers",
    PodmanRemoveAnonymousVolumes => "podman.remove-anonymous-volumes",
    KernelsDpkgPurge => "kernels.dpkg-purge",
    KernelsRpmErase => "kernels.rpm-erase",
    TmpfilesCleanSystem => "tmpfiles.clean-system",
    TmpfilesCleanUser => "tmpfiles.clean-user",
    TmpfilesCleanCrash => "tmpfiles.clean-crash",
});

crate::string_enum!(ManagerPrivilege {
    User => "user",
    Root => "root",
});

crate::string_enum!(ManagerPreview {
    Listed => "listed",
    Simulated => "simulated",
    None => "none",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagerCommand {
    pub tool: String,
    pub arguments: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagerItem {
    pub id: String,
    pub bytes: Option<Bytes>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagerCount {
    Exact(u64),
    Estimated(u64),
    Unknown,
}

pub type Pattern = fn(&str) -> bool;
pub type ManagerParameters = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagerScope {
    pub action: ManagerActionId,
    pub adapter: ManagerAdapterId,
    pub privilege: ManagerPrivilege,
    pub parameters: ManagerParameters,
    pub items: Vec<ManagerItem>,
    pub commands: Vec<ManagerCommand>,
    pub per_item: bool,
    pub count: ManagerCount,
    pub estimated_bytes: Option<Bytes>,
    pub preview: ManagerPreview,
}

impl ManagerScope {
    pub fn describe(&self) -> String {
        let commands: Vec<String> = self
            .commands
            .iter()
            .map(|command| describe_command(command, self.privilege))
            .collect();
        commands.join("; ")
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ManagerActionSpec {
    pub action: ManagerActionId,
    pub adapter: ManagerAdapterId,
    pub privilege: ManagerPrivilege,
    pub per_item: bool,
    pub needs_items: bool,
    pub item_pattern: Option<Pattern>,
    pub max_items: usize,
    pub parameter_patterns: &'static [(&'static str, Pattern)],
    pub summary: &'static str,
    pub warnings: &'static [&'static str],
    pub regeneration_cost: Option<&'static str>,
    pub commands: fn(&[ManagerItem], &ManagerParameters) -> Vec<ManagerCommand>,
}

pub const MANAGER_TOOLS: &[&str] = &[
    "apt-get",
    "dpkg",
    "dnf",
    "rpm",
    "pacman",
    "journalctl",
    "snap",
    "flatpak",
    "docker",
    "podman",
    "systemd-tmpfiles",
];

const CONTAINER_WARNING: &str =
    "Docker and Podman refuse to remove anything still in use; Disktop does not force them.";
const FLATPAK_WARNING: &str =
    "Flatpak decides what is unused; Disktop reports what it removed afterwards.";
const FLATPAK_COST: &str = "Installed again when an application that needs one is installed.";
const KERNEL_COST: &str =
    "Reinstalled from the distribution's repositories, if they still carry that version.";

fn command<'a>(tool: &str, arguments: impl IntoIterator<Item = &'a str>) -> ManagerCommand {
    ManagerCommand {
        tool: tool.into(),
        arguments: arguments.into_iter().map(Into::into).collect(),
    }
}

fn fixed(tool: &str, arguments: &[&str]) -> Vec<ManagerCommand> {
    vec![command(tool, arguments.iter().copied())]
}

fn with_items(tool: &str, prefix: &[&str], items: &[ManagerItem]) -> Vec<ManagerCommand> {
    let ids = items.iter().map(|item| item.id.as_str());
    vec![command(tool, prefix.iter().copied().chain(ids))]
}

fn each_item(tool: &str, prefix: &[&str], items: &[ManagerItem]) -> Vec<ManagerCommand> {
    items
        .chunks(1)
        .flat_map(|item| with_items(tool, prefix, item))
        .collect()
}

fn is_bounded_name(text: &str, first_extra: &[u8], rest_extra: &[u8], max_rest: usize) -> bool {
    let allowed = |byte: u8, extra: &[u8]| byte.is_ascii_alphanumeric() || extra.contains(&byte);
    match text.as_bytes() {
        [first, rest @ ..] => {
            allowed(*first, first_extra)
                && rest.len() <= max_rest
                && rest.iter().all(|byte| allowed(*byte, rest_extra))
        }
        [] => false,
    }
}

fn has_uppercase(text: &str) -> bool {
    text.bytes().any(|byte| byte.is_ascii_uppercase())
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_image_id(id: &str) -> bool {
    id.strip_prefix("sha256:").is_some_and(is_hex_id)
}

fn is_hex_id(id: &str) -> bool {
    is_lowercase_hex(id, 64)
}

fn is_deb_file(id: &str) -> bool {
    id.strip_suffix(".deb")
        .is_some_and(|stem| is_bounded_name(stem, b"", b"+._~%:-", 254))
}

fn is_rpm_file(id: &str) -> bool {
    id.strip_suffix(".rpm")
        .is_some_and(|stem| is_bounded_name(stem, b"", b"+._~:-", 254))
}

fn is_pacman_file(id: &str) -> bool {
    let compressed = || {
        let (archive, extension) = id.rsplit_once('.')?;
        let known = !has_uppercase(extension) && is_bounded_name(extension, b"", b"", usize::MAX);
        known.then_some(archive)?.strip_suffix(".pkg.tar")
    };
    id.strip_suffix(".pkg.tar")
        .or_else(compressed)
        .is_some_and(|stem| is_bounded_name(stem, b"@_+", b"@._+:-", 254))
}

fn is_snap_revision(id: &str) -> bool {
    id.split_once('=').is_some_and(|(name, revision)| {
        !has_uppercase(name)
            && is_bounded_name(name, b"", b"-", 39)
            && is_digits(revision)
            && revision.len() <= 10
    })
}

fn is_linux_package(id: &str) -> bool {
    !has_uppercase(id)
        && id
            .strip_prefix("linux-")
            .is_some_and(|rest| is_bounded_name(rest, b"", b".+-", 127))
}

fn is_kernel_package(id: &str) -> bool {
    id.strip_prefix("kernel").is_some_and(|rest| {
        rest.match_indices('-').any(|(dash, _)| {
            let (variant, version) = (&rest[..dash], &rest[dash + 1..]);
            variant
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
                && version.starts_with(|first: char| first.is_ascii_digit())
                && is_bounded_name(version, b"", b"._+-", 127)
        })
    })
}

fn is_journal_size(value: &str) -> bool {
    is_digits(value) && !value.starts_with('0') && (7..=16).contains(&value.len())
}

const MANAGER_CHOOSES: ManagerActionSpec = ManagerActionSpec {
    action: ManagerActionId::TmpfilesCleanSystem,
    adapter: ManagerAdapterId::Tmpfiles,
    privilege: ManagerPrivilege::Root,
    per_item: false,
    needs_items: false,
    item_pattern: None,
    max_items: 0,
    parameter_patterns: &[],
    summary: "Remove temporary files the system's tmpfiles.d age rules have retired",
    warnings: &[
        "Only what this system's own tmpfiles.d rules allow is removed; Disktop picks no files.",
    ],
    regeneration_cost: None,
    commands: |_, _| fixed("systemd-tmpfiles", &["--clean"]),
};

const PACKAGE_CACHE: ManagerActionSpec = ManagerActionSpec {
    max_items: 10_000,
    warnings: &[],
    ..MANAGER_CHOOSES
};

const CONTAINER_ITEMS: ManagerActionSpec = ManagerActionSpec {
    privilege: ManagerPrivilege::User,
    per_item: true,
    needs_items: true,
    item_pattern: Some(is_hex_id),
    max_items: 500,
    ..MANAGER_CHOOSES
};

const STOPPED_WARNINGS: &[&str] = &[
    CONTAINER_WARNING,
    "Anything a stopped container wrote outside a volume goes with it.",
];
const VOLUME_WARNINGS: &[&str] = &[
    CONTAINER_WARNING,
    "Only volumes the engine created without a name are selected. A named volume is never part of this.",
];
const IMAGE_COST: Option<&str> = Some("Rebuilt or pulled again when something needs them.");

pub static MANAGER_ACTIONS: &[ManagerActionSpec] = &[
    ManagerActionSpec {
        action: ManagerActionId::AptClean,
        adapter: ManagerAdapterId::Apt,
        item_pattern: Some(is_deb_file),
        summary: "Remove the package files apt downloaded into /var/cache/apt/archives",
        regeneration_cost: Some(
            "apt downloads a package again the next time it installs or upgrades it.",
        ),
        commands: |_, _| fixed("apt-get", &["clean"]),
        ..PACKAGE_CACHE
    },
    ManagerActionSpec {
        action: ManagerActionId::DnfCleanPackages,
        adapter: ManagerAdapterId::Dnf,
        item_pattern: Some(is_rpm_file),
        summary: "Remove the package files dnf keeps in its cache",
        regeneration_cost: Some(
            "dnf downloads a package again the next time it installs or upgrades it.",
        ),
        commands: |_, _| fixed("dnf", &["clean", "packages"]),
        ..PACKAGE_CACHE
    },
    ManagerActionSpec {
        action: ManagerActionId::PacmanCleanUninstalled,
        adapter: ManagerAdapterId::Pacman,
        item_pattern: Some(is_pacman_file),
        summary: "Remove cached pacman packages that are not installed",
        warnings: &[
            "pacman also drops the sync databases of repositories that are no longer configured.",
        ],
        regeneration_cost: Some(
            "A package removed from the cache can no longer be downgraded to without downloading it.",
        ),
        commands: |_, _| fixed("pacman", &["-Sc", "--noconfirm"]),
        ..PACKAGE_CACHE
    },
    ManagerActionSpec {
        action: ManagerActionId::JournaldVacuum,
        adapter: ManagerAdapterId::Journald,
        parameter_patterns: &[("keepBytes", is_journal_size)],
        summary: "Remove archived journal files until the journal is below the size configured to keep",
        warnings: &["The active journal file is never removed; only sealed, archived ones are."],
        regeneration_cost: Some("Log entries in the removed files are gone."),
        commands: |_, parameters| {
            let keep = parameters.get("keepBytes").map_or("", String::as_str);
            fixed("journalctl", &[&format!("--vacuum-size={keep}")])
        },
        ..MANAGER_CHOOSES
    },
    ManagerActionSpec {
        action: ManagerActionId::SnapRemoveDisabled,
        adapter: ManagerAdapterId::Snap,
        per_item: true,
        needs_items: true,
        item_pattern: Some(is_snap_revision),
        max_items: 500,
        summary: "Remove snap revisions that are installed but disabled",
        warnings: &["A removed revision can no longer be reverted to."],
        commands: |items, _| {
            items
                .iter()
                .filter_map(|item| item.id.split_once('='))
                .map(|(name, revision)| {
                    command("snap", ["remove", name, &format!("--revision={revision}")])
                })
                .collect()
        },
        ..MANAGER_CHOOSES
    },
    ManagerActionSpec {
        action: ManagerActionId::FlatpakRemoveUnusedUser,
        adapter: ManagerAdapterId::Flatpak,
        privilege: ManagerPrivilege::User,
        summary: "Remove Flatpak runtimes and extensions no installed application uses, in your own installation",
        warnings: &[FLATPAK_WARNING],
        regeneration_cost: Some(FLATPAK_COST),
        commands: |_, _| {
            fixed(
                "flatpak",
                &["uninstall", "--user", "--unused", "--noninteractive", "-y"],
            )
        },
        ..MANAGER_CHOOSES
    },
    ManagerActionSpec {
        action: ManagerActionId::FlatpakRemoveUnusedSystem,
        adapter: ManagerAdapterId::Flatpak,
        summary: "Remove Flatpak runtimes and extensions no installed application uses, in the system installation",
        warnings: &[FLATPAK_WARNING],
        regeneration_cost: Some(FLATPAK_COST),
        commands: |_, _| {
            fixed(
                "flatpak",
                &[
                    "uninstall",
                    "--system",
                    "--unused",
                    "--noninteractive",
                    "-y",
                ],
            )
        },
        ..MANAGER_CHOOSES
    },
    ManagerActionSpec {
        action: ManagerActionId::DockerRemoveDanglingImages,
        adapter: ManagerAdapterId::Docker,
        item_pattern: Some(is_image_id),
        summary: "Remove Docker images no tag or container refers to",
        warnings: &[CONTAINER_WARNING],
        regeneration_cost: IMAGE_COST,
        commands: |items, _| each_item("docker", &["image", "rm", "--"], items),
        ..CONTAINER_ITEMS
    },
    ManagerActionSpec {
        action: ManagerActionId::DockerRemoveStoppedContainers,
        adapter: ManagerAdapterId::Docker,
        summary: "Remove stopped Docker containers",
        warnings: STOPPED_WARNINGS,
        commands: |items, _| each_item("docker", &["container", "rm", "--"], items),
        ..CONTAINER_ITEMS
    },
    ManagerActionSpec {
        action: ManagerActionId::DockerRemoveAnonymousVolumes,
        adapter: ManagerAdapterId::Docker,
        summary: "Remove anonymous Docker volumes no container uses",
        warnings: VOLUME_WARNINGS,
        commands: |items, _| each_item("docker", &["volume", "rm", "--"], items),
        ..CONTAINER_ITEMS
    },
    ManagerActionSpec {
        action: ManagerActionId::DockerPruneBuildCache,
        adapter: ManagerAdapterId::Docker,
        privilege: ManagerPrivilege::User,
        summary: "Remove Docker build cache no image refers to",
        warnings: &["Only dangling build cache is removed; cache an image still refers to stays."],
        regeneration_cost: Some("The next build that needs those layers builds them again."),
        commands: |_, _| fixed("docker", &["builder", "prune", "--force"]),
        ..MANAGER_CHOOSES
    },
    ManagerActionSpec {
        action: ManagerActionId::PodmanRemoveDanglingImages,
        adapter: ManagerAdapterId::Podman,
        item_pattern: Some(is_image_id),
        summary: "Remove Podman images no tag or container refers to",
        warnings: &[CONTAINER_WARNING],
        regeneration_cost: IMAGE_COST,
        commands: |items, _| each_item("podman", &["image", "rm", "--"], items),
        ..CONTAINER_ITEMS
    },
    ManagerActionSpec {
        action: ManagerActionId::PodmanRemoveStoppedContainers,
        adapter: ManagerAdapterId::Podman,
        summary: "Remove stopped Podman containers",
        warnings: STOPPED_WARNINGS,
        commands: |items, _| each_item("podman", &["container", "rm", "--"], items),
        ..CONTAINER_ITEMS
    },
    ManagerActionSpec {
        action: ManagerActionId::PodmanRemoveAnonymousVolumes,
        adapter: ManagerAdapterId::Podman,
        summary: "Remove anonymous Podman volumes no container uses",
        warnings: VOLUME_WARNINGS,
        commands: |items, _| each_item("podman", &["volume", "rm", "--"], items),
        ..CONTAINER_ITEMS
    },
    ManagerActionSpec {
        action: ManagerActionId::KernelsDpkgPurge,
        adapter: ManagerAdapterId::Kernels,
        needs_items: true,
        item_pattern: Some(is_linux_package),
        max_items: 64,
        summary: "Purge kernel packages that are neither running nor the newest installed",
        warnings: &[
            "dpkg removes exactly these packages and refuses if anything else depends on them; it never removes anything else.",
        ],
        regeneration_cost: Some(KERNEL_COST),
        commands: |items, _| with_items("dpkg", &["--purge"], items),
        ..MANAGER_CHOOSES
    },
    ManagerActionSpec {
        action: ManagerActionId::KernelsRpmErase,
        adapter: ManagerAdapterId::Kernels,
        needs_items: true,
        item_pattern: Some(is_kernel_package),
        max_items: 64,
        summary: "Erase kernel packages that are neither running nor the newest installed",
        warnings: &[
            "rpm removes exactly these packages and refuses if anything else depends on them; it never removes anything else.",
        ],
        regeneration_cost: Some(KERNEL_COST),
        commands: |items, _| with_items("rpm", &["-e", "--"], items),
        ..MANAGER_CHOOSES
    },
    MANAGER_CHOOSES,
    ManagerActionSpec {
        action: ManagerActionId::TmpfilesCleanUser,
        privilege: ManagerPrivilege::User,
        summary: "Remove your temporary files your user tmpfiles.d age rules have retired",
        warnings: &[
            "Only what your own tmpfiles.d rules allow is removed; Disktop picks no files.",
        ],
        commands: |_, _| fixed("systemd-tmpfiles", &["--user", "--clean"]),
        ..MANAGER_CHOOSES
    },
    ManagerActionSpec {
        action: ManagerActionId::TmpfilesCleanCrash,
        summary: "Remove crash reports and core dumps the system's tmpfiles.d age rules have retired",
        warnings: &[
            "Only what this system's own tmpfiles.d age rules allow is removed under /var/crash and /var/lib/systemd/coredump; Disktop picks no files.",
        ],
        regeneration_cost: Some(
            "A core dump is only useful to whoever is debugging the crash that produced it.",
        ),
        commands: |_, _| {
            fixed(
                "systemd-tmpfiles",
                &[
                    "--clean",
                    "--prefix=/var/crash",
                    "--prefix=/var/lib/systemd/coredump",
                ],
            )
        },
        ..MANAGER_CHOOSES
    },
];

impl ManagerActionId {
    pub fn spec(self) -> &'static ManagerActionSpec {
        &MANAGER_ACTIONS[self as usize]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagerScopeInput {
    pub action: ManagerActionId,
    pub items: Vec<ManagerItem>,
    pub parameters: ManagerParameters,
    pub count: ManagerCount,
    pub estimated_bytes: Option<Bytes>,
    pub preview: ManagerPreview,
}

pub fn manager_scope(input: ManagerScopeInput) -> Result<ManagerScope> {
    let spec = input.action.spec();
    check_scope(spec, &input).map_err(Error::Invalid)?;
    Ok(ManagerScope {
        action: spec.action,
        adapter: spec.adapter,
        privilege: spec.privilege,
        commands: (spec.commands)(&input.items, &input.parameters),
        parameters: input.parameters,
        items: input.items,
        per_item: spec.per_item,
        count: input.count,
        estimated_bytes: input.estimated_bytes,
        preview: input.preview,
    })
}

fn check_scope(
    spec: &ManagerActionSpec,
    input: &ManagerScopeInput,
) -> std::result::Result<(), String> {
    let action = spec.action.as_str();
    if input.items.len() > spec.max_items {
        return Err(format!("{action} takes at most {} items", spec.max_items));
    }
    for item in &input.items {
        if !spec.item_pattern.is_some_and(|accepts| accepts(&item.id)) {
            return Err(format!(
                "'{}' is not an item {action} can name",
                sanitize_text(&item.id)
            ));
        }
    }
    let ids: HashSet<&str> = input.items.iter().map(|item| item.id.as_str()).collect();
    if ids.len() != input.items.len() {
        return Err(format!("{action} names the same item twice"));
    }
    if spec.needs_items && input.items.is_empty() {
        return Err(format!("{action} has nothing to act on"));
    }

    let expected: Vec<&str> = spec
        .parameter_patterns
        .iter()
        .map(|(key, _)| *key)
        .collect();
    if !input.parameters.keys().eq(expected.iter()) {
        let expected = if expected.is_empty() {
            "none".into()
        } else {
            expected.join(", ")
        };
        return Err(format!("{action} takes the parameters {expected}"));
    }
    for (key, accepts) in spec.parameter_patterns {
        if !accepts(&input.parameters[*key]) {
            return Err(format!("'{key}' is not a value {action} accepts"));
        }
    }

    match input.count {
        ManagerCount::Exact(count) if count == 0 || count != input.items.len() as u64 => {
            Err("An exact count is the number of reviewed items".into())
        }
        ManagerCount::Estimated(_) | ManagerCount::Unknown if spec.per_item => Err(format!(
            "{action} acts on each reviewed item, so its count is exact"
        )),
        _ => Ok(()),
    }
}

pub fn describe_command(command: &ManagerCommand, privilege: ManagerPrivilege) -> String {
    let sudo = match privilege {
        ManagerPrivilege::Root => "sudo ",
        ManagerPrivilege::User => "",
    };
    sanitize_text(&format!(
        "{sudo}{} {}",
        command.tool,
        command.arguments.join(" ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ManagerActionId::*;

    fn hex(digit: &str) -> String {
        digit.repeat(64)
    }

    fn image(digit: &str) -> String {
        format!("sha256:{}", hex(digit))
    }

    fn scope(
        action: ManagerActionId,
        ids: &[&str],
        parameters: &[(&str, &str)],
        count: ManagerCount,
    ) -> Result<ManagerScope> {
        manager_scope(ManagerScopeInput {
            action,
            items: ids
                .iter()
                .map(|id| ManagerItem {
                    id: (*id).into(),
                    bytes: None,
                })
                .collect(),
            parameters: parameters
                .iter()
                .map(|(key, value)| ((*key).into(), (*value).into()))
                .collect(),
            count,
            estimated_bytes: Some(400_000),
            preview: ManagerPreview::Listed,
        })
    }

    fn sample_item(action: ManagerActionId) -> String {
        match action {
            AptClean => "a_1.0_amd64.deb".into(),
            DnfCleanPackages => "a-1.0-1.fc40.x86_64.rpm".into(),
            PacmanCleanUninstalled => "a-1.0-1-x86_64.pkg.tar.zst".into(),
            SnapRemoveDisabled => "core20=1974".into(),
            DockerRemoveDanglingImages | PodmanRemoveDanglingImages => image("a"),
            KernelsDpkgPurge => "linux-image-6.8.0-40-generic".into(),
            KernelsRpmErase => "kernel-core-6.10.6-200.fc40.x86_64".into(),
            _ => hex("c"),
        }
    }

    #[test]
    fn every_action_runs_exactly_its_own_template() {
        let image = image("a");
        let id = hex("c");
        let expected = [
            (AptClean, "sudo apt-get clean".into()),
            (DnfCleanPackages, "sudo dnf clean packages".into()),
            (PacmanCleanUninstalled, "sudo pacman -Sc --noconfirm".into()),
            (JournaldVacuum, "sudo journalctl --vacuum-size=536870912".into()),
            (SnapRemoveDisabled, "sudo snap remove core20 --revision=1974".into()),
            (FlatpakRemoveUnusedUser, "flatpak uninstall --user --unused --noninteractive -y".into()),
            (FlatpakRemoveUnusedSystem, "sudo flatpak uninstall --system --unused --noninteractive -y".into()),
            (DockerRemoveDanglingImages, format!("docker image rm -- {image}")),
            (DockerRemoveStoppedContainers, format!("docker container rm -- {id}")),
            (DockerRemoveAnonymousVolumes, format!("docker volume rm -- {id}")),
            (DockerPruneBuildCache, "docker builder prune --force".into()),
            (PodmanRemoveDanglingImages, format!("podman image rm -- {image}")),
            (PodmanRemoveStoppedContainers, format!("podman container rm -- {id}")),
            (PodmanRemoveAnonymousVolumes, format!("podman volume rm -- {id}")),
            (KernelsDpkgPurge, "sudo dpkg --purge linux-image-6.8.0-40-generic".into()),
            (KernelsRpmErase, "sudo rpm -e -- kernel-core-6.10.6-200.fc40.x86_64".into()),
            (TmpfilesCleanSystem, "sudo systemd-tmpfiles --clean".into()),
            (TmpfilesCleanUser, "systemd-tmpfiles --user --clean".into()),
            (TmpfilesCleanCrash, "sudo systemd-tmpfiles --clean --prefix=/var/crash --prefix=/var/lib/systemd/coredump".into()),
        ];
        assert_eq!(expected.len(), ManagerActionId::ALL.len());
        assert_eq!(MANAGER_ACTIONS.len(), ManagerActionId::ALL.len());
        for (action, command) in expected {
            let command: String = command;
            let spec = action.spec();
            assert_eq!(spec.action, action);
            assert!(action.as_str().starts_with(spec.adapter.as_str()));
            let item = sample_item(action);
            let ids: &[&str] = if spec.item_pattern.is_some() {
                &[&item]
            } else {
                &[]
            };
            let parameters: &[(&str, &str)] = if action == JournaldVacuum {
                &[("keepBytes", "536870912")]
            } else {
                &[]
            };
            let count = if ids.is_empty() {
                ManagerCount::Unknown
            } else {
                ManagerCount::Exact(1)
            };
            let derived = scope(action, ids, parameters, count).unwrap();
            assert_eq!(derived.describe(), command);
            assert!(MANAGER_TOOLS.contains(&derived.commands[0].tool.as_str()));
        }
    }

    #[test]
    fn a_per_item_action_runs_one_command_per_item_and_a_batch_runs_one() {
        let (first, second) = (image("a"), image("b"));
        let derived = scope(
            DockerRemoveDanglingImages,
            &[&first, &second],
            &[],
            ManagerCount::Exact(2),
        )
        .unwrap();
        assert_eq!(derived.commands.len(), 2);
        assert_eq!(
            derived.commands[1].arguments,
            ["image", "rm", "--", &second]
        );

        let derived = scope(
            KernelsDpkgPurge,
            &["linux-a", "linux-b"],
            &[],
            ManagerCount::Exact(2),
        )
        .unwrap();
        assert_eq!(
            derived.commands[0].arguments,
            ["--purge", "linux-a", "linux-b"]
        );
    }

    #[test]
    fn item_patterns_accept_only_their_own_names() {
        let long = "a".repeat(255);
        let cases = [
            (AptClean, format!("{long}.deb"), true),
            (AptClean, format!("a{long}.deb"), false),
            (AptClean, "curl_8.5.0-2%3a_amd64.deb".into(), true),
            (AptClean, "../../etc/passwd".into(), false),
            (AptClean, ".deb".into(), false),
            (AptClean, "a.deb\n".into(), false),
            (DnfCleanPackages, "a%b.rpm".into(), false),
            (PacmanCleanUninstalled, "a-1:2-1-any.pkg.tar".into(), true),
            (PacmanCleanUninstalled, "@a-1-1-any.pkg.tar.xz".into(), true),
            (
                PacmanCleanUninstalled,
                "a-1-1-any.pkg.tar.zst.sig".into(),
                false,
            ),
            (PacmanCleanUninstalled, "a-1-1-any.pkg.tar.".into(), false),
            (
                PacmanCleanUninstalled,
                "a-1-1-any.pkg.tar.ZST".into(),
                false,
            ),
            (PacmanCleanUninstalled, "-a.pkg.tar.zst".into(), false),
            (SnapRemoveDisabled, "Core20=1974".into(), false),
            (SnapRemoveDisabled, "core20=".into(), false),
            (SnapRemoveDisabled, "core20=12345678901".into(), false),
            (SnapRemoveDisabled, "core20=1=2".into(), false),
            (DockerRemoveStoppedContainers, "--all".into(), false),
            (DockerRemoveStoppedContainers, "-f".into(), false),
            (DockerRemoveStoppedContainers, String::new(), false),
            (DockerRemoveStoppedContainers, hex("A"), false),
            (DockerRemoveDanglingImages, hex("a"), false),
            (KernelsDpkgPurge, "linux-".into(), false),
            (KernelsDpkgPurge, "linux-Image".into(), false),
            (KernelsDpkgPurge, "linuximage".into(), false),
            (KernelsRpmErase, "kernel-6.1".into(), true),
            (KernelsRpmErase, "kernel-core".into(), false),
            (KernelsRpmErase, "kernel-Core-6.1".into(), false),
            (KernelsRpmErase, "bash-5.2".into(), false),
        ];
        for (action, id, valid) in cases {
            let accepts = action.spec().item_pattern.unwrap();
            assert_eq!(accepts(&id), valid, "{} {id:?}", action.as_str());
        }
    }

    #[test]
    fn a_selection_outside_its_action_is_refused() {
        use ManagerCount::{Estimated, Exact, Unknown};
        let image = image("a");
        let deb = "a_1.0_amd64.deb";
        for (action, ids, count) in [
            (AptClean, &["../../etc/passwd"][..], Exact(1)),
            (AptClean, &[deb], Exact(2)),
            (AptClean, &[], Exact(0)),
            (DockerRemoveDanglingImages, &[&image, &image], Exact(2)),
            (DockerRemoveDanglingImages, &[&image], Unknown),
            (DockerRemoveDanglingImages, &[&image], Estimated(1)),
            (SnapRemoveDisabled, &[], Exact(0)),
            (KernelsDpkgPurge, &[], Unknown),
            (FlatpakRemoveUnusedUser, &["x"], Unknown),
        ] {
            assert!(
                scope(action, ids, &[], count).is_err(),
                "{action:?} {ids:?}"
            );
        }
        assert!(scope(AptClean, &[deb], &[], Exact(1)).is_ok());
        assert!(scope(AptClean, &[deb], &[], Estimated(9)).is_ok());
    }

    #[test]
    fn a_parameter_is_checked_and_an_unknown_one_is_refused() {
        for (parameters, valid) in [
            (&[("keepBytes", "536870912")][..], true),
            (&[("keepBytes", "1G")], false),
            (&[("keepBytes", "0536870912")], false),
            (&[("keepBytes", "123456")], false),
            (&[], false),
            (&[("keepBytes", "536870912"), ("extra", "1")], false),
        ] {
            let derived = scope(JournaldVacuum, &[], parameters, ManagerCount::Unknown);
            assert_eq!(derived.is_ok(), valid, "{parameters:?}");
        }
    }

    #[test]
    fn an_action_id_is_recognised_only_when_declared() {
        for (text, expected) in [
            ("apt.clean", Some(AptClean)),
            ("apt.remove-everything", None),
            ("__proto__", None),
        ] {
            assert_eq!(ManagerActionId::parse(text), expected);
        }
    }
}
