use std::collections::BTreeMap;
use std::sync::Arc;

use crate::cancel::CancelToken;
use crate::domain::errors::Result;
use crate::domain::findings::{Finding, FindingCategory, SizeBasis};
use crate::domain::models::{Bytes, Capability, EntryKind, IndexedEntry, Warning};
use crate::domain::paths::RawPath;
use crate::domain::rules::CleanupRule;
use crate::domain::time::Timestamp;
use crate::ports::scan::{EntryFilter, EntrySort};

#[derive(Clone, Debug, PartialEq)]
pub struct PathFacts {
    pub kind: EntryKind,
    pub apparent_bytes: Bytes,
    pub allocated_bytes: Bytes,
    pub owner_id: u64,
    pub modified_nanoseconds: i128,
    pub device: u64,
    pub inode: u64,
    pub mount_id: String,
}

pub trait PathProbe: Send + Sync {
    fn facts(&self, path: &RawPath) -> Result<Option<PathFacts>>;
    fn list(&self, path: &RawPath) -> Result<Vec<RawPath>>;
    fn read_text(&self, path: &RawPath, max_bytes: usize) -> Result<Option<String>>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct FootprintMeasurement {
    pub path: RawPath,
    pub bytes: Option<Bytes>,
    pub basis: SizeBasis,
    pub explanation: String,
    pub partial: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FootprintReading {
    pub measurements: Vec<FootprintMeasurement>,
    pub warnings: Vec<Warning>,
    pub complete: bool,
}

pub trait FootprintPort: Send + Sync {
    fn measure(&self, paths: &[RawPath], cancel: &CancelToken) -> Result<FootprintReading>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolOutput {
    pub capability: Capability,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
}

pub trait ToolPort: Send + Sync {
    fn run(&self, name: &str, arguments: &[&str], cancel: &CancelToken) -> ToolOutput;
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexSearch {
    pub paths: Vec<RawPath>,
    pub searched: bool,
    pub truncated: bool,
    pub complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerUsage {
    pub owner_id: u64,
    pub entries: u64,
    pub allocated_bytes: Bytes,
    pub apparent_bytes: Bytes,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OwnerUsageReading {
    pub owners: Vec<OwnerUsage>,
    pub truncated: bool,
    pub searched: bool,
    pub complete: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexEntries {
    pub entries: Vec<IndexedEntry>,
    pub searched: bool,
    pub truncated: bool,
    pub complete: bool,
}

pub trait IndexSearchPort: Send + Sync {
    fn directories_named(
        &self,
        names: &[String],
        limit: usize,
        cancel: &CancelToken,
    ) -> Result<IndexSearch>;
    fn owner_totals(&self, limit: usize, cancel: &CancelToken) -> Result<OwnerUsageReading>;
    fn entries_under(
        &self,
        root: &RawPath,
        filter: &EntryFilter,
        sort: EntrySort,
        limit: usize,
        cancel: &CancelToken,
    ) -> Result<IndexEntries>;
}

#[derive(Clone)]
pub struct DiscoveryEnvironment {
    pub home: RawPath,
    pub variables: BTreeMap<String, String>,
    pub user_id: u64,
    pub now: Timestamp,
    pub stale_after_days: u32,
    pub app_image_roots: Vec<RawPath>,
    pub artifact_directories: Vec<String>,
    pub large_log_bytes: Bytes,
    pub max_findings_per_provider: usize,
    pub rules: Vec<CleanupRule>,
    pub paths: Arc<dyn PathProbe>,
    pub tools: Arc<dyn ToolPort>,
    pub index: Arc<dyn IndexSearchPort>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveryResult {
    pub findings: Vec<Finding>,
    pub warnings: Vec<Warning>,
    pub complete: bool,
}

pub trait FindingProvider: Send + Sync {
    fn id(&self) -> &str;
    fn version(&self) -> u32;
    fn categories(&self) -> &[FindingCategory];
    fn probe(&self, environment: &DiscoveryEnvironment, cancel: &CancelToken)
    -> Result<Capability>;
    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<DiscoveryResult>;
}
