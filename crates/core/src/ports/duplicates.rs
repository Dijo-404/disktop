use crate::cancel::CancelToken;
use crate::domain::duplicates::DuplicateGroup;
use crate::domain::errors::Result;
use crate::domain::models::{Bytes, Warning};
use crate::domain::paths::RawPath;

#[derive(Clone, Debug, PartialEq)]
pub struct DuplicateQuery {
    pub scan_id: String,
    pub under_path: RawPath,
    pub minimum_bytes: Bytes,
    pub maximum_groups: Option<usize>,
    pub maximum_files_per_group: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DuplicateReading {
    pub groups: Vec<DuplicateGroup>,
    pub complete: bool,
    pub warnings: Vec<Warning>,
    pub candidates_read: u64,
    pub files_hashed: u64,
}

pub trait DuplicatePort: Send + Sync {
    fn groups(&self, query: &DuplicateQuery, cancel: &CancelToken) -> Result<DuplicateReading>;
}
