pub use super::paths::RawPath;

pub type Bytes = u64;

crate::string_enum!(CapabilityStatus {
    Available => "available",
    MissingTool => "missing-tool",
    PermissionDenied => "permission-denied",
    UnsupportedKernel => "unsupported-kernel",
    UnsupportedFilesystem => "unsupported-filesystem",
    UnsupportedArchitecture => "unsupported-architecture",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capability {
    pub status: CapabilityStatus,
    pub explanation: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    pub code: String,
    pub message: String,
    pub path: Option<RawPath>,
}

impl Warning {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            path: None,
        }
    }
}

crate::string_enum!(DeviceKind {
    Ssd => "ssd",
    Hdd => "hdd",
    Unknown => "unknown",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageDevice {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub removable: bool,
    pub size_bytes: Bytes,
    pub model: Option<String>,
    pub transport: Option<String>,
    pub partitions: Vec<String>,
}

crate::string_enum!(VolumeState {
    Mounted => "mounted",
    Unmounted => "unmounted",
    Locked => "locked",
    Swap => "swap",
    InUse => "in-use",
    Unknown => "unknown",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageVolume {
    pub id: String,
    pub device_path: String,
    pub device_id: String,
    pub device_ids: Vec<String>,
    pub r#type: String,
    pub size_bytes: Bytes,
    pub filesystem_type: Option<String>,
    pub label: Option<String>,
    pub mounts: Vec<RawPath>,
    pub state: VolumeState,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filesystem {
    pub id: String,
    pub r#type: String,
    pub source: String,
    pub mounts: Vec<RawPath>,
    pub total_bytes: Bytes,
    pub free_bytes: Bytes,
    pub available_bytes: Bytes,
    pub total_inodes: Option<u64>,
    pub free_inodes: Option<u64>,
    pub network: bool,
    pub removable: bool,
    pub read_only: Option<bool>,
    pub device_id: Option<String>,
}

crate::string_enum!(UnmountedVolumeState {
    Unmounted => "unmounted",
    Locked => "locked",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnmountedVolume {
    pub id: String,
    pub device_path: String,
    pub device_id: String,
    pub size_bytes: Bytes,
    pub filesystem_type: String,
    pub label: Option<String>,
    pub state: UnmountedVolumeState,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanCompleteness {
    pub complete: bool,
    pub scanned_entries: u64,
    pub inaccessible_directories: u64,
    pub excluded_mounts: Vec<RawPath>,
    pub warnings: Vec<Warning>,
}

crate::string_enum!(EntryKind {
    File => "file",
    Directory => "directory",
    Symlink => "symlink",
    Other => "other",
});

crate::string_enum!(NotEntered {
    Permission => "permission",
    OtherFilesystem => "other-filesystem",
    Snapshot => "snapshot",
    Depth => "depth",
    Excluded => "excluded",
    Changed => "changed",
    Error => "error",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexedEntry {
    pub id: String,
    pub parent_id: Option<String>,
    pub path: RawPath,
    pub kind: EntryKind,
    pub device: u64,
    pub inode: u64,
    pub mount_id: String,
    pub link_count: u64,
    pub apparent_bytes: Bytes,
    pub allocated_bytes: Bytes,
    pub owner_id: u64,
    pub modified_nanoseconds: i128,
    pub shared: bool,
    pub child_entries: Option<u64>,
    pub not_entered: Option<NotEntered>,
    pub broken: Option<bool>,
}

crate::string_enum!(AlertKind {
    LowSpace => "low-space",
    LowInodes => "low-inodes",
});

#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub filesystem_id: String,
    pub kind: AlertKind,
    pub used_percent: f64,
    pub threshold_percent: f64,
    pub message: String,
}
