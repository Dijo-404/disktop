use crate::domain::models::{
    Capability, Filesystem, StorageDevice, StorageVolume, UnmountedVolume, Warning,
};
use crate::domain::paths::RawPath;

#[derive(Clone, Debug, PartialEq)]
pub struct InventoryResult {
    pub devices: Vec<StorageDevice>,
    pub volumes: Vec<StorageVolume>,
    pub filesystems: Vec<Filesystem>,
    pub mount_points: Vec<RawPath>,
    pub unmounted: Vec<UnmountedVolume>,
    pub warnings: Vec<Warning>,
    pub capability: Capability,
}

pub trait InventoryPort: Send + Sync {
    fn list(&self) -> InventoryResult;
    fn mount_options_for(&self, path: &RawPath) -> Option<Vec<String>>;
}
