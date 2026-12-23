use std::sync::Arc;

use disktop_core::domain::duplicates::{
    DuplicateGroup, KeepDecision, KeepRule, apply_keep_rule, reclaimable_bytes,
};
use disktop_core::domain::errors::{OperationFailure, OperationFailureCode};
use disktop_core::domain::models::{Bytes, Capability, RawPath, Warning};
use disktop_core::ports::duplicates::{DuplicatePort, DuplicateQuery};
use disktop_core::{CancelToken, Error, Result};

#[derive(Clone, Debug, PartialEq)]
pub struct DuplicateRequest {
    pub scan_id: String,
    pub path: RawPath,
    pub rule: KeepRule,
    pub keep_under: Option<RawPath>,
    pub minimum_bytes: Bytes,
    pub maximum_groups: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecidedGroup {
    pub group: DuplicateGroup,
    pub decision: KeepDecision,
    pub reclaimable_bytes: Bytes,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DuplicateOutcome {
    Found {
        groups: Vec<DecidedGroup>,
        reclaimable_bytes: Bytes,
        complete: bool,
        warnings: Vec<Warning>,
        candidates_read: u64,
        files_hashed: u64,
    },
    Refused(OperationFailure),
    Unavailable(Capability),
}

pub struct DuplicateService {
    port: Arc<dyn DuplicatePort>,
}

impl DuplicateService {
    pub fn new(port: Arc<dyn DuplicatePort>) -> Self {
        Self { port }
    }

    pub fn find(
        &self,
        request: &DuplicateRequest,
        cancel: &CancelToken,
    ) -> Result<DuplicateOutcome> {
        if request.rule == KeepRule::InPath && request.keep_under.is_none() {
            return Ok(DuplicateOutcome::Refused(OperationFailure::new(
                OperationFailureCode::InvalidInput,
                "'--keep in-path' needs '--keep-under PATH' to say which directory's copy survives.",
            )));
        }

        let query = DuplicateQuery {
            scan_id: request.scan_id.clone(),
            under_path: request.path.clone(),
            minimum_bytes: request.minimum_bytes,
            maximum_groups: request.maximum_groups,
            maximum_files_per_group: None,
        };
        let reading = match self.port.groups(&query, cancel) {
            Err(Error::CapabilityUnavailable(capability)) => {
                return Ok(DuplicateOutcome::Unavailable(capability));
            }
            Err(Error::StaleScanIndex { message, .. }) => {
                return Ok(DuplicateOutcome::Refused(scan_again(
                    &message,
                    &request.path,
                )));
            }
            other => other?,
        };

        let mut total: Bytes = 0;
        let groups = reading
            .groups
            .into_iter()
            .map(|group| {
                let decision = apply_keep_rule(&group, request.rule, request.keep_under.as_ref())?;
                let reclaimable = match decision {
                    KeepDecision::Decided { .. } => reclaimable_bytes(&group),
                    KeepDecision::Undecidable { .. } => 0,
                };
                total = total.saturating_add(reclaimable);
                Ok(DecidedGroup {
                    group,
                    decision,
                    reclaimable_bytes: reclaimable,
                })
            })
            .collect::<Result<_>>()?;

        Ok(DuplicateOutcome::Found {
            groups,
            reclaimable_bytes: total,
            complete: reading.complete,
            warnings: reading.warnings,
            candidates_read: reading.candidates_read,
            files_hashed: reading.files_hashed,
        })
    }
}

pub(crate) fn scan_again(message: &str, path: &RawPath) -> OperationFailure {
    OperationFailure::new(
        OperationFailureCode::InvalidInput,
        format!(
            "{message} Run 'disktop scan {}' and search again.",
            path.display()
        ),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use disktop_core::domain::duplicates::DuplicateFile;
    use disktop_core::domain::models::CapabilityStatus;
    use disktop_core::ports::duplicates::DuplicateReading;

    use super::*;

    const MIB: u64 = 1024 * 1024;

    pub(crate) struct Port {
        pub reply: Result<DuplicateReading>,
        pub queries: Mutex<Vec<DuplicateQuery>>,
    }

    impl Port {
        pub(crate) fn new(reply: Result<DuplicateReading>) -> Arc<Self> {
            Arc::new(Self {
                reply,
                queries: Mutex::default(),
            })
        }
    }

    impl DuplicatePort for Port {
        fn groups(&self, query: &DuplicateQuery, cancel: &CancelToken) -> Result<DuplicateReading> {
            self.queries.lock().unwrap().push(query.clone());
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            self.reply.clone()
        }
    }

    pub(crate) fn reading(groups: Vec<DuplicateGroup>) -> DuplicateReading {
        DuplicateReading {
            groups,
            complete: true,
            warnings: Vec::new(),
            candidates_read: 2,
            files_hashed: 2,
        }
    }

    fn group(apparent_bytes: u64, paths: &[&str]) -> DuplicateGroup {
        let files = (1..)
            .zip(paths)
            .map(|(order, path)| DuplicateFile {
                path: RawPath::from_utf8(path),
                device: 66306,
                inode: order,
                apparent_bytes,
                modified_nanoseconds: i128::from(order),
                owner_id: 1000,
                group_id: 1000,
                permissions: 0o644,
            })
            .collect();
        DuplicateGroup {
            apparent_bytes,
            digest: "b".repeat(64),
            files,
        }
    }

    fn pair() -> DuplicateGroup {
        group(
            MIB,
            &[
                "/home/example/Pictures/a.jpg",
                "/home/example/Downloads/a.jpg",
            ],
        )
    }

    fn request(rule: KeepRule, keep_under: Option<&str>) -> DuplicateRequest {
        DuplicateRequest {
            scan_id: "scan-7".into(),
            path: RawPath::from_utf8("/home/example"),
            rule,
            keep_under: keep_under.map(RawPath::from_utf8),
            minimum_bytes: MIB,
            maximum_groups: None,
        }
    }

    fn find(reply: Result<DuplicateReading>, request: &DuplicateRequest) -> DuplicateOutcome {
        DuplicateService::new(Port::new(reply))
            .find(request, &CancelToken::new())
            .unwrap()
    }

    #[test]
    fn each_group_comes_with_the_copy_kept_and_what_the_others_would_free() {
        let triple = group(
            500,
            &["/home/example/x", "/home/example/y", "/home/example/z"],
        );
        let outcome = find(
            Ok(reading(vec![pair(), triple])),
            &request(KeepRule::Oldest, None),
        );
        let DuplicateOutcome::Found {
            groups,
            reclaimable_bytes,
            complete,
            ..
        } = outcome
        else {
            panic!("{outcome:?}");
        };
        let KeepDecision::Decided { kept, .. } = &groups[0].decision else {
            panic!("undecided");
        };
        assert_eq!(kept.path.display(), "/home/example/Pictures/a.jpg");
        assert_eq!(reclaimable_bytes, MIB + 1000);
        assert!(complete);
    }

    #[test]
    fn the_search_passes_only_what_it_was_asked_for() {
        let port = Port::new(Ok(reading(Vec::new())));
        DuplicateService::new(port.clone())
            .find(&request(KeepRule::Newest, None), &CancelToken::new())
            .unwrap();
        assert_eq!(
            *port.queries.lock().unwrap(),
            [DuplicateQuery {
                scan_id: "scan-7".into(),
                under_path: RawPath::from_utf8("/home/example"),
                minimum_bytes: MIB,
                maximum_groups: None,
                maximum_files_per_group: None,
            }]
        );
    }

    #[test]
    fn an_incomplete_reading_keeps_its_warnings() {
        let warning = Warning::new("permission-denied", "one file could not be read");
        let partial = DuplicateReading {
            complete: false,
            warnings: vec![warning.clone()],
            ..reading(vec![pair()])
        };
        let outcome = find(Ok(partial), &request(KeepRule::Oldest, None));
        let DuplicateOutcome::Found {
            complete, warnings, ..
        } = outcome
        else {
            panic!("{outcome:?}");
        };
        assert!(!complete);
        assert_eq!(warnings, [warning]);
    }

    #[test]
    fn in_path_without_a_directory_is_refused_before_anything_is_read() {
        let port = Port::new(Ok(reading(vec![pair()])));
        let outcome = DuplicateService::new(port.clone())
            .find(&request(KeepRule::InPath, None), &CancelToken::new())
            .unwrap();
        let DuplicateOutcome::Refused(failure) = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(failure.code, OperationFailureCode::InvalidInput);
        assert!(failure.message.contains("--keep-under"));
        assert!(port.queries.lock().unwrap().is_empty());
    }

    #[test]
    fn an_undecided_group_is_listed_and_frees_nothing() {
        let request = request(KeepRule::InPath, Some("/home/example/Music"));
        let outcome = find(Ok(reading(vec![pair()])), &request);
        let DuplicateOutcome::Found {
            groups,
            reclaimable_bytes,
            ..
        } = outcome
        else {
            panic!("{outcome:?}");
        };
        assert_eq!(groups.len(), 1);
        assert!(matches!(
            groups[0].decision,
            KeepDecision::Undecidable { .. }
        ));
        assert_eq!((groups[0].reclaimable_bytes, reclaimable_bytes), (0, 0));
    }

    #[test]
    fn a_missing_capability_and_a_pruned_scan_are_answers_not_empty_results() {
        let capability = Capability {
            status: CapabilityStatus::MissingTool,
            explanation: "the helper is not installed".into(),
        };
        let request = request(KeepRule::Oldest, None);
        assert_eq!(
            find(
                Err(Error::CapabilityUnavailable(capability.clone())),
                &request
            ),
            DuplicateOutcome::Unavailable(capability)
        );
        let stale = Error::StaleScanIndex {
            scan_id: "scan-7".into(),
            message: "That scan is not in the index.".into(),
        };
        assert_eq!(
            find(Err(stale), &request),
            DuplicateOutcome::Refused(OperationFailure::new(
                OperationFailureCode::InvalidInput,
                "That scan is not in the index. Run 'disktop scan /home/example' and search again."
            ))
        );
    }
}
