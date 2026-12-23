use std::collections::BTreeMap;

pub trait AccountNamesPort: Send + Sync {
    fn names(&self) -> BTreeMap<u64, String>;
}
