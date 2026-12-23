use crate::cancel::CancelToken;
use crate::domain::errors::Result;
use crate::domain::models::{Bytes, Capability};

#[derive(Clone, Debug, PartialEq)]
pub struct InstalledPackage {
    pub name: String,
    pub version: Option<String>,
    pub reported_bytes: Option<Bytes>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ManagerInventory {
    pub manager: String,
    pub capability: Capability,
    pub failed: bool,
    pub packages: Vec<InstalledPackage>,
    pub size_meaning: String,
}

pub trait PackageInventoryPort: Send + Sync {
    fn list(&self, cancel: &CancelToken) -> Result<Vec<ManagerInventory>>;
}
