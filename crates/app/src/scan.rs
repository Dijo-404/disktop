use std::sync::Arc;

use disktop_core::domain::models::{Bytes, Capability, RawPath, ScanCompleteness, Warning};
use disktop_core::domain::paths::is_within;
use disktop_core::ports::scan::{Accounting, ScanEvent, ScanPort, ScanRequest, ScanTotals};
use disktop_core::{CancelToken, Error, Result};

#[derive(Clone, Debug, PartialEq)]
pub struct ScanSettings {
    pub cross_filesystems: bool,
    pub accounting: Accounting,
    pub excludes: Vec<RawPath>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScanProgress {
    pub scanned_entries: u64,
    pub processed_bytes: Bytes,
    pub inaccessible_directories: u64,
    pub current_path: Option<RawPath>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScanSummary {
    pub scan_id: String,
    pub accounting: Accounting,
    pub roots: Vec<RawPath>,
    pub completeness: ScanCompleteness,
    pub totals: ScanTotals,
    pub filesystems: Vec<String>,
    pub cross_filesystems: bool,
    pub max_depth: Option<u64>,
    pub administrator: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ScanOutcome {
    Scanned(ScanSummary),
    Unavailable(Capability),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScanOverrides {
    pub accounting: Option<Accounting>,
    pub cross_filesystems: Option<bool>,
    pub throttle_bytes_per_second: Option<u64>,
    pub max_depth: Option<u64>,
    pub admin: bool,
}

pub struct ScanService {
    scanner: Arc<dyn ScanPort>,
    settings: ScanSettings,
}

impl ScanService {
    pub fn new(scanner: Arc<dyn ScanPort>, settings: ScanSettings) -> Self {
        Self { scanner, settings }
    }

    pub fn run(
        &self,
        roots: &[RawPath],
        overrides: &ScanOverrides,
        on_progress: &mut dyn FnMut(ScanProgress),
        cancel: &CancelToken,
    ) -> Result<ScanOutcome> {
        if roots.is_empty() {
            return Err(Error::Invalid("A scan needs at least one root".into()));
        }
        let settings = &self.settings;
        let request = ScanRequest {
            roots: roots.to_vec(),
            cross_filesystems: overrides
                .cross_filesystems
                .unwrap_or(settings.cross_filesystems),
            excludes: applicable_excludes(&settings.excludes, roots),
            accounting: overrides.accounting.unwrap_or(settings.accounting),
            throttle_bytes_per_second: overrides.throttle_bytes_per_second,
            max_depth: overrides.max_depth,
            admin: overrides.admin,
        };

        let mut summary = None;
        let ran = self.scanner.run(
            &request,
            &mut |event| match event {
                ScanEvent::Progress {
                    scanned_entries,
                    processed_bytes,
                    inaccessible_directories,
                    current_path,
                } => on_progress(ScanProgress {
                    scanned_entries,
                    processed_bytes,
                    inaccessible_directories,
                    current_path,
                }),
                ScanEvent::Complete {
                    scan_id,
                    accounting,
                    roots,
                    completeness,
                    totals,
                    filesystems,
                } => {
                    summary = Some(ScanSummary {
                        scan_id,
                        accounting,
                        roots,
                        completeness,
                        totals,
                        filesystems,
                        cross_filesystems: request.cross_filesystems,
                        max_depth: request.max_depth,
                        administrator: request.admin,
                    });
                }
            },
            cancel,
        );
        match ran {
            Err(Error::CapabilityUnavailable(capability)) => {
                Ok(ScanOutcome::Unavailable(capability))
            }
            Err(error) => Err(error),
            Ok(()) => summary
                .map(ScanOutcome::Scanned)
                .ok_or_else(|| Error::Internal("The scan ended without a result.".into())),
        }
    }
}

pub fn applicable_excludes(excludes: &[RawPath], roots: &[RawPath]) -> Vec<RawPath> {
    excludes
        .iter()
        .filter(|exclude| {
            !roots
                .iter()
                .any(|root| is_within(exclude.bytes(), root.bytes()))
        })
        .cloned()
        .collect()
}

pub fn ordered_warnings(completeness: &ScanCompleteness) -> Vec<Warning> {
    let mut warnings = completeness.warnings.clone();
    warnings.sort_by_key(|warning| match warning.code.as_str() {
        "cancelled" => 0,
        "inaccessible-directory" => 1,
        "unreadable-entry" => 2,
        _ => 3,
    });
    warnings
}

pub fn unreadable_entries(completeness: &ScanCompleteness, roots: &[RawPath]) -> Option<String> {
    let entries: Vec<_> = completeness
        .warnings
        .iter()
        .filter(|warning| warning.code == "unreadable-entry")
        .collect();
    if entries.is_empty() {
        return None;
    }
    let below = |root: &&RawPath| {
        entries.iter().all(|entry| {
            let path = entry.path.as_ref();
            path.is_some_and(|path| is_within(root.bytes(), path.bytes()))
        })
    };
    let place = roots
        .iter()
        .filter(below)
        .max_by_key(|root| root.bytes().len())
        .and_then(|root| root.display().rsplit('/').next().map(str::to_owned))
        .filter(|name| !name.is_empty())
        .map_or_else(String::new, |name| format!(" on {name}"));
    let more = completeness.warnings.iter().any(|warning| {
        warning.code == "warnings-truncated" && warning.message.contains("'unreadable-entry'")
    });
    Some(format!(
        "{}{} item{}{place} could not be read: the disk reported an error.",
        if more { "At least " } else { "" },
        entries.len(),
        if entries.len() == 1 { "" } else { "s" },
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use disktop_core::domain::models::CapabilityStatus;

    use super::*;

    struct Scanner {
        reply: Result<Vec<ScanEvent>>,
        requests: Mutex<Vec<ScanRequest>>,
    }

    impl ScanPort for Scanner {
        fn run(
            &self,
            request: &ScanRequest,
            on_event: &mut dyn FnMut(ScanEvent),
            _cancel: &CancelToken,
        ) -> Result<()> {
            self.requests.lock().unwrap().push(request.clone());
            self.reply.clone()?.into_iter().for_each(on_event);
            Ok(())
        }
    }

    fn paths(texts: &[&str]) -> Vec<RawPath> {
        texts.iter().map(|text| RawPath::from_utf8(text)).collect()
    }

    fn progress(scanned_entries: u64) -> ScanEvent {
        ScanEvent::Progress {
            scanned_entries,
            processed_bytes: 1024,
            inaccessible_directories: 0,
            current_path: None,
        }
    }

    fn complete(completeness: ScanCompleteness) -> ScanEvent {
        ScanEvent::Complete {
            scan_id: "scan-1".into(),
            accounting: Accounting::Allocated,
            roots: paths(&["/home/example"]),
            completeness,
            totals: ScanTotals {
                allocated_bytes: 8192,
                apparent_bytes: 4096,
                shared_bytes: 0,
            },
            filesystems: vec!["2049".into()],
        }
    }

    fn run(
        reply: Result<Vec<ScanEvent>>,
        roots: &[&str],
        overrides: ScanOverrides,
    ) -> (Result<ScanOutcome>, Vec<u64>, Vec<ScanRequest>) {
        let scanner = Arc::new(Scanner {
            reply,
            requests: Mutex::default(),
        });
        let settings = ScanSettings {
            cross_filesystems: false,
            accounting: Accounting::Allocated,
            excludes: paths(&["/proc", "/run"]),
        };
        let mut seen = Vec::new();
        let outcome = ScanService::new(scanner.clone(), settings).run(
            &paths(roots),
            &overrides,
            &mut |progress| seen.push(progress.scanned_entries),
            &CancelToken::new(),
        );
        let requests = scanner.requests.lock().unwrap().clone();
        (outcome, seen, requests)
    }

    #[test]
    fn progress_arrives_in_order_and_the_summary_records_what_was_asked() {
        let events = vec![
            progress(10),
            progress(20),
            complete(ScanCompleteness {
                complete: true,
                ..ScanCompleteness::default()
            }),
        ];
        let overrides = ScanOverrides {
            cross_filesystems: Some(true),
            throttle_bytes_per_second: Some(7),
            max_depth: Some(6),
            admin: true,
            ..ScanOverrides::default()
        };
        let (outcome, seen, requests) = run(Ok(events), &["/home/example"], overrides);
        let Ok(ScanOutcome::Scanned(summary)) = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(seen, [10, 20]);
        assert_eq!(summary.totals.allocated_bytes, 8192);
        assert!(summary.cross_filesystems && summary.administrator && requests[0].admin);
        assert_eq!(summary.max_depth, Some(6));
        assert_eq!(requests[0].throttle_bytes_per_second, Some(7));
    }

    #[test]
    fn a_partial_scan_still_returns_a_summary_that_says_so() {
        let partial = ScanCompleteness {
            warnings: vec![Warning::new("inaccessible-directory", "Permission denied.")],
            ..ScanCompleteness::default()
        };
        let (outcome, ..) = run(
            Ok(vec![complete(partial.clone())]),
            &["/home"],
            ScanOverrides::default(),
        );
        let Ok(ScanOutcome::Scanned(summary)) = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(summary.completeness, partial);
    }

    #[test]
    fn a_scan_that_cannot_answer_is_never_an_empty_one() {
        let capability = Capability {
            status: CapabilityStatus::UnsupportedKernel,
            explanation: "openat2 is unavailable.".into(),
        };
        let lost = Error::Internal("lost".into());
        let unfinished = Error::Internal("The scan ended without a result.".into());
        for (reply, roots, expected) in [
            (
                Err(Error::CapabilityUnavailable(capability.clone())),
                &["/home"][..],
                Ok(ScanOutcome::Unavailable(capability)),
            ),
            (Err(lost.clone()), &["/home"], Err(lost)),
            (Ok(vec![progress(1)]), &["/home"], Err(unfinished)),
            (
                Ok(Vec::new()),
                &[],
                Err(Error::Invalid("A scan needs at least one root".into())),
            ),
        ] {
            assert_eq!(run(reply, roots, ScanOverrides::default()).0, expected);
        }
    }

    #[test]
    fn an_exclude_that_holds_the_chosen_root_does_not_apply_to_it() {
        for (roots, kept) in [
            (&["/"][..], &["/proc", "/run"][..]),
            (&["/run"], &["/proc"]),
            (&["/run/media/me/disk"], &["/proc"]),
            (&["/runner"], &["/proc", "/run"]),
        ] {
            let (.., requests) = run(Ok(Vec::new()), roots, ScanOverrides::default());
            assert_eq!(requests[0].excludes, paths(kept), "{roots:?}");
        }
    }

    #[test]
    fn unreadable_entries_are_counted_and_placed_on_the_disk_that_holds_them_all() {
        let roots = paths(&["/", "/run/media/me/Windows"]);
        let said = |found: &[&str], others: &[Warning]| {
            let entries = found.iter().map(|path| Warning {
                path: Some(RawPath::from_utf8(path)),
                ..Warning::new("unreadable-entry", "Invalid argument")
            });
            let completeness = ScanCompleteness {
                warnings: entries.chain(others.iter().cloned()).collect(),
                ..ScanCompleteness::default()
            };
            unreadable_entries(&completeness, &roots)
        };
        let (one, two) = ("/run/media/me/Windows/a", "/run/media/me/Windows/b/c");
        assert_eq!(
            said(&[], &[Warning::new("inaccessible-directory", "")]),
            None
        );
        assert_eq!(
            said(&[one], &[]).unwrap(),
            "1 item on Windows could not be read: the disk reported an error."
        );
        assert!(
            said(&[one, two], &[])
                .unwrap()
                .starts_with("2 items on Windows could")
        );
        assert!(
            said(&[one, "/etc/x"], &[])
                .unwrap()
                .starts_with("2 items could")
        );
        let truncated = "9 further 'unreadable-entry' warnings were counted but not listed.";
        assert!(
            said(&[one], &[Warning::new("warnings-truncated", truncated)])
                .unwrap()
                .starts_with("At least 1 item on Windows")
        );
    }

    #[test]
    fn cancellation_and_denied_directories_are_the_warnings_shown_first() {
        let completeness = ScanCompleteness {
            warnings: [
                "symlink-not-followed",
                "unreadable-entry",
                "inaccessible-directory",
                "cancelled",
            ]
            .map(|code| Warning::new(code, ""))
            .to_vec(),
            ..ScanCompleteness::default()
        };
        let codes: Vec<_> = ordered_warnings(&completeness)
            .into_iter()
            .map(|warning| warning.code)
            .collect();
        assert_eq!(
            codes,
            [
                "cancelled",
                "inaccessible-directory",
                "unreadable-entry",
                "symlink-not-followed"
            ]
        );
    }
}
