use disktop_core::domain::findings::{FindingCategory, SizeBasis, finding_size};
use disktop_core::domain::models::Capability;
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{FindingInput, available, build_finding, child_directories, missing_tool};

const ID: &str = "diagnostic.windows-subsystem";
const VERSION: u32 = 1;
const VERSION_FILE: &str = "/proc/version";
const VERSION_FILE_BYTES: usize = 4096;
const WINDOWS_MOUNT_ROOT: &str = "/mnt";

#[derive(Clone, Copy, Debug, Default)]
pub struct WindowsSubsystemProvider;

impl WindowsSubsystemProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for WindowsSubsystemProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::Diagnostic]
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        let text = environment
            .paths
            .read_text(&RawPath::from_utf8(VERSION_FILE), VERSION_FILE_BYTES)?
            .unwrap_or_default()
            .to_ascii_lowercase();
        Ok(if text.contains("microsoft") || text.contains("wsl") {
            available(format!("{VERSION_FILE} names Microsoft or WSL."))
        } else {
            missing_tool("This is not a Windows Subsystem for Linux machine.")
        })
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let mounts: Vec<String> =
            child_directories(environment, &RawPath::from_utf8(WINDOWS_MOUNT_ROOT))?
                .iter()
                .map(RawPath::display)
                .collect();
        let finding = build_finding(FindingInput {
            slug: "windows-mounts-excluded".into(),
            title: "Windows drives are excluded from scans by default".into(),
            evidence: vec![
                "This machine runs under the Windows Subsystem for Linux.".into(),
                if mounts.is_empty() {
                    format!("Nothing is mounted under {WINDOWS_MOUNT_ROOT} right now.")
                } else {
                    format!("Mounted under {WINDOWS_MOUNT_ROOT}: {}.", mounts.join(", "))
                },
                "Disktop's default excludes skip /mnt/c and /mnt/wsl, so any total you see leaves out what is on the Windows side.".into(),
                "To scan a Windows path, name it, as in 'disktop scan /mnt/c'. To keep these drives in every scan that crosses filesystems, set exclude_windows_mounts = false in the [scan] section of config.toml. Nothing there is offered for cleanup.".into(),
            ],
            size: finding_size(
                None,
                SizeBasis::Unknown,
                "Excluded paths are not measured, which is the point of excluding them.",
            )?,
            active: true,
            ..FindingInput::new(ID, VERSION, FindingCategory::Diagnostic)
        });
        Ok(DiscoveryResult {
            findings: vec![finding],
            warnings: vec![],
            complete: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{Tree, discover, environment, status};
    use disktop_core::domain::models::CapabilityStatus;

    #[test]
    fn only_a_windows_kernel_is_available_and_its_drives_are_stated() {
        let ordinary = Tree::default().file(
            VERSION_FILE,
            "Linux version 6.18.54-1-lts (linux@archlinux)\n",
        );
        assert_eq!(
            status(&WindowsSubsystemProvider, &environment(ordinary)),
            CapabilityStatus::MissingTool
        );

        let windows = Tree::default()
            .file(
                VERSION_FILE,
                "Linux version 5.15.0-Microsoft-standard-WSL2\n",
            )
            .dir("/mnt/c");
        let environment = environment(windows);
        assert_eq!(
            status(&WindowsSubsystemProvider, &environment),
            CapabilityStatus::Available
        );
        let found = discover(&WindowsSubsystemProvider, &environment).findings;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].evidence[1], "Mounted under /mnt: /mnt/c.");
        assert!(found[0].evidence[3].contains("'disktop scan /mnt/c'"));
        assert!(found[0].evidence[3].contains("exclude_windows_mounts = false"));
        assert!(found[0].evidence[3].contains("Nothing there is offered for cleanup"));
        assert!(found[0].available_action_ids.is_empty());
        assert_eq!(found[0].size.basis, SizeBasis::Unknown);
    }
}
