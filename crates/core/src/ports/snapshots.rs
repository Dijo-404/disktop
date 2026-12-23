use crate::domain::errors::Result;
use crate::domain::models::{Bytes, ScanCompleteness};
use crate::domain::paths::RawPath;
use crate::ports::scan::{Accounting, ScanTotals};

pub const SNAPSHOT_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotScope {
    pub roots: Vec<RawPath>,
    pub excludes: Vec<RawPath>,
    pub accounting: Accounting,
    pub cross_filesystems: bool,
    pub max_depth: Option<String>,
    pub filesystems: Vec<String>,
    pub same_filesystem_mounts: Option<bool>,
    pub administrator: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DirectorySummary {
    pub path: RawPath,
    pub allocated_bytes: Bytes,
    pub apparent_bytes: Bytes,
    pub entries: u64,
}

pub type SnapshotTotals = ScanTotals;

#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotSummary {
    pub version: u32,
    pub id: String,
    pub scan_id: String,
    pub scanned_at: String,
    pub scope: SnapshotScope,
    pub totals: SnapshotTotals,
    pub completeness: ScanCompleteness,
    pub directories: Vec<DirectorySummary>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetentionLimits {
    pub keep_latest: usize,
    pub max_bytes: Option<u64>,
}

pub trait SnapshotStore: Send + Sync {
    fn save(&self, snapshot: &SnapshotSummary) -> Result<()>;
    fn list(&self) -> Result<Vec<SnapshotSummary>>;
    fn get(&self, id: &str) -> Result<Option<SnapshotSummary>>;
    fn prune(&self, limits: &RetentionLimits) -> Result<usize>;
}
