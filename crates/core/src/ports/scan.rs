use crate::cancel::CancelToken;
use crate::domain::errors::Result;
use crate::domain::models::{Bytes, EntryKind, IndexedEntry, ScanCompleteness, Warning};
use crate::domain::paths::RawPath;

crate::string_enum!(Accounting {
    Allocated => "allocated",
    Apparent => "apparent",
});

#[derive(Clone, Debug, PartialEq)]
pub struct ScanRequest {
    pub roots: Vec<RawPath>,
    pub cross_filesystems: bool,
    pub excludes: Vec<RawPath>,
    pub accounting: Accounting,
    pub throttle_bytes_per_second: Option<u64>,
    pub max_depth: Option<u64>,
    pub admin: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanTotals {
    pub allocated_bytes: Bytes,
    pub apparent_bytes: Bytes,
    pub shared_bytes: Bytes,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ScanEvent {
    Progress {
        scanned_entries: u64,
        processed_bytes: Bytes,
        inaccessible_directories: u64,
        current_path: Option<RawPath>,
    },
    Warning(Warning),
    Complete {
        scan_id: String,
        accounting: Accounting,
        roots: Vec<RawPath>,
        completeness: ScanCompleteness,
        totals: ScanTotals,
        filesystems: Vec<String>,
    },
}

pub trait ScanPort: Send + Sync {
    fn run(
        &self,
        request: &ScanRequest,
        on_event: &mut dyn FnMut(ScanEvent),
        cancel: &CancelToken,
    ) -> Result<()>;
}

pub type EntryKindFilter = EntryKind;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EntryFilter {
    pub under_path: Option<RawPath>,
    pub at_path: Option<RawPath>,
    pub parent_id: Option<String>,
    pub name_contains: Option<String>,
    pub extension: Option<String>,
    pub min_allocated_bytes: Option<Bytes>,
    pub max_allocated_bytes: Option<Bytes>,
    pub modified_before_nanoseconds: Option<i128>,
    pub owner_id: Option<u64>,
    pub kinds: Option<Vec<EntryKindFilter>>,
    pub max_child_entries: Option<u64>,
    pub broken: Option<bool>,
    pub unentered: Option<bool>,
}

crate::string_enum!(EntrySort {
    Allocated => "allocated",
    Apparent => "apparent",
    Modified => "modified",
    Name => "name",
});

crate::string_enum!(SortOrder {
    Ascending => "ascending",
    Descending => "descending",
});

#[derive(Clone, Debug, PartialEq)]
pub struct EntryQuery {
    pub scan_id: String,
    pub filter: EntryFilter,
    pub sort: EntrySort,
    pub order: SortOrder,
    pub limit: usize,
    pub cursor: Option<String>,
    pub include_type_totals: bool,
    pub include_owner_totals: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeTotal {
    pub extension: String,
    pub entries: u64,
    pub allocated_bytes: Bytes,
    pub apparent_bytes: Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerTotal {
    pub owner_id: u64,
    pub entries: u64,
    pub allocated_bytes: Bytes,
    pub apparent_bytes: Bytes,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EntryPage {
    pub entries: Vec<IndexedEntry>,
    pub next_cursor: Option<String>,
    pub type_totals: Option<Vec<TypeTotal>>,
    pub owner_totals: Option<Vec<OwnerTotal>>,
}

pub trait FileIndexPort: Send + Sync {
    fn query(&self, query: &EntryQuery, cancel: &CancelToken) -> Result<EntryPage>;
}
