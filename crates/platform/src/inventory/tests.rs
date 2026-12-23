use super::*;
use serde_json::{Value, json};
use std::sync::Mutex;

const MOUNTINFO: &str = "25 30 0:23 / /proc rw,nosuid,relatime shared:5 - proc proc rw
26 30 0:24 / /sys rw,nosuid,relatime shared:6 - sysfs sysfs rw
27 30 0:25 / /dev rw,nosuid shared:7 - devtmpfs udev rw
30 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
48 30 259:2 /home /home rw,relatime shared:2 - ext4 /dev/nvme0n1p2 rw
52 30 259:1 / /boot/efi ro,relatime shared:9 - vfat /dev/nvme0n1p1 ro
60 30 8:17 / /media/usb rw,relatime shared:11 - exfat /dev/sdb1 rw
70 30 0:60 / /mnt/data rw,relatime shared:13 - nfs4 fileserver:/export rw
80 30 7:0 / /snap/core/1 ro,nodev,relatime shared:15 - squashfs /dev/loop0 ro
85 30 0:28 /@data /data rw,relatime shared:16 - btrfs /dev/mapper/vault rw,subvol=/@data";

fn lsblk() -> Value {
    json!({ "blockdevices": [
        { "name": "nvme0n1", "type": "disk", "size": 1000204886016u64, "rota": false, "rm": false, "model": "Example NVMe 1TB", "tran": "nvme", "maj:min": "259:0", "children": [
            { "name": "nvme0n1p1", "type": "part", "size": 536870912, "maj:min": "259:1", "pkname": "nvme0n1" },
            { "name": "nvme0n1p2", "type": "part", "size": 999667990528u64, "maj:min": "259:2", "pkname": "nvme0n1" },
        ] },
        { "name": "sdb", "type": "disk", "size": 31029460992u64, "rota": null, "rm": true, "tran": "usb", "maj:min": "8:16", "children": [
            { "name": "sdb1", "type": "part", "size": 31020023808u64, "rm": true, "maj:min": "8:17", "pkname": "sdb" },
        ] },
        { "name": "sdc", "path": "/dev/sdc", "type": "disk", "size": 512110190592u64, "rota": false, "tran": "sata", "maj:min": "8:32", "children": [
            { "name": "sdc1", "path": "/dev/sdc1", "type": "part", "size": 512103899136u64, "maj:min": "8:33", "pkname": "sdc", "children": [
                { "name": "vault", "kname": "dm-0", "path": "/dev/mapper/vault", "type": "crypt", "size": 512102850560u64, "maj:min": "254:0", "pkname": "sdc1" },
            ] },
        ] },
        { "name": "loop0", "path": "/dev/loop0", "type": "loop", "size": 129654784, "maj:min": "7:0" },
        { "name": "zram0", "path": "/dev/zram0", "type": "disk", "size": 16482418688u64, "rota": false, "maj:min": "253:0" },
    ] })
}

const DUAL_BOOT_MOUNTINFO: &str = "30 1 0:28 /@ / rw,relatime shared:1 - btrfs /dev/mapper/root rw,subvolid=256,subvol=/@
48 30 0:28 /@home /home rw,relatime shared:113 - btrfs /dev/mapper/root rw,subvolid=257,subvol=/@home
156 30 259:7 / /boot rw,relatime shared:129 - vfat /dev/nvme0n1p4 rw";

const EFI: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";

fn dual_boot_lsblk() -> Value {
    json!({ "blockdevices": [
        { "name": "zram0", "path": "/dev/zram0", "type": "disk", "size": 16520314880u64, "fstype": "swap", "mountpoint": "[SWAP]" },
        { "name": "nvme1n1", "path": "/dev/nvme1n1", "type": "disk", "size": 4096805658624u64, "maj:min": "259:8", "children": [
            { "name": "nvme1n1p1", "path": "/dev/nvme1n1p1", "type": "part", "size": 1073741824, "maj:min": "259:9", "fstype": "vfat", "parttype": EFI },
            { "name": "nvme1n1p2", "path": "/dev/nvme1n1p2", "type": "part", "size": 4095729467392u64, "maj:min": "259:10", "fstype": "crypto_LUKS" },
        ] },
        { "name": "nvme0n1", "path": "/dev/nvme0n1", "type": "disk", "size": 1024209543168u64, "maj:min": "259:0", "children": [
            { "name": "nvme0n1p1", "path": "/dev/nvme0n1p1", "type": "part", "size": 272629760, "maj:min": "259:1", "fstype": "vfat", "label": "SYSTEM_DRV", "parttype": EFI.to_uppercase() },
            { "name": "nvme0n1p2", "path": "/dev/nvme0n1p2", "type": "part", "size": 16777216, "maj:min": "259:2", "parttype": "de94bba4-06d1-4d40-a16a-bfd50179d6ac" },
            { "name": "nvme0n1p3", "path": "/dev/nvme0n1p3", "type": "part", "size": 547094528000u64, "maj:min": "259:3", "fstype": "ntfs", "label": "Windows-SSD" },
            { "name": "nvme0n1p4", "path": "/dev/nvme0n1p4", "type": "part", "size": 1073741824, "maj:min": "259:7", "fstype": "vfat", "parttype": EFI, "mountpoint": "/boot" },
            { "name": "nvme0n1p5", "path": "/dev/nvme0n1p5", "type": "part", "size": 8589934592u64, "maj:min": "259:5", "fstype": "swap", "mountpoint": "[SWAP]" },
            { "name": "nvme0n1p6", "path": "/dev/nvme0n1p6", "type": "part", "size": 467160530944u64, "maj:min": "259:6", "fstype": "crypto_LUKS", "children": [
                { "name": "root", "kname": "dm-0", "path": "/dev/mapper/root", "type": "crypt", "size": 467143753728u64, "maj:min": "254:0", "fstype": "btrfs", "mountpoint": "/" },
            ] },
        ] },
    ] })
}

fn reading(block_size: u64, blocks: u64, total_inodes: u64) -> StatfsReading {
    StatfsReading {
        block_size,
        blocks,
        free_blocks: blocks / 2,
        available_blocks: blocks / 4,
        total_inodes,
        free_inodes: total_inodes / 2,
    }
}

struct Sources {
    mountinfo: Option<String>,
    lsblk: Option<String>,
    failing: Vec<(&'static str, &'static str)>,
    files: Vec<&'static str>,
    windows: bool,
    asked: Mutex<Vec<String>>,
}

impl Default for Sources {
    fn default() -> Self {
        Self::of(MOUNTINFO, &lsblk())
    }
}

impl Sources {
    fn of(mountinfo: &str, lsblk: &Value) -> Self {
        Self {
            mountinfo: Some(mountinfo.into()),
            lsblk: Some(lsblk.to_string()),
            failing: Vec::new(),
            files: Vec::new(),
            windows: false,
            asked: Mutex::default(),
        }
    }

    fn list(self) -> InventoryResult {
        LinuxInventory::with_sources(Arc::new(self)).list()
    }
}

impl InventorySources for Sources {
    fn read_mountinfo(&self) -> io::Result<Vec<u8>> {
        self.mountinfo
            .clone()
            .map(String::into_bytes)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ENOENT))
    }

    fn run_lsblk(&self) -> CommandOutcome {
        CommandOutcome {
            capability: Capability {
                status: if self.lsblk.is_some() {
                    CapabilityStatus::Available
                } else {
                    CapabilityStatus::MissingTool
                },
                explanation: "lsblk was not found.".into(),
            },
            stdout: self.lsblk.clone().unwrap_or_default(),
            stderr: String::new(),
            exit_code: None,
        }
    }

    fn statfs(&self, mount_point: &RawPath) -> Result<StatfsReading, String> {
        let point = mount_point.display();
        self.asked.lock().unwrap().push(point.clone());
        if let Some((_, code)) = self.failing.iter().find(|(path, _)| *path == point) {
            return Err((*code).into());
        }
        Ok(match point.as_str() {
            "/" | "/home" => reading(4096, 244_000_000, 61_054_976),
            "/boot/efi" => reading(512, 1_046_496, 0),
            _ => reading(4096, 1_000_000, 100),
        })
    }

    fn is_file(&self, path: &RawPath) -> bool {
        self.files.contains(&path.display().as_str())
    }

    fn detect_windows_subsystem(&self) -> bool {
        self.windows
    }
}

fn filesystem<'a>(result: &'a InventoryResult, id: &str) -> Option<&'a Filesystem> {
    result.filesystems.iter().find(|found| found.id == id)
}

fn volume<'a>(result: &'a InventoryResult, id: &str) -> &'a StorageVolume {
    result.volumes.iter().find(|found| found.id == id).unwrap()
}

fn warning<'a>(result: &'a InventoryResult, code: &str) -> Option<&'a Warning> {
    result.warnings.iter().find(|found| found.code == code)
}

fn displays(paths: &[RawPath]) -> Vec<String> {
    paths.iter().map(RawPath::display).collect()
}

#[test]
fn physical_disks_are_counted_once_with_their_own_partitions() {
    let result = Sources::default().list();
    let found: Vec<_> = result
        .devices
        .iter()
        .map(|device| {
            (
                device.id.as_str(),
                device.kind,
                device.removable,
                device.partitions.join(" "),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            (
                "nvme0n1",
                DeviceKind::Ssd,
                false,
                "nvme0n1p1 nvme0n1p2".into()
            ),
            ("sdb", DeviceKind::Unknown, true, "sdb1".into()),
            ("sdc", DeviceKind::Ssd, false, "sdc1".into()),
        ]
    );
    assert_eq!(result.capability.status, CapabilityStatus::Available);
    assert_eq!(result.unmounted, []);
}

#[test]
fn filesystems_are_joined_by_device_number_and_traced_to_their_disk() {
    let result = Sources::default().list();
    let ids: Vec<_> = result
        .filesystems
        .iter()
        .map(|found| (found.id.as_str(), found.device_id.as_deref()))
        .collect();
    assert_eq!(
        ids,
        [
            ("fs-259-2", Some("nvme0n1")),
            ("fs-259-1", Some("nvme0n1")),
            ("fs-8-17", Some("sdb")),
            ("fs-0-60", None),
            ("fs-0-28", Some("sdc")),
        ]
    );
    let root = filesystem(&result, "fs-259-2").unwrap();
    assert_eq!(displays(&root.mounts), ["/", "/home"]);
    assert_eq!(root.total_bytes, 244_000_000 * 4096);
    assert_eq!(root.available_bytes, 61_000_000 * 4096);
    assert_eq!(root.total_inodes, Some(61_054_976));
    assert_eq!((root.network, root.read_only), (false, Some(false)));
    let efi = filesystem(&result, "fs-259-1").unwrap();
    assert_eq!((efi.total_inodes, efi.free_inodes), (None, None));
    assert_eq!(efi.read_only, Some(true));
    assert!(filesystem(&result, "fs-0-60").unwrap().network);
    assert!(filesystem(&result, "fs-8-17").unwrap().removable);
}

#[test]
fn a_filesystem_the_kernel_remounted_read_only_is_reported_as_read_only() {
    let result = Sources::of(
        "30 1 259:2 / / rw,relatime - ext4 /dev/nvme0n1p2 ro,errors=remount-ro",
        &lsblk(),
    )
    .list();
    assert_eq!(result.filesystems[0].read_only, Some(true));
}

#[test]
fn a_mount_that_cannot_be_measured_is_warned_about_and_left_out() {
    let result = Sources {
        failing: vec![("/media/usb", "EACCES"), ("/", "EACCES")],
        ..Sources::default()
    }
    .list();
    assert_eq!(filesystem(&result, "fs-8-17"), None);
    let unreadable = result
        .warnings
        .iter()
        .find(|found| found.path == Some(RawPath::from_utf8("/media/usb")))
        .unwrap();
    assert_eq!(unreadable.code, "statfs-unreadable");
    assert!(unreadable.message.contains("(EACCES)"));
    assert_eq!(
        filesystem(&result, "fs-259-2").unwrap().total_bytes,
        244_000_000 * 4096
    );
    let usb = volume(&result, "sdb1");
    assert_eq!(usb.state, VolumeState::Mounted);
    assert_eq!(displays(&usb.mounts), ["/media/usb"]);
}

#[test]
fn an_unreadable_container_overlay_is_left_out_silently_and_any_other_is_not() {
    let overlay = "/var/lib/docker/rootfs/overlayfs/1f";
    for (kind, mount, code, warned) in [
        ("overlay", overlay, "EACCES", None),
        ("overlay", overlay, "ETIMEDOUT", Some("statfs-timeout")),
        ("overlay", "/", "EACCES", Some("statfs-unreadable")),
        ("ext4", overlay, "EACCES", Some("statfs-unreadable")),
    ] {
        let result = Sources {
            failing: vec![(mount, code)],
            ..Sources::of(
                &format!("90 1 0:70 / {mount} rw - {kind} {kind} rw"),
                &lsblk(),
            )
        }
        .list();
        assert_eq!(result.filesystems, []);
        let codes: Vec<_> = result
            .warnings
            .iter()
            .map(|warning| warning.code.as_str())
            .collect();
        assert_eq!(codes, Vec::from_iter(warned), "{kind} {mount} {code}");
    }
}

#[test]
fn a_mount_that_never_answers_is_not_asked_again_through_another_path() {
    let sources = Arc::new(Sources {
        failing: vec![("/", "ETIMEDOUT")],
        ..Sources::default()
    });
    let result = LinuxInventory::with_sources(sources.clone()).list();
    assert_eq!(filesystem(&result, "fs-259-2"), None);
    assert!(filesystem(&result, "fs-0-60").is_some());
    let timeout = warning(&result, "statfs-timeout").unwrap();
    assert_eq!(timeout.path, Some(RawPath::from_utf8("/")));
    assert!(timeout.message.contains("within 5000 ms"));
    assert!(!sources.asked.lock().unwrap().contains(&"/home".to_owned()));
}

#[test]
fn capacity_survives_without_lsblk_and_an_unreadable_mountinfo_is_explicit() {
    let result = Sources {
        lsblk: None,
        ..Sources::default()
    }
    .list();
    assert_eq!(result.devices, []);
    assert_eq!(result.capability.status, CapabilityStatus::MissingTool);
    assert_eq!(
        result.capability.explanation,
        "lsblk was not found. Capacity is still reported for 5 filesystems; device topology is not."
    );
    assert!(warning(&result, "lsblk-unavailable").is_some());

    let result = Sources {
        mountinfo: None,
        ..Sources::default()
    }
    .list();
    assert_eq!(result.filesystems, []);
    assert_eq!(
        result.capability.status,
        CapabilityStatus::UnsupportedKernel
    );
    let unreadable = warning(&result, "mountinfo-unreadable").unwrap();
    assert!(unreadable.message.contains("(ENOENT)"));
}

#[test]
fn a_file_mounted_on_its_own_is_a_mount_point_but_never_a_place_to_scan() {
    let mountinfo = "30 1 0:117 / / rw - overlay overlay rw
40 30 259:2 /containers/1/hosts /etc/hosts rw - ext4 /dev/nvme0n1p2 rw
41 30 259:1 /names /etc/hostname rw - vfat /dev/nvme0n1p1 rw
42 30 259:1 /data /srv/data rw - vfat /dev/nvme0n1p1 rw";
    let result = Sources {
        files: vec!["/etc/hosts", "/etc/hostname"],
        ..Sources::of(mountinfo, &lsblk())
    }
    .list();
    let mounts: Vec<_> = result
        .filesystems
        .iter()
        .map(|found| displays(&found.mounts))
        .collect();
    assert_eq!(mounts, [["/"], ["/srv/data"]]);
    assert_eq!(
        displays(&result.mount_points),
        ["/", "/etc/hosts", "/etc/hostname", "/srv/data"]
    );
    let host = volume(&result, "nvme0n1p2");
    assert_eq!(host.state, VolumeState::Mounted);
    assert!(host.mounts.is_empty());
}

#[test]
fn a_windows_drive_is_listed_with_a_warning_only_under_wsl() {
    let mountinfo = "90 30 0:70 / /mnt/c rw,relatime shared:17 - 9p C:\\ rw";
    for windows in [true, false] {
        let result = Sources {
            windows,
            ..Sources::of(mountinfo, &lsblk())
        }
        .list();
        assert_eq!(result.filesystems.len(), 1);
        assert_eq!(
            warning(&result, "windows-mount-not-scanned").is_some(),
            windows
        );
    }
}

#[test]
fn hostile_device_text_is_neutralised_without_breaking_the_join() {
    let result = Sources::of(
        "60 30 8:241 / /media/stick rw - fuse.evil\u{1b}[2J /dev/sdz1 rw",
        &json!({ "blockdevices": [{
            "name": "sdz", "path": "/dev/sdz", "type": "disk", "size": 1000, "maj:min": "8:240",
            "model": "USB\u{1b}]0;owned\u{7} Stick\u{9b}2J", "tran": "usb\u{1b}[31m",
            "children": [{ "name": "sdz1", "path": "/dev/sdz1", "type": "part", "size": 900, "maj:min": "8:241" }],
        }] }),
    )
    .list();
    let device = &result.devices[0];
    let filesystem = &result.filesystems[0];
    for text in [
        device.model.as_ref().unwrap(),
        device.transport.as_ref().unwrap(),
        &filesystem.r#type,
    ] {
        assert!(!text.chars().any(char::is_control), "{text:?}");
    }
    assert_eq!(filesystem.device_id.as_deref(), Some("sdz"));
}

#[test]
fn only_partitions_holding_data_nothing_uses_are_listed_as_unmounted() {
    let result = Sources::of(DUAL_BOOT_MOUNTINFO, &dual_boot_lsblk()).list();
    let found: Vec<_> = result
        .unmounted
        .iter()
        .map(|volume| {
            (
                volume.device_path.as_str(),
                volume.filesystem_type.as_str(),
                volume.label.as_deref(),
                volume.state,
                volume.device_id.as_str(),
                volume.size_bytes,
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            (
                "/dev/nvme1n1p2",
                "crypto_LUKS",
                None,
                UnmountedVolumeState::Locked,
                "nvme1n1",
                4_095_729_467_392
            ),
            (
                "/dev/nvme0n1p3",
                "ntfs",
                Some("Windows-SSD"),
                UnmountedVolumeState::Unmounted,
                "nvme0n1",
                547_094_528_000
            ),
        ]
    );
}

#[test]
fn every_partition_is_visible_with_its_state() {
    let result = Sources::of(DUAL_BOOT_MOUNTINFO, &dual_boot_lsblk()).list();
    let found: Vec<_> = result
        .volumes
        .iter()
        .map(|volume| (volume.id.as_str(), volume.state))
        .collect();
    assert_eq!(
        found,
        [
            ("nvme1n1p1", VolumeState::Unmounted),
            ("nvme1n1p2", VolumeState::Locked),
            ("nvme0n1p1", VolumeState::Unmounted),
            ("nvme0n1p2", VolumeState::Unknown),
            ("nvme0n1p3", VolumeState::Unmounted),
            ("nvme0n1p4", VolumeState::Mounted),
            ("nvme0n1p5", VolumeState::Swap),
            ("nvme0n1p6", VolumeState::InUse),
            ("dm-0", VolumeState::Mounted),
        ]
    );
    assert_eq!(displays(&volume(&result, "dm-0").mounts), ["/", "/home"]);
}

#[test]
fn members_of_mounted_pools_are_not_offered_as_unmounted() {
    let member = |name: &str, number: &str, kind: &str, uuid: &str| json!({ "name": name, "type": "disk", "size": 4096, "maj:min": number, "fstype": kind, "uuid": uuid });
    let result = Sources::of(
        "30 1 0:40 / /data rw - btrfs /dev/sda rw\n31 1 0:41 / /tank/x rw - zfs tank/x rw",
        &json!({ "blockdevices": [
            member("sda", "8:0", "btrfs", "raid"),
            member("sdb", "8:16", "btrfs", "raid"),
            member("sdc", "8:32", "btrfs", "other"),
            member("sdd", "8:48", "zfs_member", "77"),
        ] }),
    )
    .list();
    let unmounted: Vec<_> = result
        .unmounted
        .iter()
        .map(|found| found.id.as_str())
        .collect();
    assert_eq!(unmounted, ["sdc"]);
    for (id, state, mounts) in [
        ("sda", VolumeState::Mounted, &["/data"][..]),
        ("sdb", VolumeState::Mounted, &["/data"]),
        ("sdc", VolumeState::Unmounted, &[]),
        ("sdd", VolumeState::Unknown, &[]),
    ] {
        let found = volume(&result, id);
        assert_eq!(found.state, state, "{id}");
        assert_eq!(displays(&found.mounts), mounts);
    }
}

#[test]
fn optical_drives_and_blank_disks_stay_visible_without_a_guess() {
    let result = Sources::of(
        MOUNTINFO,
        &json!({ "blockdevices": [
            { "name": "sr0", "type": "rom", "size": 0, "rota": false, "rm": true },
            { "name": "sdd", "type": "disk", "size": 1024, "rota": false, "rm": true },
        ] }),
    )
    .list();
    let kinds: Vec<_> = result
        .devices
        .iter()
        .map(|device| (device.id.as_str(), device.kind))
        .collect();
    assert_eq!(
        kinds,
        [("sr0", DeviceKind::Unknown), ("sdd", DeviceKind::Ssd)]
    );
    assert!(
        result
            .volumes
            .iter()
            .all(|volume| volume.state == VolumeState::Unknown)
    );
}

#[test]
fn a_shared_logical_volume_is_measured_once_and_keeps_every_backing_disk() {
    let shared = json!({ "name": "archive", "kname": "dm-0", "path": "/dev/mapper/archive", "type": "lvm", "size": 2048, "maj:min": "253:0", "fstype": "ext4", "mountpoint": "/archive" });
    let disk = |name: &str| {
        json!({ "name": name, "type": "disk", "size": 4096, "children": [
            { "name": format!("{name}1"), "type": "part", "size": 4000, "children": [shared] },
        ] })
    };
    let result = Sources::of(
        "30 1 253:0 / /archive rw - ext4 /dev/mapper/archive rw",
        &json!({ "blockdevices": [disk("sda"), disk("sdb")] }),
    )
    .list();
    let archives = result.volumes.iter().filter(|volume| volume.id == "dm-0");
    assert_eq!(archives.count(), 1);
    assert_eq!(volume(&result, "dm-0").device_ids, ["sda", "sdb"]);
    assert_eq!(result.filesystems.len(), 1);
}

#[test]
fn a_compressed_filesystem_on_a_real_device_is_not_a_loop_image() {
    let result = Sources::of(
        "30 1 8:17 / /media/appliance ro - erofs /dev/sdb1 ro",
        &lsblk(),
    )
    .list();
    let found = &result.filesystems[0];
    assert_eq!(
        (
            found.r#type.as_str(),
            found.device_id.as_deref(),
            found.read_only
        ),
        ("erofs", Some("sdb"), Some(true))
    );
}

#[test]
fn mount_options_come_from_the_deepest_and_topmost_mount() {
    let options = |path: &str| {
        LinuxInventory::with_sources(Arc::new(Sources::of(
            "30 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw
40 30 0:50 / /home rw,relatime - autofs systemd-1 rw,fd=4
41 40 8:2 / /home rw,noatime - ext4 /dev/sda2 rw
42 30 8:3 / /homework ro - ext4 /dev/sda3 ro",
            &lsblk(),
        )))
        .mount_options_for(&RawPath::from_utf8(path))
    };
    assert_eq!(options("/home/a").unwrap(), ["rw", "noatime", "rw"]);
    assert_eq!(options("/etc").unwrap(), ["rw", "relatime", "rw"]);
    assert_eq!(options("/homework").unwrap(), ["ro", "ro"]);
    let unreadable = Sources {
        mountinfo: None,
        ..Sources::default()
    };
    assert_eq!(
        LinuxInventory::with_sources(Arc::new(unreadable))
            .mount_options_for(&RawPath::from_utf8("/")),
        None
    );
}

#[test]
fn this_machine_answers() {
    let result = LinuxInventory::new().list();
    assert!(
        result
            .filesystems
            .iter()
            .all(|found| found.total_bytes >= found.free_bytes)
    );
    assert!(
        LinuxInventory::new()
            .mount_options_for(&RawPath::from_utf8("/"))
            .is_some()
    );
}
