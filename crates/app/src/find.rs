use std::sync::Arc;

use disktop_core::domain::duplicates::KeepRule;
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::models::{Bytes, Capability, EntryKind, IndexedEntry, RawPath};
use disktop_core::domain::staleness::{StalenessBasis, staleness_basis};
use disktop_core::ports::inventory::InventoryPort;
use disktop_core::ports::scan::EntryFilter;
use disktop_core::{CancelToken, Error, Result};

use crate::duplicates::{DuplicateOutcome, DuplicateRequest, DuplicateService, scan_again};
use crate::explore::{ExploreOutcome, ExploreRequest, ExploreService, bounded_limit};

disktop_core::string_enum!(FindKind {
    Duplicates => "duplicates",
    Stale => "stale",
    Empty => "empty",
    Broken => "broken",
});

#[derive(Clone, Debug, PartialEq)]
pub struct FindRequest {
    pub kind: FindKind,
    pub scan_id: String,
    pub path: RawPath,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub rule: Option<KeepRule>,
    pub keep_under: Option<RawPath>,
    pub minimum_bytes: Option<Bytes>,
    pub stale_before_nanoseconds: Option<i128>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FindOutcome {
    Found {
        entries: Vec<IndexedEntry>,
        next_cursor: Option<String>,
    },
    Duplicates(DuplicateOutcome),
    Stale {
        entries: Vec<IndexedEntry>,
        next_cursor: Option<String>,
        basis: StalenessBasis,
    },
    Refused(OperationFailure),
    Unavailable(Capability),
}

pub const DEFAULT_DUPLICATE_MINIMUM_BYTES: Bytes = 1024 * 1024;

pub struct FindService {
    index: Arc<ExploreService>,
    duplicates: Arc<DuplicateService>,
    inventory: Arc<dyn InventoryPort>,
}

impl FindService {
    pub fn new(
        index: Arc<ExploreService>,
        duplicates: Arc<DuplicateService>,
        inventory: Arc<dyn InventoryPort>,
    ) -> Self {
        Self {
            index,
            duplicates,
            inventory,
        }
    }

    pub fn find(&self, request: &FindRequest, cancel: &CancelToken) -> Result<FindOutcome> {
        let mut basis = None;
        let filter = match request.kind {
            FindKind::Duplicates => {
                let wanted = DuplicateRequest {
                    scan_id: request.scan_id.clone(),
                    path: request.path.clone(),
                    rule: request.rule.unwrap_or(KeepRule::Oldest),
                    keep_under: request.keep_under.clone(),
                    minimum_bytes: request
                        .minimum_bytes
                        .unwrap_or(DEFAULT_DUPLICATE_MINIMUM_BYTES),
                    maximum_groups: request.limit.map(|limit| bounded_limit(Some(limit))),
                };
                return self
                    .duplicates
                    .find(&wanted, cancel)
                    .map(FindOutcome::Duplicates);
            }
            FindKind::Stale => {
                let Some(before) = request.stale_before_nanoseconds else {
                    return Ok(FindOutcome::Refused(OperationFailure::new(
                        OperationFailureCode::InvalidInput,
                        "A stale search needs a cutoff. Pass '--older-than DAYS' or set find.stale_after_days.",
                    )));
                };
                let options = self.inventory.mount_options_for(&request.path);
                basis = Some(staleness_basis(options.as_deref()));
                EntryFilter {
                    kinds: Some(vec![EntryKind::File]),
                    modified_before_nanoseconds: Some(before),
                    ..EntryFilter::default()
                }
            }
            FindKind::Empty => EntryFilter {
                kinds: Some(vec![EntryKind::Directory]),
                max_child_entries: Some(0),
                ..EntryFilter::default()
            },
            FindKind::Broken => EntryFilter {
                kinds: Some(vec![EntryKind::Symlink]),
                broken: Some(true),
                ..EntryFilter::default()
            },
        };

        let query = ExploreRequest {
            scan_id: request.scan_id.clone(),
            filter: Some(EntryFilter {
                under_path: Some(request.path.clone()),
                ..filter
            }),
            limit: request.limit,
            cursor: request.cursor.clone(),
            ..ExploreRequest::default()
        };
        let page = match self.index.page(&query, cancel) {
            Err(Error::StaleScanIndex { message, .. }) => {
                return Ok(FindOutcome::Refused(scan_again(&message, &request.path)));
            }
            Err(error) => return Err(error),
            Ok(ExploreOutcome::Unavailable(capability)) => {
                return Ok(FindOutcome::Unavailable(capability));
            }
            Ok(ExploreOutcome::Page(page)) => page,
        };
        let (entries, next_cursor) = (page.entries, page.next_cursor);
        Ok(match basis {
            Some(basis) => FindOutcome::Stale {
                entries,
                next_cursor,
                basis,
            },
            None => FindOutcome::Found {
                entries,
                next_cursor,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use disktop_core::domain::models::CapabilityStatus;
    use disktop_core::domain::staleness::AccessTimeConfidence;
    use disktop_core::ports::inventory::InventoryResult;
    use disktop_core::ports::scan::{EntryPage, EntryQuery, EntrySort, FileIndexPort, SortOrder};

    use super::*;
    use crate::duplicates::tests::{Port, reading};

    struct Index {
        reply: Result<EntryPage>,
        queries: Mutex<Vec<EntryQuery>>,
    }

    impl FileIndexPort for Index {
        fn query(&self, query: &EntryQuery, _cancel: &CancelToken) -> Result<EntryPage> {
            self.queries.lock().unwrap().push(query.clone());
            self.reply.clone()
        }
    }

    struct Mounts(Option<Vec<String>>);

    impl InventoryPort for Mounts {
        fn list(&self) -> InventoryResult {
            unreachable!("a search never lists devices")
        }

        fn mount_options_for(&self, _path: &RawPath) -> Option<Vec<String>> {
            self.0.clone()
        }
    }

    struct Fixture {
        index: Arc<Index>,
        port: Arc<Port>,
        service: FindService,
    }

    fn fixture(reply: Result<EntryPage>, options: Option<&[&str]>) -> Fixture {
        let index = Arc::new(Index {
            reply,
            queries: Mutex::default(),
        });
        let port = Port::new(Ok(reading(Vec::new())));
        let options = options.map(|options| options.iter().map(|&text| text.into()).collect());
        let service = FindService::new(
            Arc::new(ExploreService::new(index.clone(), None)),
            Arc::new(DuplicateService::new(port.clone())),
            Arc::new(Mounts(options)),
        );
        Fixture {
            index,
            port,
            service,
        }
    }

    fn request(kind: FindKind) -> FindRequest {
        FindRequest {
            kind,
            scan_id: "scan-1".into(),
            path: RawPath::from_utf8("/home/example"),
            limit: None,
            cursor: None,
            rule: None,
            keep_under: None,
            minimum_bytes: None,
            stale_before_nanoseconds: (kind == FindKind::Stale).then_some(1_700_000_000),
        }
    }

    fn one_page() -> EntryPage {
        EntryPage {
            next_cursor: Some("abcd".into()),
            ..EntryPage::default()
        }
    }

    #[test]
    fn each_search_is_one_filter_over_the_path_it_was_given() {
        let under_path = Some(RawPath::from_utf8("/home/example"));
        for (kind, filter) in [
            (
                FindKind::Empty,
                EntryFilter {
                    under_path: under_path.clone(),
                    kinds: Some(vec![EntryKind::Directory]),
                    max_child_entries: Some(0),
                    ..EntryFilter::default()
                },
            ),
            (
                FindKind::Broken,
                EntryFilter {
                    under_path: under_path.clone(),
                    kinds: Some(vec![EntryKind::Symlink]),
                    broken: Some(true),
                    ..EntryFilter::default()
                },
            ),
            (
                FindKind::Stale,
                EntryFilter {
                    under_path: under_path.clone(),
                    kinds: Some(vec![EntryKind::File]),
                    modified_before_nanoseconds: Some(1_700_000_000),
                    ..EntryFilter::default()
                },
            ),
        ] {
            let fixture = fixture(Ok(one_page()), None);
            let outcome = fixture.service.find(&request(kind), &CancelToken::new());
            let (FindOutcome::Found { next_cursor, .. } | FindOutcome::Stale { next_cursor, .. }) =
                outcome.unwrap()
            else {
                panic!("{kind:?} found no page");
            };
            assert_eq!(next_cursor.as_deref(), Some("abcd"));
            let queries = fixture.index.queries.lock().unwrap();
            assert_eq!(queries[0].filter, filter);
            assert_eq!(queries[0].sort, EntrySort::Allocated);
            assert_eq!(queries[0].order, SortOrder::Descending);
            assert_eq!(queries[0].limit, 50);
        }
    }

    #[test]
    fn stale_says_what_the_mount_lets_it_say() {
        for (options, confidence) in [
            (Some(&["rw", "relatime"][..]), AccessTimeConfidence::Coarse),
            (None, AccessTimeConfidence::Unknown),
        ] {
            let outcome = fixture(Ok(one_page()), options)
                .service
                .find(&request(FindKind::Stale), &CancelToken::new())
                .unwrap();
            let FindOutcome::Stale { basis, .. } = outcome else {
                panic!("{outcome:?}");
            };
            assert_eq!((basis.field, basis.confidence), ("modified", confidence));
        }
    }

    #[test]
    fn stale_without_a_cutoff_is_refused_and_asks_the_index_nothing() {
        let fixture = fixture(Ok(one_page()), None);
        let request = FindRequest {
            stale_before_nanoseconds: None,
            ..request(FindKind::Stale)
        };
        let outcome = fixture.service.find(&request, &CancelToken::new());
        let Ok(FindOutcome::Refused(failure)) = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(failure.code, OperationFailureCode::InvalidInput);
        assert!(fixture.index.queries.lock().unwrap().is_empty());
    }

    #[test]
    fn duplicates_go_to_the_duplicate_service_with_defaults_and_never_to_the_index() {
        let fixture = fixture(Ok(one_page()), None);
        let mut wanted = request(FindKind::Duplicates);
        let outcome = fixture.service.find(&wanted, &CancelToken::new());
        assert!(matches!(
            outcome,
            Ok(FindOutcome::Duplicates(DuplicateOutcome::Found { .. }))
        ));
        wanted.minimum_bytes = Some(4096);
        wanted.limit = Some(5000);
        fixture.service.find(&wanted, &CancelToken::new()).unwrap();
        let queries = fixture.port.queries.lock().unwrap();
        let asked: Vec<_> = queries
            .iter()
            .map(|query| (query.minimum_bytes, query.maximum_groups))
            .collect();
        assert_eq!(asked, [(1024 * 1024, None), (4096, Some(1000))]);
        assert!(fixture.index.queries.lock().unwrap().is_empty());
    }

    #[test]
    fn cancellation_reaches_every_kind_of_search() {
        let cancel = CancelToken::new();
        cancel.cancel();
        for kind in FindKind::ALL {
            let outcome = fixture(Ok(one_page()), None)
                .service
                .find(&request(*kind), &cancel);
            assert_eq!(outcome, Err(Error::Cancelled), "{kind:?}");
        }
    }

    #[test]
    fn an_unreadable_index_and_a_pruned_scan_are_answers_not_empty_results() {
        let capability = Capability {
            status: CapabilityStatus::UnsupportedKernel,
            explanation: "openat2 is unavailable".into(),
        };
        let stale = Error::StaleScanIndex {
            scan_id: "scan-1".into(),
            message: "That scan is not in the index.".into(),
        };
        for kind in [FindKind::Empty, FindKind::Broken, FindKind::Stale] {
            let find = |error: Error| {
                fixture(Err(error), None)
                    .service
                    .find(&request(kind), &CancelToken::new())
                    .unwrap()
            };
            assert_eq!(
                find(Error::CapabilityUnavailable(capability.clone())),
                FindOutcome::Unavailable(capability.clone())
            );
            let FindOutcome::Refused(failure) = find(stale.clone()) else {
                panic!("{kind:?} was not refused");
            };
            assert_eq!(failure.code, OperationFailureCode::InvalidInput);
            assert!(failure.message.contains("disktop scan /home/example"));
        }
    }
}
