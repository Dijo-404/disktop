use std::sync::Arc;

use disktop_core::domain::models::{
    Bytes, Capability, EntryKind, IndexedEntry, NotEntered, RawPath,
};
pub use disktop_core::domain::staleness::older_than_nanoseconds;
use disktop_core::ports::accounts::AccountNamesPort;
use disktop_core::ports::scan::{
    EntryFilter, EntryQuery, EntrySort, FileIndexPort, SortOrder, TypeTotal,
};
use disktop_core::{CancelToken, Error, Result};

pub const MAX_PAGE: usize = 1000;
pub const DEFAULT_PAGE: usize = 50;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExploreRequest {
    pub scan_id: String,
    pub filter: Option<EntryFilter>,
    pub sort: Option<EntrySort>,
    pub order: Option<SortOrder>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub include_type_totals: bool,
    pub include_owner_totals: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerShare {
    pub owner_id: u64,
    pub name: Option<String>,
    pub entries: u64,
    pub allocated_bytes: Bytes,
    pub apparent_bytes: Bytes,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExplorePage {
    pub entries: Vec<IndexedEntry>,
    pub next_cursor: Option<String>,
    pub type_totals: Option<Vec<TypeTotal>>,
    pub owners: Option<Vec<OwnerShare>>,
    pub names_read: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExploreOutcome {
    Page(ExplorePage),
    Unavailable(Capability),
}

pub struct ExploreService {
    index: Arc<dyn FileIndexPort>,
    accounts: Option<Arc<dyn AccountNamesPort>>,
}

impl ExploreService {
    pub fn new(index: Arc<dyn FileIndexPort>, accounts: Option<Arc<dyn AccountNamesPort>>) -> Self {
        Self { index, accounts }
    }

    pub fn page(&self, request: &ExploreRequest, cancel: &CancelToken) -> Result<ExploreOutcome> {
        stop_if_cancelled(cancel)?;
        let query = EntryQuery {
            scan_id: request.scan_id.clone(),
            filter: request.filter.clone().unwrap_or_default(),
            sort: request.sort.unwrap_or(EntrySort::Allocated),
            order: request.order.unwrap_or(SortOrder::Descending),
            limit: bounded_limit(request.limit),
            cursor: request.cursor.clone(),
            include_type_totals: request.include_type_totals,
            include_owner_totals: request.include_owner_totals,
        };
        let page = match self.index.query(&query, cancel) {
            Err(Error::CapabilityUnavailable(capability)) => {
                return Ok(ExploreOutcome::Unavailable(capability));
            }
            other => other?,
        };
        stop_if_cancelled(cancel)?;

        let mut names_read = None;
        let owners = page.owner_totals.map(|totals| {
            let names = self
                .accounts
                .as_ref()
                .map(|accounts| accounts.names())
                .unwrap_or_default();
            names_read = Some(!names.is_empty());
            totals
                .into_iter()
                .map(|owner| OwnerShare {
                    owner_id: owner.owner_id,
                    name: names.get(&owner.owner_id).cloned(),
                    entries: owner.entries,
                    allocated_bytes: owner.allocated_bytes,
                    apparent_bytes: owner.apparent_bytes,
                })
                .collect()
        });
        Ok(ExploreOutcome::Page(ExplorePage {
            entries: page.entries,
            next_cursor: page.next_cursor,
            type_totals: page.type_totals,
            owners,
            names_read,
        }))
    }
}

fn stop_if_cancelled(cancel: &CancelToken) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(())
}

pub fn unentered_reason(entry: &IndexedEntry, excluded_mounts: &[RawPath]) -> Option<&'static str> {
    if entry.kind != EntryKind::Directory || entry.child_entries.is_some() {
        return None;
    }
    let reason = match entry.not_entered {
        Some(reason) => reason,
        None if excluded_mounts.contains(&entry.path) => NotEntered::OtherFilesystem,
        None => NotEntered::Permission,
    };
    Some(match reason {
        NotEntered::Permission => "unreadable, size unknown",
        NotEntered::OtherFilesystem => "another mount, not scanned",
        NotEntered::Snapshot => "snapshot, not counted",
        NotEntered::Depth => "below the depth limit, size unknown",
        NotEntered::Excluded => "excluded, not scanned",
        NotEntered::Changed => "changed during the scan, size unknown",
        NotEntered::Error => "could not be read, size unknown",
    })
}

pub fn bounded_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE)
}

pub fn parse_size(text: &str) -> Option<Bytes> {
    let text = text.trim();
    let digits_end = text
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(text.len());
    let (digits, suffix) = text.split_at(digits_end);
    if digits.is_empty() {
        return None;
    }
    let suffix = suffix.trim_start().to_ascii_uppercase();
    let multiplier = match suffix.as_str() {
        "" | "B" => 1,
        _ => {
            let exponent = "KMGTPE".find(suffix.chars().next()?)? as u32 + 1;
            match &suffix[1..] {
                "" | "B" => 1000_u64.pow(exponent),
                "IB" => 1024_u64.pow(exponent),
                _ => return None,
            }
        }
    };
    let value = digits.parse::<u64>().unwrap_or(u64::MAX);
    Some(value.saturating_mul(multiplier))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use disktop_core::domain::models::CapabilityStatus;
    use disktop_core::ports::scan::{EntryPage, OwnerTotal};

    use super::*;

    type Reply = dyn Fn(&CancelToken) -> Result<EntryPage> + Send + Sync;

    struct Index {
        queries: Mutex<Vec<EntryQuery>>,
        reply: Box<Reply>,
    }

    impl Index {
        fn new(
            reply: impl Fn(&CancelToken) -> Result<EntryPage> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                queries: Mutex::default(),
                reply: Box::new(reply),
            })
        }
    }

    impl FileIndexPort for Index {
        fn query(&self, query: &EntryQuery, cancel: &CancelToken) -> Result<EntryPage> {
            self.queries.lock().unwrap().push(query.clone());
            (self.reply)(cancel)
        }
    }

    struct Names(BTreeMap<u64, String>);

    impl AccountNamesPort for Names {
        fn names(&self) -> BTreeMap<u64, String> {
            self.0.clone()
        }
    }

    fn first_page() -> ExploreRequest {
        ExploreRequest {
            scan_id: "scan-1".into(),
            ..ExploreRequest::default()
        }
    }

    #[test]
    fn cancellation_reaches_the_index_and_no_cancelled_query_starts() {
        let index = Index::new(|cancel| {
            cancel.cancel();
            Ok(EntryPage::default())
        });
        let service = ExploreService::new(index.clone(), None);
        let cancel = CancelToken::new();
        for _ in 0..2 {
            assert_eq!(service.page(&first_page(), &cancel), Err(Error::Cancelled));
        }
        assert_eq!(index.queries.lock().unwrap().len(), 1);
    }

    #[test]
    fn one_bounded_page_is_asked_for_with_defaults_filled_in() {
        let index = Index::new(|_| {
            Ok(EntryPage {
                next_cursor: Some("abcd".into()),
                ..EntryPage::default()
            })
        });
        let outcome = ExploreService::new(index.clone(), None)
            .page(&first_page(), &CancelToken::new())
            .unwrap();
        let ExploreOutcome::Page(page) = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(page.next_cursor.as_deref(), Some("abcd"));
        assert_eq!((page.owners, page.names_read), (None, None));
        let queries = index.queries.lock().unwrap();
        assert_eq!(queries[0].sort, EntrySort::Allocated);
        assert_eq!(queries[0].order, SortOrder::Descending);
        assert_eq!(queries[0].limit, 50);
    }

    #[test]
    fn a_missing_capability_is_an_answer_and_a_pruned_scan_is_an_error() {
        let capability = Capability {
            status: CapabilityStatus::UnsupportedKernel,
            explanation: "openat2 is unavailable.".into(),
        };
        let stale = Error::StaleScanIndex {
            scan_id: "scan-1".into(),
            message: "That scan is not in the index.".into(),
        };
        for (error, expected) in [
            (
                Error::CapabilityUnavailable(capability.clone()),
                Ok(ExploreOutcome::Unavailable(capability)),
            ),
            (stale.clone(), Err(stale)),
        ] {
            let index = Index::new(move |_| Err(error.clone()));
            let page = ExploreService::new(index, None).page(&first_page(), &CancelToken::new());
            assert_eq!(page, expected);
        }
    }

    #[test]
    fn owner_totals_are_joined_to_names_and_say_whether_names_were_read() {
        for (names, name, read) in [
            (
                BTreeMap::from([(1000, "alice".into())]),
                Some("alice"),
                true,
            ),
            (BTreeMap::new(), None, false),
        ] {
            let index = Index::new(|_| {
                Ok(EntryPage {
                    owner_totals: Some(vec![OwnerTotal {
                        owner_id: 1000,
                        entries: 1,
                        allocated_bytes: 2,
                        apparent_bytes: 3,
                    }]),
                    ..EntryPage::default()
                })
            });
            let service = ExploreService::new(index, Some(Arc::new(Names(names))));
            let Ok(ExploreOutcome::Page(page)) = service.page(&first_page(), &CancelToken::new())
            else {
                panic!("no page");
            };
            let share = OwnerShare {
                owner_id: 1000,
                name: name.map(str::to_owned),
                entries: 1,
                allocated_bytes: 2,
                apparent_bytes: 3,
            };
            assert_eq!(page.owners, Some(vec![share]));
            assert_eq!(page.names_read, Some(read));
        }
    }

    #[test]
    fn a_page_size_is_clamped_to_what_the_contract_allows() {
        for (asked, given) in [(None, 50), (Some(0), 1), (Some(7), 7), (Some(10_000), 1000)] {
            assert_eq!(bounded_limit(asked), given);
        }
    }

    #[test]
    fn sizes_parse_in_both_unit_bases() {
        for (text, bytes) in [
            ("4096", Some(4096)),
            (" 12b ", Some(12)),
            ("1GiB", Some(1 << 30)),
            ("1GB", Some(1_000_000_000)),
            ("2k", Some(2000)),
            ("500 MB", Some(500_000_000)),
            ("1kib", Some(1024)),
            ("9007199254740993", Some(9_007_199_254_740_993)),
            ("15EiB", Some(15 << 60)),
            ("16EiB", Some(u64::MAX)),
            ("99999999999999999999", Some(u64::MAX)),
            ("0EiB", Some(0)),
            ("big", None),
            ("", None),
            ("GiB", None),
            ("-1", None),
            ("1.5GiB", None),
            ("1Gi", None),
            ("1Bi", None),
            ("1\u{e9}B", None),
        ] {
            assert_eq!(parse_size(text), bytes, "{text}");
        }
    }
}
