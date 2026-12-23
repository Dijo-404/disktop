use std::collections::BTreeSet;

use disktop_core::domain::findings::{
    Finding, FindingCategory, FindingConfidence, SizeBasis, finding_size,
};
use disktop_core::domain::models::{Bytes, Capability, EntryKind, Warning};
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Error, Result};

use crate::support::{
    FindingInput, available, basename, build_finding, child_directories, exists, missing_tool,
    slug_for_path, under_home,
};

const ID: &str = "storage.virtual-machines";
const VERSION: u32 = 1;

const IMAGE_SUFFIXES: [&str; 8] = [
    ".qcow2", ".vdi", ".vmdk", ".vhd", ".vhdx", ".img", ".raw", ".qed",
];

const IMAGE_ROOTS: [&[&str]; 5] = [
    &["VirtualBox VMs"],
    &[".local", "share", "gnome-boxes", "images"],
    &[".local", "share", "libvirt", "images"],
    &[".local", "share", "containers", "podman-machine"],
    &["VMs"],
];

const SYSTEM_IMAGE_ROOT: &str = "/var/lib/libvirt/images";

#[derive(Clone, Copy, Debug, Default)]
pub struct VirtualMachineProvider;

impl VirtualMachineProvider {
    pub fn new() -> Self {
        Self
    }
}

fn present_roots(environment: &DiscoveryEnvironment) -> Vec<RawPath> {
    IMAGE_ROOTS
        .iter()
        .map(|segments| under_home(environment, segments))
        .chain([RawPath::from_utf8(SYSTEM_IMAGE_ROOT)])
        .filter(|root| exists(environment, root).unwrap_or(true))
        .collect()
}

impl FindingProvider for VirtualMachineProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::VmImage]
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        let roots = present_roots(environment).len();
        Ok(if roots > 0 {
            available(format!("{roots} virtual machine image directories exist."))
        } else {
            missing_tool("No virtual machine image directory exists on this machine.")
        })
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let mut seen = BTreeSet::new();
        let mut findings = Vec::new();
        let mut warnings = Vec::new();

        for root in present_roots(environment) {
            let machines = match child_directories(environment, &root) {
                Ok(machines) => machines,
                Err(error) => {
                    warnings.push(unreadable(&root, &error));
                    continue;
                }
            };
            for directory in std::iter::once(root).chain(machines) {
                if let Err(error) = images_in(environment, &directory, &mut seen, &mut findings) {
                    warnings.push(unreadable(&directory, &error));
                }
            }
        }

        Ok(DiscoveryResult {
            findings,
            complete: warnings.is_empty(),
            warnings,
        })
    }
}

fn unreadable(directory: &RawPath, error: &Error) -> Warning {
    Warning {
        path: Some(directory.clone()),
        ..Warning::new(
            "vm-directory-unreadable",
            format!(
                "{} could not be read, so any disk images in it are not listed: {error}",
                directory.display()
            ),
        )
    }
}

fn images_in(
    environment: &DiscoveryEnvironment,
    directory: &RawPath,
    seen: &mut BTreeSet<RawPath>,
    findings: &mut Vec<Finding>,
) -> Result<()> {
    for entry in environment.paths.list(directory)? {
        if !is_image(&entry) || seen.contains(&entry) {
            continue;
        }
        if let Some(facts) = environment
            .paths
            .facts(&entry)?
            .filter(|facts| facts.kind == EntryKind::File)
        {
            seen.insert(entry.clone());
            findings.push(image_finding(
                entry,
                facts.allocated_bytes,
                facts.apparent_bytes,
            )?);
        }
    }
    Ok(())
}

fn image_finding(path: RawPath, allocated: Bytes, apparent: Bytes) -> Result<Finding> {
    Ok(build_finding(FindingInput {
        slug: slug_for_path(&path),
        title: format!("Disk image {}", basename(&path)),
        evidence: vec![
            if apparent > allocated {
                format!("A sparse image: it claims {apparent} bytes and occupies {allocated}.")
            } else {
                format!("A disk image occupying {allocated} bytes.")
            },
            "Disktop cannot tell whether a guest is using it without privilege, so it is treated as in use."
                .into(),
        ],
        paths: vec![path],
        size: finding_size(
            Some(allocated),
            SizeBasis::Stat,
            &format!("Blocks on disk from one stat call; the image claims {apparent} bytes."),
        )?,
        confidence: FindingConfidence::Uncertain,
        active: true,
        ..FindingInput::new(ID, VERSION, FindingCategory::VmImage)
    }))
}

fn is_image(path: &RawPath) -> bool {
    let name = basename(path).to_lowercase();
    IMAGE_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{Tree, at, codes, discover, displays, environment, status};
    use disktop_core::domain::models::CapabilityStatus;

    const BOXES: &str = "/h/.local/share/gnome-boxes/images";

    #[test]
    fn a_sparse_image_reports_both_numbers_and_is_treated_as_in_use() {
        let image = format!("{BOXES}/fedora.QCOW2");
        let tree = Tree::default()
            .file(&image, "")
            .edit(&image, |facts| facts.apparent_bytes = 67_108_864)
            .file(&format!("{BOXES}/notes.txt"), "not an image")
            .file("/h/VirtualBox VMs/build/build.vdi", "vvvv")
            .dir("/h/VMs/directory.img");
        let result = discover(&VirtualMachineProvider, &environment(tree));
        assert!(result.complete && result.warnings.is_empty());
        assert_eq!(result.findings.len(), 2);
        let sparse = at(&result.findings, &image);
        assert_eq!(sparse.size.bytes, Some(0));
        assert_eq!(sparse.size.basis, SizeBasis::Stat);
        assert!(sparse.size.explanation.contains("claims 67108864"));
        assert!(sparse.evidence[0].starts_with("A sparse image"));
        assert_eq!(sparse.confidence, FindingConfidence::Uncertain);
        assert!(sparse.active && sparse.available_action_ids.is_empty());
        let full = at(&result.findings, "/h/VirtualBox VMs/build/build.vdi");
        assert_eq!(full.evidence[0], "A disk image occupying 4 bytes.");
    }

    #[test]
    fn an_unreadable_directory_hides_only_itself() {
        for denied in [SYSTEM_IMAGE_ROOT, "/var/lib/libvirt", "/h/VMs/locked"] {
            let tree = Tree::default()
                .file("/h/VMs/a.qcow2", "a")
                .file("/h/VMs/locked/b.qcow2", "b")
                .file("/h/VMs/open/c.qcow2", "c")
                .file(&format!("{SYSTEM_IMAGE_ROOT}/d.qcow2"), "d")
                .deny(denied);
            let environment = environment(tree);
            assert_eq!(
                status(&VirtualMachineProvider, &environment),
                CapabilityStatus::Available
            );
            let result = discover(&VirtualMachineProvider, &environment);
            assert!(!result.complete);
            assert_eq!(codes(&result), ["vm-directory-unreadable"]);
            assert!(result.warnings[0].path.is_some());
            let found = displays(&result.findings);
            assert_eq!(found.len(), 3, "{denied}: {found:?}");
            assert!(found.contains(&"/h/VMs/open/c.qcow2".into()));
        }
    }

    #[test]
    fn no_image_directory_is_a_missing_tool() {
        assert_eq!(
            status(&VirtualMachineProvider, &environment(Tree::default())),
            CapabilityStatus::MissingTool
        );
    }
}
