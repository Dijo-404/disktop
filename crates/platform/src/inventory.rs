pub mod filesystem_kinds;
pub mod lsblk;
pub mod mountinfo;
pub mod statfs;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::Arc;

use disktop_core::CancelToken;
use disktop_core::domain::models::{
    Capability, CapabilityStatus, DeviceKind, Filesystem, StorageDevice, StorageVolume,
    UnmountedVolume, UnmountedVolumeState, VolumeState, Warning,
};
use disktop_core::domain::paths::{RawPath, is_within};
use disktop_core::ports::inventory::{InventoryPort, InventoryResult};

use crate::process::{CommandOutcome, DEFAULT_LIMITS, run_fixed_command};
use filesystem_kinds::{
    is_loop_image, is_network_filesystem, is_pseudo_filesystem, is_windows_mount,
};
use lsblk::{BlockDevice, LSBLK_ARGUMENTS, device_kind_of, is_memory_backed_device, parse_lsblk};
use mountinfo::{MountEntry, filesystem_id_of, parse_mountinfo};
use statfs::{STATFS_TIMEOUT, StatfsReader, StatfsReading, error_code};

const MOUNTINFO_PATH: &str = "/proc/self/mountinfo";
const VERSION_PATH: &str = "/proc/version";

const SYSTEM_PARTITION_TYPES: &[&str] = &[
    "c12a7328-f81f-11d2-ba4b-00a0c93ec93b",
    "e3c9e316-0b5c-4db8-817d-f92df00215ae",
    "de94bba4-06d1-4d40-a16a-bfd50179d6ac",
    "21686148-6449-6e6f-744e-656564454649",
    "0657fd6d-a4ab-43c4-84e5-0933c84b4f4f",
    "0xef",
    "0x27",
    "0x82",
];

const ENCRYPTED_CONTAINERS: &[&str] = &["crypto_LUKS", "BitLocker"];
const POOL_MEMBER: &str = "zfs_member";

pub trait InventorySources: Send + Sync {
    fn read_mountinfo(&self) -> io::Result<Vec<u8>>;
    fn run_lsblk(&self) -> CommandOutcome;
    fn statfs(&self, mount_point: &RawPath) -> Result<StatfsReading, String>;
    fn is_file(&self, path: &RawPath) -> bool;
    fn detect_windows_subsystem(&self) -> bool;
}

#[derive(Default)]
struct LinuxInventorySources {
    capacity: StatfsReader,
}

impl InventorySources for LinuxInventorySources {
    fn read_mountinfo(&self) -> io::Result<Vec<u8>> {
        std::fs::read(MOUNTINFO_PATH)
    }

    fn run_lsblk(&self) -> CommandOutcome {
        run_fixed_command(
            "lsblk",
            &LSBLK_ARGUMENTS,
            DEFAULT_LIMITS,
            &CancelToken::new(),
        )
    }

    fn statfs(&self, mount_point: &RawPath) -> Result<StatfsReading, String> {
        self.capacity.read(mount_point)
    }

    fn is_file(&self, path: &RawPath) -> bool {
        std::fs::symlink_metadata(path.as_path()).is_ok_and(|facts| !facts.is_dir())
    }

    fn detect_windows_subsystem(&self) -> bool {
        std::fs::read_to_string(VERSION_PATH).is_ok_and(|version| {
            let version = version.to_ascii_lowercase();
            version.contains("microsoft") || version.contains("wsl")
        })
    }
}

pub struct LinuxInventory {
    sources: Arc<dyn InventorySources>,
}

impl Default for LinuxInventory {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxInventory {
    pub fn new() -> Self {
        Self::with_sources(Arc::new(LinuxInventorySources::default()))
    }

    pub fn with_sources(sources: Arc<dyn InventorySources>) -> Self {
        Self { sources }
    }
}

impl InventoryPort for LinuxInventory {
    fn list(&self) -> InventoryResult {
        let sources = &*self.sources;
        let mut warnings = Vec::new();
        let mounts = read_mounts(sources, &mut warnings);
        let file_mounts = file_mounts(sources, &mounts);
        let topology = read_block_devices(sources, &mut warnings);
        let windows_subsystem = sources.detect_windows_subsystem();
        let filesystems = join_filesystems(
            sources,
            &mounts,
            &file_mounts,
            &topology,
            windows_subsystem,
            &mut warnings,
        );
        InventoryResult {
            devices: build_devices(&topology.devices),
            volumes: build_volumes(&mounts, &file_mounts, &topology),
            capability: overall_capability(
                !mounts.is_empty(),
                &topology.capability,
                filesystems.len(),
            ),
            filesystems,
            mount_points: distinct_mount_points(&mounts, &BTreeSet::new()),
            unmounted: find_unmounted(&mounts, &topology),
            warnings,
        }
    }

    fn mount_options_for(&self, path: &RawPath) -> Option<Vec<String>> {
        let mounts = parse_mountinfo(&self.sources.read_mountinfo().ok()?).mounts;
        mounts
            .into_iter()
            .filter(|mount| is_within(mount.mount_point.bytes(), path.bytes()))
            .max_by_key(|mount| mount.mount_point.bytes().len())
            .map(|mount| [mount.options, mount.super_options].concat())
    }
}

fn read_mounts(sources: &dyn InventorySources, warnings: &mut Vec<Warning>) -> Vec<MountEntry> {
    match sources.read_mountinfo() {
        Ok(bytes) => {
            let parsed = parse_mountinfo(&bytes);
            warnings.extend(parsed.warnings);
            parsed.mounts
        }
        Err(error) => {
            warnings.push(Warning::new(
                "mountinfo-unreadable",
                format!(
                    "{MOUNTINFO_PATH} could not be read ({}); no mount or capacity information is available.",
                    error_code(&error)
                ),
            ));
            Vec::new()
        }
    }
}

struct BlockTopology {
    devices: Vec<BlockDevice>,
    by_device_number: BTreeMap<(u32, u32), usize>,
    by_path: BTreeMap<String, usize>,
    by_kernel_name: BTreeMap<String, usize>,
    capability: Capability,
}

impl BlockTopology {
    fn new(devices: Vec<BlockDevice>, capability: Capability) -> Self {
        let mut topology = Self {
            devices: Vec::new(),
            by_device_number: BTreeMap::new(),
            by_path: BTreeMap::new(),
            by_kernel_name: BTreeMap::new(),
            capability,
        };
        for (index, device) in devices.iter().enumerate() {
            if let Some(number) = device.device_number {
                topology.by_device_number.insert(number, index);
            }
            if let Some(path) = &device.path {
                topology.by_path.insert(path.clone(), index);
            }
            topology
                .by_path
                .insert(format!("/dev/{}", device.kernel_name), index);
            topology
                .by_kernel_name
                .insert(device.kernel_name.clone(), index);
        }
        topology.devices = devices;
        topology
    }

    fn backing_device(&self, mount: &MountEntry) -> Option<&BlockDevice> {
        self.by_device_number
            .get(&(mount.major, mount.minor))
            .or_else(|| self.by_path.get(&mount.source.display()))
            .map(|index| &self.devices[*index])
    }

    fn parents<'a>(
        &'a self,
        device: &'a BlockDevice,
    ) -> impl DoubleEndedIterator<Item = &'a BlockDevice> {
        device
            .parent_names
            .iter()
            .filter_map(|name| self.by_kernel_name.get(name))
            .map(|index| &self.devices[*index])
    }

    fn filesystem_members<'a>(&'a self, device: &'a BlockDevice) -> Vec<&'a BlockDevice> {
        if device.filesystem_type.as_deref() != Some("btrfs") || device.filesystem_uuid.is_none() {
            return vec![device];
        }
        self.devices
            .iter()
            .filter(|other| {
                other.filesystem_type == device.filesystem_type
                    && other.filesystem_uuid == device.filesystem_uuid
            })
            .collect()
    }

    fn whole_disk_names(&self, device: &BlockDevice) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut disks = Vec::new();
        let mut pending = vec![device];
        while let Some(current) = pending.pop() {
            if !seen.insert(current.kernel_name.as_str()) {
                continue;
            }
            if is_whole_disk(current) {
                if !is_memory_backed_device(current) {
                    disks.push(current.kernel_name.clone());
                }
                continue;
            }
            pending.extend(self.parents(current).rev());
        }
        disks
    }

    fn whole_disk_name(&self, device: &BlockDevice) -> String {
        self.whole_disk_names(device)
            .into_iter()
            .next()
            .unwrap_or_else(|| device.kernel_name.clone())
    }
}

fn is_whole_disk(device: &BlockDevice) -> bool {
    device.r#type == "disk" || device.r#type == "rom"
}

fn device_path(device: &BlockDevice) -> String {
    device
        .path
        .clone()
        .unwrap_or_else(|| format!("/dev/{}", device.kernel_name))
}

fn read_block_devices(
    sources: &dyn InventorySources,
    warnings: &mut Vec<Warning>,
) -> BlockTopology {
    let outcome = sources.run_lsblk();
    if outcome.capability.status != CapabilityStatus::Available {
        warnings.push(Warning::new(
            "lsblk-unavailable",
            format!(
                "Block device topology is unavailable: {} Filesystems are still listed from {MOUNTINFO_PATH}.",
                outcome.capability.explanation
            ),
        ));
        return BlockTopology::new(Vec::new(), outcome.capability);
    }
    let parsed = parse_lsblk(&outcome.stdout);
    warnings.extend(parsed.warnings);
    BlockTopology::new(parsed.devices, outcome.capability)
}

fn join_filesystems(
    sources: &dyn InventorySources,
    mounts: &[MountEntry],
    file_mounts: &BTreeSet<&RawPath>,
    topology: &BlockTopology,
    windows_subsystem: bool,
    warnings: &mut Vec<Warning>,
) -> Vec<Filesystem> {
    let mut groups: Vec<(String, Vec<&MountEntry>)> = Vec::new();
    for mount in mounts {
        if is_pseudo_filesystem(&mount.filesystem_type) || is_loop_image(&mount.source.display()) {
            continue;
        }
        if windows_subsystem
            && is_windows_mount(&mount.filesystem_type, &mount.mount_point.display())
        {
            warnings.push(Warning {
                path: Some(mount.mount_point.clone()),
                ..Warning::new(
                    "windows-mount-not-scanned",
                    "A Windows drive is listed but excluded from scans by default under the Windows Subsystem for Linux.",
                )
            });
        }
        let id = filesystem_id_of(mount);
        match groups.iter_mut().find(|(existing, _)| *existing == id) {
            Some((_, group)) => group.push(mount),
            None => groups.push((id, vec![mount])),
        }
    }

    let mut filesystems = Vec::new();
    for (id, group) in groups {
        let mount_points = distinct_mount_points(group.iter().copied(), file_mounts);
        if mount_points.is_empty() {
            continue;
        }
        let Some(reading) = first_readable_statfs(sources, &group, warnings) else {
            continue;
        };
        let primary = group[0];
        let device = topology.backing_device(primary);
        let bytes = |blocks: u64| blocks.saturating_mul(reading.block_size);
        let has_inodes = reading.total_inodes > 0;
        filesystems.push(Filesystem {
            id,
            r#type: primary.filesystem_type.clone(),
            source: primary.source.display(),
            mounts: mount_points,
            total_bytes: bytes(reading.blocks),
            free_bytes: bytes(reading.free_blocks),
            available_bytes: bytes(reading.available_blocks),
            total_inodes: has_inodes.then_some(reading.total_inodes),
            free_inodes: has_inodes.then_some(reading.free_inodes),
            network: is_network_filesystem(&primary.filesystem_type),
            removable: device.is_some_and(|device| device.removable),
            read_only: Some(group.iter().all(|mount| {
                mount
                    .options
                    .iter()
                    .chain(&mount.super_options)
                    .any(|option| option == "ro")
            })),
            device_id: device.map(|device| topology.whole_disk_name(device)),
        });
    }
    filesystems
}

fn first_readable_statfs(
    sources: &dyn InventorySources,
    group: &[&MountEntry],
    warnings: &mut Vec<Warning>,
) -> Option<StatfsReading> {
    for mount in group {
        let code = match sources.statfs(&mount.mount_point) {
            Ok(reading) => return Some(reading),
            Err(code) => code,
        };
        let timed_out = code == "ETIMEDOUT";
        if !timed_out && is_container_view(group) {
            continue;
        }
        let warning = if timed_out {
            Warning::new(
                "statfs-timeout",
                format!(
                    "Capacity for this mount did not answer within {} ms, as a network filesystem whose server has gone does; it is left out rather than reported as zero.",
                    STATFS_TIMEOUT.as_millis()
                ),
            )
        } else {
            Warning::new(
                "statfs-unreadable",
                format!(
                    "Capacity for this mount could not be read ({code}); it is left out rather than reported as zero."
                ),
            )
        };
        warnings.push(Warning {
            path: Some(mount.mount_point.clone()),
            ..warning
        });
        if timed_out {
            return None;
        }
    }
    None
}

fn is_container_view(group: &[&MountEntry]) -> bool {
    group
        .iter()
        .all(|mount| mount.filesystem_type == "overlay" && mount.mount_point.bytes() != b"/")
}

fn file_mounts<'a>(
    sources: &dyn InventorySources,
    mounts: &'a [MountEntry],
) -> BTreeSet<&'a RawPath> {
    mounts
        .iter()
        .filter(|mount| {
            mount.root.bytes() != b"/"
                && !is_network_filesystem(&mount.filesystem_type)
                && sources.is_file(&mount.mount_point)
        })
        .map(|mount| &mount.mount_point)
        .collect()
}

fn distinct_mount_points<'a>(
    group: impl IntoIterator<Item = &'a MountEntry>,
    left_out: &BTreeSet<&RawPath>,
) -> Vec<RawPath> {
    let mut points: Vec<RawPath> = Vec::new();
    for mount in group {
        if !points.contains(&mount.mount_point) && !left_out.contains(&mount.mount_point) {
            points.push(mount.mount_point.clone());
        }
    }
    points
}

fn build_volumes(
    mounts: &[MountEntry],
    file_mounts: &BTreeSet<&RawPath>,
    topology: &BlockTopology,
) -> Vec<StorageVolume> {
    let parents = parent_names(topology);
    let mut mounts_by_device: BTreeMap<&str, Vec<&MountEntry>> = BTreeMap::new();
    for mount in mounts {
        if let Some(device) = topology.backing_device(mount) {
            for member in topology.filesystem_members(device) {
                mounts_by_device
                    .entry(&member.kernel_name)
                    .or_default()
                    .push(mount);
            }
        }
    }
    let mut volumes = Vec::new();
    for device in &topology.devices {
        let name = device.kernel_name.as_str();
        let device_ids = topology.whole_disk_names(device);
        if is_memory_backed_device(device)
            || device.r#type == "loop"
            || (is_whole_disk(device) && parents.contains(name))
            || (device_ids.is_empty() && !device.parent_names.is_empty())
        {
            continue;
        }
        let kind = device.filesystem_type.as_deref();
        let group = mounts_by_device.get(name).map_or(&[][..], Vec::as_slice);
        let state = if kind == Some("swap") || device.mount_point.as_deref() == Some("[SWAP]") {
            VolumeState::Swap
        } else if !group.is_empty()
            || topology
                .filesystem_members(device)
                .iter()
                .any(|member| member.mount_point.is_some())
        {
            VolumeState::Mounted
        } else if parents.contains(name) {
            VolumeState::InUse
        } else {
            match kind {
                None | Some(POOL_MEMBER) => VolumeState::Unknown,
                Some(kind) if ENCRYPTED_CONTAINERS.contains(&kind) => VolumeState::Locked,
                Some(_) => VolumeState::Unmounted,
            }
        };
        volumes.push(StorageVolume {
            id: device.kernel_name.clone(),
            device_path: device_path(device),
            device_id: device_ids
                .first()
                .cloned()
                .unwrap_or_else(|| device.kernel_name.clone()),
            device_ids,
            r#type: device.r#type.clone(),
            size_bytes: device.size_bytes,
            filesystem_type: device.filesystem_type.clone(),
            label: device.label.clone(),
            mounts: distinct_mount_points(group.iter().copied(), file_mounts),
            state,
        });
    }
    volumes
}

fn parent_names(topology: &BlockTopology) -> BTreeSet<&str> {
    topology
        .devices
        .iter()
        .flat_map(|device| device.parent_names.iter().map(String::as_str))
        .collect()
}

fn find_unmounted(mounts: &[MountEntry], topology: &BlockTopology) -> Vec<UnmountedVolume> {
    let mut used: BTreeSet<&str> = BTreeSet::new();
    let mut pending: Vec<&BlockDevice> = mounts
        .iter()
        .filter_map(|mount| topology.backing_device(mount))
        .chain(
            topology
                .devices
                .iter()
                .filter(|device| device.mount_point.is_some()),
        )
        .flat_map(|device| topology.filesystem_members(device))
        .collect();
    while let Some(device) = pending.pop() {
        if used.insert(&device.kernel_name) {
            pending.extend(topology.parents(device));
        }
    }
    let parents = parent_names(topology);

    let mut volumes = Vec::new();
    for device in &topology.devices {
        let Some(kind) = device.filesystem_type.as_deref() else {
            continue;
        };
        if kind == "swap"
            || kind == POOL_MEMBER
            || used.contains(device.kernel_name.as_str())
            || parents.contains(device.kernel_name.as_str())
            || is_memory_backed_device(device)
            || matches!(device.r#type.as_str(), "loop" | "rom")
            || device
                .partition_type
                .as_deref()
                .is_some_and(|kind| SYSTEM_PARTITION_TYPES.contains(&kind))
        {
            continue;
        }
        volumes.push(UnmountedVolume {
            id: device.kernel_name.clone(),
            device_path: device_path(device),
            device_id: topology.whole_disk_name(device),
            size_bytes: device.size_bytes,
            filesystem_type: kind.to_owned(),
            label: device.label.clone(),
            state: if ENCRYPTED_CONTAINERS.contains(&kind) {
                UnmountedVolumeState::Locked
            } else {
                UnmountedVolumeState::Unmounted
            },
        });
    }
    volumes
}

fn build_devices(devices: &[BlockDevice]) -> Vec<StorageDevice> {
    devices
        .iter()
        .filter(|device| is_whole_disk(device) && !is_memory_backed_device(device))
        .map(|disk| StorageDevice {
            id: disk.kernel_name.clone(),
            name: disk.name.clone(),
            kind: if disk.r#type == "rom" {
                DeviceKind::Unknown
            } else {
                device_kind_of(disk)
            },
            removable: disk.removable,
            size_bytes: disk.size_bytes,
            model: disk.model.clone(),
            transport: disk.transport.clone(),
            partitions: devices
                .iter()
                .filter(|device| {
                    device.r#type == "part"
                        && device.parent_names.first() == Some(&disk.kernel_name)
                })
                .map(|device| device.kernel_name.clone())
                .collect(),
        })
        .collect()
}

fn overall_capability(
    have_mounts: bool,
    block_capability: &Capability,
    filesystem_count: usize,
) -> Capability {
    if !have_mounts {
        return Capability {
            status: CapabilityStatus::UnsupportedKernel,
            explanation: format!(
                "{MOUNTINFO_PATH} produced no mounts; this does not look like a running Linux system."
            ),
        };
    }
    if block_capability.status != CapabilityStatus::Available {
        return Capability {
            status: block_capability.status,
            explanation: format!(
                "{} Capacity is still reported for {filesystem_count} filesystems; device topology is not.",
                block_capability.explanation
            ),
        };
    }
    Capability {
        status: CapabilityStatus::Available,
        explanation: "lsblk, mountinfo, and statfs all responded.".into(),
    }
}

#[cfg(test)]
#[path = "inventory/tests.rs"]
mod tests;
