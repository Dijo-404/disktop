use std::sync::Arc;

use disktop_core::CancelToken;
use disktop_core::ports::providers::{ToolOutput, ToolPort};

use crate::process::{DEFAULT_LIMITS, run_fixed_command, unanswered};

const DANGLING_IMAGES: &[&str] = &[
    "image",
    "ls",
    "--filter",
    "dangling=true",
    "--no-trunc",
    "--format",
    "{{.ID}}\t{{.Size}}",
];
const STOPPED_CONTAINERS: &[&str] = &[
    "container",
    "ls",
    "--all",
    "--filter",
    "status=exited",
    "--filter",
    "status=created",
    "--no-trunc",
    "--format",
    "{{.ID}}\t{{.State}}",
];

const FIXED_QUERIES: &[(&str, &[&[&str]])] = &[
    ("apt-get", &[]),
    ("btrfs", &[&["subvolume", "list", "/"]]),
    (
        "docker",
        &[
            DANGLING_IMAGES,
            STOPPED_CONTAINERS,
            &[
                "volume",
                "ls",
                "--filter",
                "dangling=true",
                "--format",
                "{{.Name}}",
            ],
            &[
                "volume",
                "ls",
                "--filter",
                "dangling=true",
                "--filter",
                "label=com.docker.volume.anonymous",
                "--format",
                "{{.Name}}",
            ],
            &["system", "df", "--format", "{{json .}}"],
        ],
    ),
    (
        "dpkg-query",
        &[
            &["-W", "-f=${Package}\t${Installed-Size}\t${Status}\n"],
            &["-W", "-f=${Package}\t${Status}\t${Installed-Size}\n"],
        ],
    ),
    (
        "flatpak",
        &[
            &["list", "--columns=application,size,origin"],
            &["list", "--user", "--columns=ref"],
            &["list", "--system", "--columns=ref"],
        ],
    ),
    ("journalctl", &[&["--disk-usage"]]),
    ("lsof", &[&["-v"], &["+L1", "-F", "pcnskDi"]]),
    ("npm", &[&["ls", "-g", "--depth=0", "--json"]]),
    ("pacman", &[&["-Qi"], &["-Q"]]),
    ("pip", &[&["list", "--format=json"]]),
    ("pip3", &[&["list", "--format=json"]]),
    (
        "podman",
        &[
            DANGLING_IMAGES,
            STOPPED_CONTAINERS,
            &[
                "volume",
                "ls",
                "--filter",
                "dangling=true",
                "--format",
                "{{.Name}}\t{{.Anonymous}}",
            ],
        ],
    ),
    (
        "rpm",
        &[
            &["-qa", "--qf", "%{NAME}\t%{SIZE}\n"],
            &[
                "-qa",
                "--qf",
                "%{NAME}\t%{VERSION}-%{RELEASE}.%{ARCH}\t%{SIZE}\n",
            ],
        ],
    ),
    ("smartctl", &[&["--scan", "-j"]]),
    ("snap", &[&["list"], &["list", "--all"]]),
    (
        "systemd-tmpfiles",
        &[
            &["--user", "--clean", "--dry-run"],
            &["--clean", "--dry-run"],
            &[
                "--clean",
                "--dry-run",
                "--prefix=/var/crash",
                "--prefix=/var/lib/systemd/coredump",
            ],
        ],
    ),
    (
        "zfs",
        &[&["list", "-H", "-p", "-t", "snapshot", "-o", "name,used"]],
    ),
];

pub fn is_allowed_query(name: &str, arguments: &[&str]) -> bool {
    let named = |allowed: fn(&str) -> bool, packages: &[&str]| {
        !packages.is_empty() && packages.iter().all(|package| allowed(package))
    };
    match (name, arguments) {
        ("apt-get", ["-s", "purge", packages @ ..]) => named(is_kernel_package, packages),
        ("rpm", ["-e", "--test", "--", packages @ ..]) => named(is_kernel_rpm, packages),
        ("smartctl", ["-H", "-A", "-j", device]) => is_device(device),
        _ => FIXED_QUERIES
            .iter()
            .any(|(tool, queries)| *tool == name && queries.contains(&arguments)),
    }
}

fn is_kernel_package(name: &str) -> bool {
    name.strip_prefix("linux-").is_some_and(|rest| {
        rest.len() <= 128
            && rest.starts_with(|first: char| first.is_ascii_lowercase() || first.is_ascii_digit())
            && rest
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'+' | b'-'))
    })
}

fn is_kernel_rpm(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("kernel") else {
        return false;
    };
    rest.match_indices('-').any(|(dash, _)| {
        let (flavour, version) = (&rest[..dash], &rest[dash + 1..]);
        flavour
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
            && version.len() <= 128
            && version.starts_with(|first: char| first.is_ascii_digit())
            && version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
    })
}

fn is_device(path: &str) -> bool {
    path.strip_prefix("/dev/").is_some_and(|rest| {
        rest.split('/').all(|segment| {
            segment.starts_with(|first: char| first.is_ascii_alphanumeric() || first == '_')
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.:+-".contains(&byte))
        })
    })
}

struct AllowedTools<R>(R);

pub fn create_tool_port() -> Arc<dyn ToolPort> {
    Arc::new(AllowedTools(
        |name: &str, arguments: &[&str], cancel: &CancelToken| {
            run_fixed_command(name, arguments, DEFAULT_LIMITS, cancel)
        },
    ))
}

impl<R> ToolPort for AllowedTools<R>
where
    R: Fn(&str, &[&str], &CancelToken) -> ToolOutput + Send + Sync,
{
    fn run(&self, name: &str, arguments: &[&str], cancel: &CancelToken) -> ToolOutput {
        if !FIXED_QUERIES.iter().any(|(tool, _)| *tool == name) {
            return unanswered(format!(
                "'{name}' is not a tool Disktop runs. Add it to the allowlist in crates/platform/src/tools.rs to change that."
            ));
        }
        if !is_allowed_query(name, arguments) {
            let asked: Vec<_> = std::iter::once(name)
                .chain(arguments.iter().copied().take(2))
                .collect();
            return unanswered(format!(
                "'{}' is not a query Disktop runs.",
                asked.join(" ")
            ));
        }
        (self.0)(name, arguments, cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::resolve_trusted_executable;
    use disktop_core::domain::models::CapabilityStatus;
    use std::sync::Mutex;

    fn answered(name: &str, arguments: &[&str]) -> Result<Vec<String>, String> {
        let calls = Mutex::new(Vec::new());
        let port = AllowedTools(|name: &str, arguments: &[&str], _: &CancelToken| {
            let mut call = vec![name.to_owned()];
            call.extend(arguments.iter().map(|argument| (*argument).to_owned()));
            calls.lock().unwrap().push(call);
            ToolOutput {
                stdout: "ok\n".into(),
                stderr: "why\n".into(),
                exit_code: Some(1),
                ..unanswered("failed".into())
            }
        });
        let outcome = port.run(name, arguments, &CancelToken::new());
        let call = calls.lock().unwrap().pop();
        assert_eq!(outcome.capability.status, CapabilityStatus::MissingTool);
        match call {
            Some(call) => {
                assert_eq!(
                    (outcome.stdout.as_str(), outcome.stderr.as_str()),
                    ("ok\n", "why\n")
                );
                assert_eq!(outcome.exit_code, Some(1));
                Ok(call)
            }
            None => {
                assert_eq!((outcome.stdout.as_str(), outcome.exit_code), ("", None));
                Err(outcome.capability.explanation)
            }
        }
    }

    #[test]
    fn an_unlisted_tool_is_refused_without_being_run() {
        let refusal = answered("curl", &["https://example.invalid"]).unwrap_err();
        assert!(refusal.starts_with("'curl' is not a tool Disktop runs"));
    }

    #[test]
    fn an_allowed_query_runs_with_exactly_its_arguments() {
        for (name, arguments) in [
            ("smartctl", &["-H", "-A", "-j", "/dev/nvme0n1"] as &[&str]),
            (
                "apt-get",
                &[
                    "-s",
                    "purge",
                    "linux-image-6.8.0-40-generic",
                    "linux-headers-6.8.0-40",
                ],
            ),
            (
                "rpm",
                &["-e", "--test", "--", "kernel-core-6.10.6-200.fc40.x86_64"],
            ),
        ]
        .into_iter()
        .chain(
            FIXED_QUERIES
                .iter()
                .flat_map(|(name, queries)| queries.iter().map(|query| (*name, *query))),
        ) {
            let call = answered(name, arguments).unwrap();
            assert_eq!(call[0], name);
            assert_eq!(call[1..], *arguments);
        }
    }

    #[test]
    fn every_listed_name_can_be_resolved() {
        for (name, _) in FIXED_QUERIES {
            let plain =
                |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
            assert!(name.bytes().all(plain), "{name}");
        }
    }

    #[test]
    fn a_listed_tool_asked_to_change_something_is_refused() {
        for (name, arguments) in [
            (
                "journalctl",
                &["--disk-usage", "--vacuum-size=1"] as &[&str],
            ),
            ("journalctl", &["--vacuum-time=1s"]),
            ("flatpak", &["uninstall", "--unused", "-y"]),
            ("pacman", &["-Rns", "linux"]),
            ("snap", &["remove", "core20"]),
            ("smartctl", &["-s", "off", "/dev/sda"]),
            ("smartctl", &["-H", "-A", "-j", "--smart=off"]),
            ("smartctl", &["-H", "-A", "-j", "/dev/../etc/shadow"]),
            ("smartctl", &["-H", "-A", "-j", "/dev/sda/../../etc/shadow"]),
            ("smartctl", &["-H", "-A", "-j", "/dev/./sda"]),
            ("smartctl", &["-H", "-A", "-j", "/dev/sda/.."]),
            ("smartctl", &["-H", "-A", "-j", "/dev//sda"]),
            ("smartctl", &["-H", "-A", "-j", "/dev/"]),
            ("apt-get", &["-s", "purge"]),
            (
                "apt-get",
                &["-s", "purge", "linux-image-6.8.0-40-generic", "-y"],
            ),
            ("apt-get", &["purge", "linux-image-6.8.0-40-generic"]),
            ("rpm", &["-e", "--", "kernel-core-6.10.6-200.fc40.x86_64"]),
            ("rpm", &["-e", "--test", "--", "bash-5.2"]),
            ("rpm", &["-e", "--test", "--", "kernel-core"]),
            ("lsof", &[]),
        ] {
            let refusal = answered(name, arguments).unwrap_err();
            assert!(
                refusal.ends_with("is not a query Disktop runs."),
                "{refusal}"
            );
        }
    }

    #[test]
    fn device_names_with_punctuation_are_devices() {
        for device in [
            "/dev/sda",
            "/dev/disk/by-id/nvme-Example_SSD_1TB_S1234",
            "/dev/mapper/luks-0a1b",
        ] {
            assert!(is_device(device), "{device}");
        }
    }

    #[test]
    fn the_real_port_runs_the_system_tool() {
        let outcome = create_tool_port().run("journalctl", &["--disk-usage"], &CancelToken::new());
        let installed = resolve_trusted_executable("journalctl").is_some();
        assert_eq!(
            outcome.capability.explanation.contains("was not found"),
            !installed
        );
    }
}
