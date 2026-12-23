use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use super::actions::ActionOperation;
use super::errors::{Error, Result};
use super::models::{Bytes, Capability, RawPath};
use super::paths::is_within;

const RULES_PROVIDER: &str = "rules";

crate::string_enum!(FindingCategory {
    DevEnvironment => "dev-environment",
    ProjectArtifact => "project-artifact",
    LanguageCache => "language-cache",
    AiCache => "ai-cache",
    IdeCache => "ide-cache",
    BrowserCache => "browser-cache",
    AppCache => "app-cache",
    GameData => "game-data",
    VmImage => "vm-image",
    SystemSnapshot => "system-snapshot",
    InstalledApp => "installed-app",
    Log => "log",
    CrashDump => "crash-dump",
    Swap => "swap",
    Temporary => "temporary",
    Diagnostic => "diagnostic",
    PerUserUsage => "per-user-usage",
    PackageCache => "package-cache",
    ContainerData => "container-data",
    OldKernel => "old-kernel",
});

crate::string_enum!(SizeBasis {
    MeasuredAllocated => "measured-allocated",
    MeasuredApparent => "measured-apparent",
    ManagerReported => "manager-reported",
    Stat => "stat",
    Unknown => "unknown",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindingSize {
    pub bytes: Option<Bytes>,
    pub basis: SizeBasis,
    pub explanation: String,
}

crate::string_enum!(FindingConfidence {
    Observed => "observed",
    Likely => "likely",
    Uncertain => "uncertain",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub id: String,
    pub provider_id: String,
    pub provider_version: u32,
    pub category: FindingCategory,
    pub title: String,
    pub evidence: Vec<String>,
    pub paths: Vec<RawPath>,
    pub part_of: Option<String>,
    pub manager_scope: Option<String>,
    pub manager_action: Option<String>,
    pub size: FindingSize,
    pub confidence: FindingConfidence,
    pub capability: Capability,
    pub available_action_ids: Vec<ActionOperation>,
    pub regeneration_cost: Option<String>,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CategoryTotal {
    pub category: FindingCategory,
    pub findings: usize,
    pub bytes: Bytes,
    pub unmeasured: usize,
    pub nested: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedFinding {
    pub id: String,
    pub superseded_by: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeduplicatedFindings {
    pub kept: Vec<Finding>,
    pub dropped: Vec<DroppedFinding>,
}

pub fn finding_size(
    bytes: Option<Bytes>,
    basis: SizeBasis,
    explanation: &str,
) -> Result<FindingSize> {
    if explanation.trim().is_empty() {
        return Err(Error::Invalid(
            "A size must explain what it measured".into(),
        ));
    }
    match (basis, bytes) {
        (SizeBasis::Unknown, Some(_)) => Err(Error::Invalid(
            "An unknown size cannot carry a byte count".into(),
        )),
        (SizeBasis::Unknown, None) | (_, Some(_)) => Ok(FindingSize {
            bytes,
            basis,
            explanation: explanation.into(),
        }),
        (_, None) => Err(Error::Invalid(format!(
            "A {} size must carry a byte count",
            basis.as_str()
        ))),
    }
}

pub fn deduplicate_findings(findings: &[Finding]) -> DeduplicatedFindings {
    let mut ordered: Vec<&Finding> = findings.iter().collect();
    ordered.sort_by_key(|finding| breadth(finding));

    let mut kept: Vec<(&Finding, Vec<&str>)> = Vec::new();
    let mut dropped = Vec::new();
    for candidate in ordered {
        let superseded_by = if kept.iter().any(|(survivor, _)| survivor.id == candidate.id) {
            candidate.id.clone()
        } else if let Some((survivor, absorbed)) = kept
            .iter_mut()
            .find(|(survivor, _)| covers(survivor, candidate))
        {
            absorbed.push(&candidate.id);
            survivor.id.clone()
        } else {
            kept.push((candidate, Vec::new()));
            continue;
        };
        dropped.push(DroppedFinding {
            id: candidate.id.clone(),
            superseded_by,
        });
    }

    DeduplicatedFindings {
        kept: kept
            .into_iter()
            .map(|(survivor, absorbed)| {
                let mut finding = survivor.clone();
                if !absorbed.is_empty() {
                    finding
                        .evidence
                        .push(format!("Also covers {}.", absorbed.join(", ")));
                }
                finding
            })
            .collect(),
        dropped,
    }
}

pub fn order_findings(findings: &[Finding]) -> Vec<Finding> {
    let mut ordered = findings.to_vec();
    ordered.sort_by(|left, right| sort_key(left).cmp(&sort_key(right)));
    ordered
}

fn sort_key(finding: &Finding) -> (Reverse<Option<Bytes>>, &str, &str) {
    (
        Reverse(finding.size.bytes),
        finding.category.as_str(),
        &finding.id,
    )
}

pub fn category_totals(findings: &[Finding]) -> Vec<CategoryTotal> {
    let mut totals: Vec<CategoryTotal> = Vec::new();
    for (finding, nested) in findings.iter().zip(nested_findings(findings)) {
        let index = totals
            .iter()
            .position(|total| total.category == finding.category)
            .unwrap_or_else(|| {
                totals.push(CategoryTotal {
                    category: finding.category,
                    findings: 0,
                    bytes: 0,
                    unmeasured: 0,
                    nested: 0,
                });
                totals.len() - 1
            });
        let total = &mut totals[index];
        total.findings += 1;
        total.unmeasured += usize::from(finding.size.bytes.is_none());
        total.nested += usize::from(nested);
        if !nested {
            total.bytes = total
                .bytes
                .saturating_add(finding.size.bytes.unwrap_or_default());
        }
    }
    totals
}

fn nested_findings(findings: &[Finding]) -> Vec<bool> {
    let ids: HashSet<&str> = findings.iter().map(|finding| finding.id.as_str()).collect();
    let mut owners: HashMap<&[u8], Vec<usize>> = HashMap::new();
    for (index, finding) in findings.iter().enumerate() {
        for path in &finding.paths {
            owners
                .entry(without_trailing_slash(path.bytes()))
                .or_default()
                .push(index);
        }
    }
    let owned_by_another = |path: &[u8], id: &str, counts: &dyn Fn(usize) -> bool| {
        owners.get(path).is_some_and(|owners| {
            owners
                .iter()
                .any(|&owner| findings[owner].id != id && counts(owner))
        })
    };

    findings
        .iter()
        .enumerate()
        .map(|(index, finding)| {
            if let Some(whole) = &finding.part_of
                && *whole != finding.id
                && ids.contains(whole.as_str())
            {
                return true;
            }
            let counts_a_rule_path = |owner: usize| {
                finding.provider_id == RULES_PROVIDER
                    && (findings[owner].provider_id != RULES_PROVIDER || owner < index)
            };
            !finding.paths.is_empty()
                && finding.paths.iter().all(|path| {
                    let path = path.bytes();
                    owned_by_another(
                        without_trailing_slash(path),
                        &finding.id,
                        &counts_a_rule_path,
                    ) || proper_ancestors(path)
                        .any(|ancestor| owned_by_another(ancestor, &finding.id, &|_| true))
                })
        })
        .collect()
}

fn without_trailing_slash(path: &[u8]) -> &[u8] {
    match path {
        [rest @ .., b'/'] if !rest.is_empty() => rest,
        _ => path,
    }
}

fn proper_ancestors(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    path.iter()
        .enumerate()
        .filter(move |(_, byte)| **byte == b'/' && path.len() > 1)
        .map(move |(index, _)| &path[..index.max(1)])
}

fn covers(survivor: &Finding, candidate: &Finding) -> bool {
    survivor.provider_id != candidate.provider_id
        && candidate.provider_id != RULES_PROVIDER
        && !candidate.paths.is_empty()
        && candidate.paths.iter().all(|path| {
            survivor
                .paths
                .iter()
                .any(|owned| is_within(owned.bytes(), path.bytes()))
        })
}

fn breadth(finding: &Finding) -> usize {
    finding
        .paths
        .iter()
        .map(|path| path.bytes().len())
        .min()
        .unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::models::CapabilityStatus;

    fn finding(id: &str, paths: &[&str], bytes: Option<Bytes>) -> Finding {
        let basis = bytes.map_or(SizeBasis::Unknown, |_| SizeBasis::Stat);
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
            size: finding_size(bytes, basis, "One stat call.").unwrap(),
            confidence: FindingConfidence::Observed,
            capability: Capability {
                status: CapabilityStatus::Available,
                explanation: "The directory was read.".into(),
            },
            available_action_ids: vec![],
            regeneration_cost: None,
            active: false,
        }
    }

    fn ids(findings: &[Finding]) -> Vec<&str> {
        findings.iter().map(|finding| finding.id.as_str()).collect()
    }

    fn dropped(id: &str, by: &str) -> DroppedFinding {
        DroppedFinding {
            id: id.into(),
            superseded_by: by.into(),
        }
    }

    fn total(findings: usize, bytes: Bytes, unmeasured: usize, nested: usize) -> CategoryTotal {
        CategoryTotal {
            category: FindingCategory::LanguageCache,
            findings,
            bytes,
            unmeasured,
            nested,
        }
    }

    #[test]
    fn a_size_carries_a_number_exactly_when_something_measured_it() {
        for (bytes, basis, explanation, valid) in [
            (Some(10), SizeBasis::Stat, "One stat call.", true),
            (None, SizeBasis::Unknown, "No scan covers it.", true),
            (Some(10), SizeBasis::Unknown, "No scan covers it.", false),
            (None, SizeBasis::MeasuredAllocated, "Measured.", false),
            (Some(10), SizeBasis::Stat, "   ", false),
        ] {
            let size = finding_size(bytes, basis, explanation);
            assert_eq!(size.is_ok(), valid, "{bytes:?} {basis:?}");
            if let Ok(size) = size {
                assert_eq!((size.bytes, size.basis), (bytes, basis));
            }
        }
    }

    #[test]
    fn a_narrower_finding_of_another_provider_is_dropped_and_named() {
        let result = deduplicate_findings(&[
            finding("cache.electron:slack", &["/h/.cache/slack"], None),
            finding("cache.language:pip", &["/h/.cache"], None),
        ]);
        assert_eq!(ids(&result.kept), ["cache.language:pip"]);
        assert_eq!(
            result.kept[0].evidence,
            ["Also covers cache.electron:slack."]
        );
        assert_eq!(
            result.dropped,
            [dropped("cache.electron:slack", "cache.language:pip")]
        );
    }

    #[test]
    fn one_provider_may_report_a_tree_and_its_parts() {
        let result = deduplicate_findings(&[
            finding("dev.conda:root", &["/h/conda"], None),
            finding("dev.conda:pkgs", &["/h/conda/pkgs"], None),
        ]);
        assert_eq!(ids(&result.kept), ["dev.conda:root", "dev.conda:pkgs"]);
        assert!(result.dropped.is_empty());
    }

    #[test]
    fn a_repeated_id_survives_once_and_a_pathless_finding_is_never_an_overlap() {
        let mut repeated = finding("cache.ai:ollama", &["/opt/ollama"], None);
        repeated.provider_id = "cache.other".into();
        let result =
            deduplicate_findings(&[finding("cache.ai:ollama", &["/h/.ollama"], None), repeated]);
        assert_eq!(result.kept.len(), 1);
        assert_eq!(
            result.dropped,
            [dropped("cache.ai:ollama", "cache.ai:ollama")]
        );

        let result = deduplicate_findings(&[
            finding("cache.language:all", &["/"], None),
            finding("apps.installed:flatpak", &[], Some(2048)),
        ]);
        assert_eq!(result.kept.len(), 2);
    }

    #[test]
    fn a_cleanup_rule_survives_a_detector_that_covers_its_files() {
        let result = deduplicate_findings(&[
            finding("cache.ai:huggingface", &["/h/.cache/huggingface"], Some(9)),
            finding("rules:models", &["/h/.cache/huggingface/old"], Some(4)),
            finding("rules:whole", &["/h/.cache/huggingface"], Some(9)),
        ]);
        assert_eq!(result.kept.len(), 3);
        assert!(result.dropped.is_empty());
        assert_eq!(category_totals(&result.kept), [total(3, 9, 0, 2)]);
    }

    #[test]
    fn two_rules_over_one_path_count_it_once() {
        assert_eq!(
            category_totals(&[
                finding("rules:a", &["/h/x"], Some(4)),
                finding("rules:b", &["/h/x"], Some(4)),
            ]),
            [total(2, 4, 0, 1)]
        );
    }

    #[test]
    fn the_largest_size_ranks_first_and_unknown_sizes_last() {
        let ordered = order_findings(&[
            finding("a:unsized", &[], None),
            finding("a:small", &[], Some(10)),
            finding("a:also", &[], None),
            finding("a:large", &[], Some(4096)),
        ]);
        assert_eq!(ids(&ordered), ["a:large", "a:small", "a:also", "a:unsized"]);
    }

    #[test]
    fn totals_add_only_measured_bytes_in_order_of_appearance() {
        let mut game = finding("a:3", &["/c"], Some(50));
        game.category = FindingCategory::GameData;
        let totals = category_totals(&[
            finding("a:1", &["/a"], Some(1000)),
            finding("a:2", &["/b"], None),
            game,
        ]);
        assert_eq!(totals[0], total(2, 1000, 1, 0));
        assert_eq!(
            (totals[1].category, totals[1].bytes),
            (FindingCategory::GameData, 50)
        );
    }

    #[test]
    fn only_findings_strictly_inside_another_are_nested() {
        for (first, second, expected) in [
            (&["/p/D"][..], &["/p/D/W"][..], total(2, 10, 0, 1)),
            (&["/p/D/"], &["/p/D/W"], total(2, 10, 0, 1)),
            (&["/"], &["/a"], total(2, 10, 0, 1)),
            (&["/p/.npm"], &["/p/.cargo"], total(2, 30, 0, 0)),
            (&["/p/a"], &["/p/ab"], total(2, 30, 0, 0)),
            (&["/p/a"], &["/p/a"], total(2, 30, 0, 0)),
            (&["/p/a"], &["/p/a/b", "/q"], total(2, 30, 0, 0)),
            (&["/"], &[], total(2, 30, 0, 0)),
        ] {
            let findings = [
                finding("a:1", first, Some(10)),
                finding("a:2", second, Some(20)),
            ];
            assert_eq!(
                category_totals(&findings),
                [expected],
                "{first:?} {second:?}"
            );
        }
    }

    #[test]
    fn a_part_of_a_reported_whole_is_not_counted_again() {
        let mut package = finding("apps:pacman-linux", &[], Some(100));
        package.part_of = Some("apps:pacman".into());
        let whole = finding("apps:pacman", &[], Some(300));
        assert_eq!(
            category_totals(&[whole, package.clone()]),
            [total(2, 300, 0, 1)]
        );
        assert_eq!(category_totals(&[package]), [total(1, 100, 0, 0)]);
    }

    #[test]
    fn totals_of_many_findings_do_not_compare_every_pair() {
        const TREES: usize = 20_000;
        let findings: Vec<Finding> = (0..TREES)
            .flat_map(|tree| {
                let whole = format!("/h/project-{tree}");
                let part = format!("{whole}/cache/part");
                [
                    finding(&format!("a:{tree}"), &[&whole], Some(10)),
                    finding(&format!("b:{tree}"), &[&part], Some(1)),
                ]
            })
            .collect();
        let begun = std::time::Instant::now();
        let totals = category_totals(&findings);
        let took = begun.elapsed();
        assert_eq!(totals, [total(2 * TREES, 10 * TREES as u64, 0, TREES)]);
        assert!(took.as_secs() < 5, "{took:?}");
    }

    #[test]
    fn nesting_matches_the_pairwise_definition_on_random_trees() {
        let names = ["a", "b", "c", "cache", "node_modules", "é", "日本"];
        let mut seed = 7_u64;
        let mut random = |limit: usize| {
            seed = (seed * 1_103_515_245 + 12_345) % (1 << 31);
            (seed >> 8) as usize % limit
        };
        for _ in 0..200 {
            let findings: Vec<Finding> = (0..1 + random(12))
                .map(|index| {
                    let paths: Vec<String> = (0..random(3))
                        .map(|_| {
                            let depth = random(4);
                            if depth == 0 && random(5) == 0 {
                                return "/".into();
                            }
                            (0..=depth)
                                .map(|_| format!("/{}", names[random(names.len())]))
                                .collect()
                        })
                        .collect();
                    let id = format!("f:{}", if random(4) == 0 { 0 } else { index });
                    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
                    finding(&id, &paths, Some(1))
                })
                .collect();
            let expected: Vec<bool> = findings
                .iter()
                .map(|entry| {
                    !entry.paths.is_empty()
                        && entry.paths.iter().all(|path| {
                            findings.iter().any(|other| {
                                other.id != entry.id
                                    && other.paths.iter().any(|owned| {
                                        owned != path && is_within(owned.bytes(), path.bytes())
                                    })
                            })
                        })
                })
                .collect();
            assert_eq!(nested_findings(&findings), expected);
        }
    }

    #[test]
    fn totals_stay_fast_at_the_most_findings_discovery_can_return() {
        let findings: Vec<Finding> = (0..20_000)
            .map(|index| {
                let project = format!("/h/project-{}", index % 300);
                let item = format!("{project}/item-{index}");
                finding(&format!("p:{index}"), &[&item, &project], Some(index))
            })
            .collect();
        let started = std::time::Instant::now();
        assert_eq!(
            category_totals(&findings),
            [total(20_000, 199_990_000, 0, 0)]
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }
}
