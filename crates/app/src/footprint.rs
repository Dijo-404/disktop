use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use disktop_core::domain::findings::{
    CategoryTotal, Finding, FindingCategory, FindingSize, SizeBasis, category_totals,
    deduplicate_findings, order_findings,
};
use disktop_core::domain::models::{Capability, CapabilityStatus, RawPath, Warning};
use disktop_core::domain::paths::sanitize_text;
use disktop_core::ports::providers::{
    DiscoveryEnvironment, FindingProvider, FootprintMeasurement, FootprintPort,
};
use disktop_core::{CancelToken, Error, Result};

const CONCURRENCY: usize = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderReport {
    pub provider_id: String,
    pub version: u32,
    pub capability: Capability,
    pub findings: usize,
    pub complete: bool,
    pub ran: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FootprintSummary {
    pub findings: Vec<Finding>,
    pub providers: Vec<ProviderReport>,
    pub warnings: Vec<Warning>,
    pub complete: bool,
    pub category_totals: Vec<CategoryTotal>,
    pub measured: bool,
    pub capability: Capability,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FootprintRequest {
    pub categories: Option<Vec<FindingCategory>>,
    pub measure_sizes: bool,
}

pub struct FootprintService {
    providers: Vec<Arc<dyn FindingProvider>>,
    environment: DiscoveryEnvironment,
    footprints: Arc<dyn FootprintPort>,
}

struct Answer {
    report: ProviderReport,
    findings: Vec<Finding>,
    warnings: Vec<Warning>,
}

impl FootprintService {
    pub fn new(
        providers: Vec<Arc<dyn FindingProvider>>,
        environment: DiscoveryEnvironment,
        footprints: Arc<dyn FootprintPort>,
    ) -> Self {
        Self {
            providers,
            environment,
            footprints,
        }
    }

    pub fn discover(
        &self,
        request: &FootprintRequest,
        cancel: &CancelToken,
    ) -> Result<FootprintSummary> {
        let wanted = request
            .categories
            .as_deref()
            .filter(|categories| !categories.is_empty());
        let wants = |category: &FindingCategory| wanted.is_none_or(|all| all.contains(category));
        let selected: Vec<&dyn FindingProvider> = self
            .providers
            .iter()
            .map(AsRef::as_ref)
            .filter(|provider| wanted.is_none() || provider.categories().iter().any(wants))
            .collect();

        if cancel.is_cancelled() {
            return Ok(FootprintSummary {
                findings: vec![],
                providers: vec![],
                warnings: vec![Warning::new(
                    "cancelled",
                    "Discovery was cancelled before any detector ran.",
                )],
                complete: false,
                category_totals: vec![],
                measured: false,
                capability: ran(&[], selected.len()),
            });
        }

        let mut providers = Vec::new();
        let mut warnings = Vec::new();
        let mut found = Vec::new();
        for answer in ask_all(&selected, &self.environment, cancel) {
            providers.push(answer.report);
            warnings.extend(answer.warnings);
            found.extend(answer.findings);
        }
        let mut complete = providers.iter().all(|report| report.complete);
        if cancel.is_cancelled() {
            warnings.push(Warning::new(
                "cancelled",
                "Discovery was cancelled before every detector answered.",
            ));
            complete = false;
        }

        found.retain(|finding| wants(&finding.category));
        let mut findings = deduplicate_findings(&found).kept;
        let mut measured = false;
        if request.measure_sizes {
            let measurement = measure(&mut findings, self.footprints.as_ref(), cancel)?;
            warnings.extend(measurement.warnings);
            complete &= measurement.complete;
            measured = measurement.measured;
        }

        let findings = order_findings(&findings);
        Ok(FootprintSummary {
            category_totals: category_totals(&findings),
            capability: ran(&providers, selected.len()),
            findings,
            providers,
            warnings,
            complete,
            measured,
        })
    }
}

fn ran(reports: &[ProviderReport], selected: usize) -> Capability {
    let ran = reports.iter().filter(|report| report.ran).count();
    Capability {
        status: CapabilityStatus::Available,
        explanation: format!("{ran} of {selected} detectors ran."),
    }
}

fn ask_all(
    providers: &[&dyn FindingProvider],
    environment: &DiscoveryEnvironment,
    cancel: &CancelToken,
) -> Vec<Answer> {
    let next = AtomicUsize::new(0);
    let answers = Mutex::new(BTreeMap::new());
    thread::scope(|scope| {
        for _ in 0..CONCURRENCY.min(providers.len()) {
            scope.spawn(|| {
                while !cancel.is_cancelled() {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(provider) = providers.get(index) else {
                        break;
                    };
                    let answer = ask(*provider, environment, cancel);
                    answers
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(index, answer);
                }
            });
        }
    });
    answers
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
        .into_values()
        .collect()
}

fn ask(
    provider: &dyn FindingProvider,
    environment: &DiscoveryEnvironment,
    cancel: &CancelToken,
) -> Answer {
    let id = provider.id();
    let capability = match provider.probe(environment, cancel) {
        Ok(capability) => capability,
        Err(error) => return failed(provider, &error, "could not be probed"),
    };
    if capability.status != CapabilityStatus::Available {
        let denied = capability.status == CapabilityStatus::PermissionDenied;
        let warnings = if denied {
            let message = format!("{id} was denied: {}", capability.explanation);
            vec![Warning::new("provider-denied", message)]
        } else {
            vec![]
        };
        return Answer {
            report: ProviderReport {
                provider_id: id.into(),
                version: provider.version(),
                capability,
                findings: 0,
                complete: !denied,
                ran: false,
            },
            findings: vec![],
            warnings,
        };
    }

    let mut result = match provider.discover(environment, cancel) {
        Ok(result) => result,
        Err(error) => return failed(provider, &error, "failed while discovering"),
    };
    let discovered = result.findings.len();
    result
        .findings
        .truncate(environment.max_findings_per_provider);
    let listed = result.findings.len();
    if listed < discovered {
        result.complete = false;
        result.warnings.push(Warning::new(
            "findings-truncated",
            format!("{id} found {discovered} items; only the first {listed} are listed."),
        ));
    }
    Answer {
        report: ProviderReport {
            provider_id: id.into(),
            version: provider.version(),
            capability,
            findings: listed,
            complete: result.complete,
            ran: true,
        },
        findings: result.findings,
        warnings: result.warnings,
    }
}

fn failed(provider: &dyn FindingProvider, error: &Error, what: &str) -> Answer {
    let id = provider.id();
    let detail = sanitize_text(&error.to_string());
    let (status, code) = match error {
        Error::CapabilityUnavailable(capability)
            if capability.status == CapabilityStatus::PermissionDenied =>
        {
            (CapabilityStatus::PermissionDenied, "provider-denied")
        }
        _ => (CapabilityStatus::Available, "provider-failed"),
    };
    Answer {
        report: ProviderReport {
            provider_id: id.into(),
            version: provider.version(),
            capability: Capability {
                status,
                explanation: format!("{id} {what} and reported nothing: {detail}"),
            },
            findings: 0,
            complete: false,
            ran: false,
        },
        findings: vec![],
        warnings: vec![Warning::new(code, format!("{id} {what}: {detail}"))],
    }
}

struct Measurement {
    warnings: Vec<Warning>,
    measured: bool,
    complete: bool,
}

fn measure(
    findings: &mut [Finding],
    footprints: &dyn FootprintPort,
    cancel: &CancelToken,
) -> Result<Measurement> {
    let mut wanted: Vec<RawPath> = Vec::new();
    for finding in findings.iter() {
        if finding.size.basis == SizeBasis::Unknown {
            wanted.extend(finding.paths.iter().cloned());
        }
    }
    wanted.sort();
    wanted.dedup();
    if wanted.is_empty() {
        return Ok(Measurement {
            warnings: vec![],
            measured: true,
            complete: true,
        });
    }

    let reading = footprints.measure(&wanted, cancel)?;
    let by_path: BTreeMap<&RawPath, &FootprintMeasurement> = reading
        .measurements
        .iter()
        .filter(|measurement| measurement.bytes.is_some())
        .map(|measurement| (&measurement.path, measurement))
        .collect();
    for finding in findings {
        if finding.size.basis == SizeBasis::Unknown
            && let Some(size) = combined_size(&finding.paths, &by_path)
        {
            finding.size = size;
        }
    }

    let unmeasured: Vec<_> = wanted
        .iter()
        .filter(|path| !by_path.contains_key(path))
        .collect();
    let complete = unmeasured.is_empty() && reading.complete;
    let measured = !by_path.is_empty();
    let mut warnings = reading.warnings;
    if !complete && warnings.is_empty() {
        let message = if unmeasured.is_empty() {
            "Part of what was measured could not be read or is excluded from scans, so sizes may be larger than shown.".into()
        } else {
            format!(
                "{} requested footprint(s) could not be measured; their sizes remain unknown.",
                unmeasured.len()
            )
        };
        let path = match unmeasured[..] {
            [path] => Some(path.clone()),
            _ => None,
        };
        warnings.push(Warning {
            path,
            ..Warning::new("measurement-incomplete", message)
        });
    }
    Ok(Measurement {
        warnings,
        measured,
        complete,
    })
}

fn combined_size(
    paths: &[RawPath],
    by_path: &BTreeMap<&RawPath, &FootprintMeasurement>,
) -> Option<FindingSize> {
    let parts: Vec<_> = paths
        .iter()
        .map(|path| by_path.get(path).copied())
        .collect::<Option<_>>()?;
    let mut explanations: Vec<&str> = Vec::new();
    for part in &parts {
        if !explanations.contains(&part.explanation.as_str()) {
            explanations.push(&part.explanation);
        }
    }
    Some(FindingSize {
        bytes: Some(
            parts
                .iter()
                .filter_map(|part| part.bytes)
                .fold(0, u64::saturating_add),
        ),
        basis: parts.first()?.basis,
        explanation: explanations.join(" "),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::findings::FindingConfidence;
    use disktop_core::domain::time::Timestamp;
    use disktop_core::ports::providers::{
        DiscoveryResult, FootprintReading, IndexEntries, IndexSearch, IndexSearchPort,
        OwnerUsageReading, PathFacts, PathProbe, ToolOutput, ToolPort,
    };
    use disktop_core::ports::scan::{EntryFilter, EntrySort};
    use std::time::Duration;

    const CACHE: &str = "/home/person/.cache/pip";
    const MODELS: &str = "/home/person/.ollama/models";
    const MEASURED: FootprintRequest = FootprintRequest {
        categories: None,
        measure_sizes: true,
    };
    const UNMEASURED: FootprintRequest = FootprintRequest {
        categories: None,
        measure_sizes: false,
    };

    fn capability(status: CapabilityStatus, explanation: &str) -> Capability {
        Capability {
            status,
            explanation: explanation.into(),
        }
    }

    fn finding(id: &str, paths: &[&str]) -> Finding {
        Finding {
            id: id.into(),
            provider_id: id.split(':').next().unwrap().into(),
            provider_version: 1,
            category: FindingCategory::LanguageCache,
            title: "A cache".into(),
            evidence: vec![],
            paths: paths.iter().map(|path| RawPath::from_utf8(path)).collect(),
            part_of: None,
            manager_scope: None,
            manager_action: None,
            size: FindingSize {
                bytes: None,
                basis: SizeBasis::Unknown,
                explanation: "Not measured yet.".into(),
            },
            confidence: FindingConfidence::Observed,
            capability: capability(CapabilityStatus::Available, "The directory was read."),
            available_action_ids: vec![],
            regeneration_cost: None,
            active: false,
        }
    }

    fn found(findings: Vec<Finding>) -> Result<DiscoveryResult> {
        Ok(DiscoveryResult {
            findings,
            warnings: vec![],
            complete: true,
        })
    }

    type Discover =
        Box<dyn Fn(&DiscoveryEnvironment, &CancelToken) -> Result<DiscoveryResult> + Send + Sync>;

    struct Detector {
        id: &'static str,
        categories: Vec<FindingCategory>,
        probe: Result<Capability>,
        discover: Discover,
    }

    impl FindingProvider for Detector {
        fn id(&self) -> &str {
            self.id
        }

        fn version(&self) -> u32 {
            1
        }

        fn categories(&self) -> &[FindingCategory] {
            &self.categories
        }

        fn probe(&self, _: &DiscoveryEnvironment, _: &CancelToken) -> Result<Capability> {
            self.probe.clone()
        }

        fn discover(
            &self,
            environment: &DiscoveryEnvironment,
            cancel: &CancelToken,
        ) -> Result<DiscoveryResult> {
            (self.discover)(environment, cancel)
        }
    }

    fn detector(id: &'static str, result: Result<DiscoveryResult>) -> Detector {
        Detector {
            id,
            categories: vec![FindingCategory::LanguageCache],
            probe: Ok(capability(CapabilityStatus::Available, "Its roots exist.")),
            discover: Box::new(move |_, _| result.clone()),
        }
    }

    fn unavailable(id: &'static str, status: CapabilityStatus) -> Detector {
        Detector {
            probe: Ok(capability(status, "It refused.")),
            ..detector(id, found(vec![]))
        }
    }

    struct Machine;

    impl PathProbe for Machine {
        fn facts(&self, _: &RawPath) -> Result<Option<PathFacts>> {
            Ok(None)
        }

        fn list(&self, _: &RawPath) -> Result<Vec<RawPath>> {
            Ok(vec![])
        }

        fn read_text(&self, _: &RawPath, _: usize) -> Result<Option<String>> {
            Ok(None)
        }
    }

    impl ToolPort for Machine {
        fn run(&self, _: &str, _: &[&str], _: &CancelToken) -> ToolOutput {
            unreachable!()
        }
    }

    impl IndexSearchPort for Machine {
        fn directories_named(
            &self,
            _: &[String],
            _: usize,
            _: &CancelToken,
        ) -> Result<IndexSearch> {
            Ok(IndexSearch::default())
        }

        fn owner_totals(&self, _: usize, _: &CancelToken) -> Result<OwnerUsageReading> {
            Ok(OwnerUsageReading::default())
        }

        fn entries_under(
            &self,
            _: &RawPath,
            _: &EntryFilter,
            _: EntrySort,
            _: usize,
            _: &CancelToken,
        ) -> Result<IndexEntries> {
            Ok(IndexEntries::default())
        }
    }

    type Size = dyn Fn(&str) -> (Option<u64>, &'static str) + Send + Sync;

    struct Footprints(Box<Size>, bool);

    impl FootprintPort for Footprints {
        fn measure(&self, paths: &[RawPath], _: &CancelToken) -> Result<FootprintReading> {
            let measurements = paths.iter().map(|path| {
                let (bytes, explanation) = (self.0)(path.utf8().unwrap());
                FootprintMeasurement {
                    path: path.clone(),
                    bytes,
                    basis: bytes.map_or(SizeBasis::Unknown, |_| SizeBasis::MeasuredAllocated),
                    explanation: explanation.into(),
                    partial: false,
                }
            });
            Ok(FootprintReading {
                measurements: measurements.collect(),
                warnings: vec![],
                complete: self.1,
            })
        }
    }

    fn measuring() -> Footprints {
        Footprints(Box::new(|_| (Some(4096), "Blocks on disk.")), true)
    }

    fn service(detectors: Vec<Detector>, footprints: Footprints) -> FootprintService {
        let machine = Arc::new(Machine);
        FootprintService::new(
            detectors
                .into_iter()
                .map(|detector| Arc::new(detector) as Arc<dyn FindingProvider>)
                .collect(),
            DiscoveryEnvironment {
                home: RawPath::from_utf8("/home/person"),
                variables: BTreeMap::new(),
                user_id: 1000,
                now: Timestamp::from_millis(0),
                stale_after_days: 183,
                app_image_roots: vec![],
                artifact_directories: vec![],
                large_log_bytes: 134_217_728,
                max_findings_per_provider: 3,
                rules: vec![],
                paths: machine.clone(),
                tools: machine.clone(),
                index: machine,
            },
            Arc::new(footprints),
        )
    }

    fn run(
        detectors: Vec<Detector>,
        request: &FootprintRequest,
        footprints: Footprints,
    ) -> FootprintSummary {
        service(detectors, footprints)
            .discover(request, &CancelToken::new())
            .unwrap()
    }

    fn codes(summary: &FootprintSummary) -> Vec<&str> {
        summary.warnings.iter().map(|w| w.code.as_str()).collect()
    }

    fn ids(summary: &FootprintSummary) -> Vec<&str> {
        summary.findings.iter().map(|f| f.id.as_str()).collect()
    }

    fn pip() -> Detector {
        detector(
            "cache.language",
            found(vec![finding("cache.language:pip", &[CACHE])]),
        )
    }

    #[test]
    fn a_provider_that_fails_is_named_and_does_not_end_the_run() {
        let denied = Error::CapabilityUnavailable(capability(
            CapabilityStatus::PermissionDenied,
            "Permission denied\u{1b}[2J",
        ));
        let broken = Error::Internal("the parser gave up\u{1b}[2J".into());
        for (error, status, code) in [
            (
                denied,
                CapabilityStatus::PermissionDenied,
                "provider-denied",
            ),
            (broken, CapabilityStatus::Available, "provider-failed"),
        ] {
            let unprobed = Detector {
                probe: Err(error.clone()),
                ..detector("cache.broken", found(vec![]))
            };
            for failing in [unprobed, detector("cache.broken", Err(error.clone()))] {
                let summary = run(vec![failing, pip()], &MEASURED, measuring());
                assert!(!summary.complete);
                assert_eq!(ids(&summary), ["cache.language:pip"]);
                assert_eq!(codes(&summary), [code]);
                assert!(summary.warnings[0].message.starts_with("cache.broken "));
                assert!(!summary.warnings[0].message.contains('\u{1b}'));
                assert_eq!(summary.providers[0].capability.status, status);
                assert!(!summary.providers[0].ran && !summary.providers[0].complete);
                assert_eq!(summary.capability.explanation, "1 of 2 detectors ran.");
            }
        }
    }

    #[test]
    fn a_missing_tool_is_listed_and_only_a_denial_is_incomplete() {
        for (status, complete, code) in [
            (CapabilityStatus::MissingTool, true, None),
            (
                CapabilityStatus::PermissionDenied,
                false,
                Some("provider-denied"),
            ),
        ] {
            let summary = run(
                vec![pip(), unavailable("storage.steam", status)],
                &MEASURED,
                measuring(),
            );
            let listed: Vec<_> = summary
                .providers
                .iter()
                .map(|r| (r.provider_id.as_str(), r.capability.status, r.findings))
                .collect();
            assert_eq!(
                listed,
                [
                    ("cache.language", CapabilityStatus::Available, 1),
                    ("storage.steam", status, 0)
                ]
            );
            assert_eq!(summary.complete, complete);
            assert_eq!(codes(&summary), Vec::from_iter(code));
        }
    }

    #[test]
    fn a_short_answer_from_a_provider_is_a_short_summary() {
        let partial = detector(
            "dev.project-artifacts",
            Ok(DiscoveryResult {
                findings: vec![],
                warnings: vec![Warning::new("no-stored-scan", "No scan covers home.")],
                complete: false,
            }),
        );
        let summary = run(vec![partial], &UNMEASURED, measuring());
        assert!(!summary.complete);
        assert_eq!(codes(&summary), ["no-stored-scan"]);

        let many = ["a", "b", "c", "d"].map(|id| finding(&format!("many:{id}"), &[]));
        let summary = run(
            vec![detector("many", found(many.into()))],
            &UNMEASURED,
            measuring(),
        );
        assert!(!summary.complete && !summary.providers[0].complete);
        assert_eq!(ids(&summary), ["many:a", "many:b", "many:c"]);
        assert_eq!(
            summary.warnings[0].message,
            "many found 4 items; only the first 3 are listed."
        );
    }

    #[test]
    fn measuring_fills_unknown_sizes_and_leaves_a_managers_number_alone() {
        let managed = Finding {
            size: FindingSize {
                bytes: Some(99),
                basis: SizeBasis::ManagerReported,
                explanation: "Flatpak's own figure.".into(),
            },
            ..finding("apps.installed:flatpak", &[])
        };
        let both = finding("cache.language:both", &[CACHE, MODELS]);
        let footprints = Footprints(
            Box::new(|path| match path {
                CACHE => (Some(4096), "Blocks on disk."),
                _ => (Some(1), "At least this much."),
            }),
            true,
        );
        let summary = run(
            vec![detector(
                "cache.language",
                found(vec![managed.clone(), both]),
            )],
            &MEASURED,
            footprints,
        );
        assert!(summary.measured && summary.complete);
        assert_eq!(
            summary.findings[0].size,
            FindingSize {
                bytes: Some(4097),
                basis: SizeBasis::MeasuredAllocated,
                explanation: "Blocks on disk. At least this much.".into(),
            }
        );
        assert_eq!(summary.findings[1], managed);
    }

    #[test]
    fn sizes_nobody_asked_for_stay_unknown_and_complete() {
        let summary = run(vec![pip()], &UNMEASURED, measuring());
        assert!(!summary.measured && summary.complete);
        assert_eq!(summary.findings[0].size.bytes, None);
        assert_eq!(
            summary.category_totals,
            [CategoryTotal {
                category: FindingCategory::LanguageCache,
                findings: 1,
                bytes: 0,
                unmeasured: 1,
                nested: 0,
            }]
        );
    }

    #[test]
    fn a_footprint_that_was_not_measured_makes_the_result_incomplete() {
        let refusing = Footprints(Box::new(|_| (None, "The engine did not start.")), false);
        let summary = run(vec![pip()], &MEASURED, refusing);
        assert!(!summary.measured && !summary.complete);
        assert_eq!(summary.findings[0].size.basis, SizeBasis::Unknown);

        let one = Footprints(
            Box::new(|path| match path {
                CACHE => (Some(4096), "Measured"),
                _ => (None, "The row could not be read"),
            }),
            true,
        );
        let two = vec![
            finding("cache.language:pip", &[CACHE]),
            finding("cache.language:models", &[MODELS]),
        ];
        let summary = run(vec![detector("cache.language", found(two))], &MEASURED, one);
        assert!(summary.measured && !summary.complete);
        assert_eq!(summary.findings[1].size.basis, SizeBasis::Unknown);
        assert_eq!(codes(&summary), ["measurement-incomplete"]);
        assert_eq!(summary.warnings[0].path, Some(RawPath::from_utf8(MODELS)));
    }

    #[test]
    fn a_footprint_measured_over_an_unreadable_directory_is_not_complete() {
        let partial = Footprints(Box::new(|_| (Some(4096), "At least this much.")), false);
        let summary = run(vec![pip()], &MEASURED, partial);
        assert_eq!(summary.findings[0].size.bytes, Some(4096));
        assert!(summary.measured && !summary.complete);
        assert_eq!(codes(&summary), ["measurement-incomplete"]);
    }

    #[test]
    fn a_category_filter_narrows_providers_and_their_findings() {
        let diagnostic = Detector {
            categories: vec![FindingCategory::Diagnostic],
            ..detector("diagnostic.smart", found(vec![]))
        };
        let log = Finding {
            category: FindingCategory::Log,
            ..finding("managers:journald.vacuum", &[])
        };
        let spanning = Detector {
            categories: vec![FindingCategory::LanguageCache, FindingCategory::Log],
            ..detector(
                "managers",
                found(vec![finding("managers:apt.clean", &[]), log]),
            )
        };
        let request = FootprintRequest {
            categories: Some(vec![FindingCategory::Log]),
            measure_sizes: false,
        };
        let summary = run(vec![pip(), diagnostic, spanning], &request, measuring());
        assert_eq!(summary.providers.len(), 1);
        assert_eq!(summary.capability.explanation, "1 of 1 detectors ran.");
        assert_eq!(ids(&summary), ["managers:journald.vacuum"]);
        assert_eq!(summary.category_totals.len(), 1);
    }

    #[test]
    fn findings_over_the_same_directory_are_merged_once() {
        let code = "/home/person/.config/Code";
        let cache = "/home/person/.config/Code/Cache";
        let summary = run(
            vec![
                detector(
                    "cache.electron",
                    found(vec![finding("cache.electron:code", &[cache])]),
                ),
                detector("cache.ide", found(vec![finding("cache.ide:code", &[code])])),
            ],
            &UNMEASURED,
            measuring(),
        );
        assert_eq!(ids(&summary), ["cache.ide:code"]);
    }

    #[test]
    fn cancelling_stops_the_run_and_says_so() {
        let cancel = CancelToken::new();
        let waiting = || Detector {
            discover: Box::new(|_, cancel| {
                cancel.cancel();
                assert!(cancel.wait_timeout(Duration::ZERO));
                found(vec![])
            }),
            ..detector("cache.language", found(vec![]))
        };
        let service = service((0..8).map(|_| waiting()).collect(), measuring());
        let summary = service.discover(&UNMEASURED, &cancel).unwrap();
        assert!(cancel.is_cancelled() && !summary.complete);
        assert_eq!(codes(&summary), ["cancelled"]);
        assert!((1..=CONCURRENCY).contains(&summary.providers.len()));

        let summary = service.discover(&MEASURED, &cancel).unwrap();
        assert!(!summary.complete && summary.providers.is_empty());
        assert_eq!(codes(&summary), ["cancelled"]);
        assert_eq!(summary.capability.explanation, "0 of 8 detectors ran.");
    }
}
