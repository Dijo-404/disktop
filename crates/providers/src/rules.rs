use std::collections::HashSet;

use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::{Finding, FindingCategory, SizeBasis, finding_size};
use disktop_core::domain::models::{Bytes, Capability, EntryKind, Warning};
use disktop_core::domain::paths::{RawPath, is_within};
use disktop_core::domain::rules::{
    CleanupRule, RuleMatch, contents_allow_rule, excludes_may_reach_below, matches_rule, rule_slug,
};
use disktop_core::domain::staleness::stale_before_nanoseconds;
use disktop_core::ports::providers::{
    DiscoveryEnvironment, DiscoveryResult, FindingProvider, IndexEntries,
};
use disktop_core::ports::scan::{EntryFilter, EntrySort};
use disktop_core::{CancelToken, Result};

use crate::support::{FindingInput, available, build_finding};

const ID: &str = "rules";
const VERSION: u32 = 1;
const SEARCH_LIMIT: usize = 20_000;
const DIRECTORY_CHECK_LIMIT: usize = 500;

#[derive(Clone, Copy, Debug, Default)]
pub struct RulesProvider;

impl RulesProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for RulesProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::Temporary]
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        Ok(available(match environment.rules.len() {
            0 => "No cleanup rules are configured.".into(),
            count => format!("{count} cleanup rule(s) from config.toml."),
        }))
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let mut result = DiscoveryResult {
            findings: vec![],
            warnings: vec![],
            complete: true,
        };
        for rule in &environment.rules {
            if cancel.is_cancelled() {
                result.complete = false;
                result.warnings.push(Warning::new(
                    "cancelled",
                    "The search stopped before every rule had been applied.",
                ));
                break;
            }
            let mut search = Search::new(environment, rule, cancel);
            for root in &rule.roots {
                search.select_under(root)?;
            }
            result.complete &= search.searched && !search.partial_scan && !search.unexamined;
            result.warnings.append(&mut search.warnings());
            if search.searched && !search.selected.is_empty() {
                result.findings.push(search.into_finding()?);
            }
        }
        Ok(result)
    }
}

struct Search<'a> {
    environment: &'a DiscoveryEnvironment,
    rule: &'a CleanupRule,
    cancel: &'a CancelToken,
    selected: Vec<(RawPath, Bytes)>,
    selected_paths: HashSet<Vec<u8>>,
    bytes: Bytes,
    unsearched_roots: Vec<Warning>,
    searched: bool,
    limited: bool,
    unexamined: bool,
    partial_scan: bool,
    directory_checks: usize,
}

impl<'a> Search<'a> {
    fn new(
        environment: &'a DiscoveryEnvironment,
        rule: &'a CleanupRule,
        cancel: &'a CancelToken,
    ) -> Self {
        Self {
            environment,
            rule,
            cancel,
            selected: Vec::new(),
            selected_paths: HashSet::new(),
            bytes: 0,
            unsearched_roots: Vec::new(),
            searched: true,
            limited: false,
            unexamined: false,
            partial_scan: false,
            directory_checks: 0,
        }
    }

    fn read(
        &self,
        under: &RawPath,
        filter: &EntryFilter,
        sort: EntrySort,
        limit: usize,
    ) -> Result<IndexEntries> {
        self.environment
            .index
            .entries_under(under, filter, sort, limit, self.cancel)
    }

    fn select_under(&mut self, root: &RawPath) -> Result<()> {
        let rule = self.rule;
        let now = self.environment.now;
        let candidates = EntryFilter {
            kinds: Some(rule.kinds.clone()),
            min_allocated_bytes: Some(rule.minimum_bytes),
            modified_before_nanoseconds: Some(stale_before_nanoseconds(
                now,
                rule.minimum_age_days,
            )?),
            ..EntryFilter::default()
        };
        let reading = self.read(root, &candidates, EntrySort::Allocated, SEARCH_LIMIT)?;
        if !reading.searched {
            let root_name = root.display();
            self.searched = false;
            self.unsearched_roots.push(Warning {
                path: Some(root.clone()),
                ..Warning::new(
                    "no-scan",
                    format!(
                        "Rule '{}' could not run: no stored scan covers {root_name}. Scan it first.",
                        rule.name
                    ),
                )
            });
            return Ok(());
        }
        self.partial_scan |= !reading.complete;

        for entry in reading.entries {
            let matched = matches_rule(rule, &entry, now);
            if matched == RuleMatch::Rejected || self.already_covers(&entry.path) {
                continue;
            }
            let replaced: Vec<Bytes> = if entry.kind == EntryKind::Directory {
                self.selected
                    .iter()
                    .filter(|(path, _)| is_within(entry.path.bytes(), path.bytes()))
                    .map(|(_, bytes)| *bytes)
                    .collect()
            } else {
                Vec::new()
            };
            if self.selected.len() - replaced.len() >= rule.maximum_count {
                self.limited = true;
                return Ok(());
            }
            let bytes =
                (self.bytes - replaced.iter().sum::<Bytes>()).saturating_add(entry.allocated_bytes);
            if bytes > rule.maximum_bytes {
                self.limited = true;
                continue;
            }
            if matched == RuleMatch::DependsOnContents && !self.contents_allow(&entry.path)? {
                continue;
            }
            if !replaced.is_empty() {
                let paths = &mut self.selected_paths;
                self.selected.retain(|(path, _)| {
                    let kept = !is_within(entry.path.bytes(), path.bytes());
                    if !kept {
                        paths.remove(path.bytes());
                    }
                    kept
                });
            }
            self.bytes = bytes;
            self.selected_paths.insert(entry.path.bytes().to_vec());
            self.selected.push((entry.path, entry.allocated_bytes));
        }
        self.unexamined |= reading.truncated;
        Ok(())
    }

    fn already_covers(&self, path: &RawPath) -> bool {
        let bytes = path.bytes();
        (1..=bytes.len())
            .filter(|end| bytes.get(*end).is_none_or(|next| *next == b'/'))
            .any(|end| self.selected_paths.contains(&bytes[..end]))
    }

    fn contents_allow(&mut self, directory: &RawPath) -> Result<bool> {
        self.directory_checks += 1;
        if self.directory_checks > DIRECTORY_CHECK_LIMIT {
            self.unexamined = true;
            return Ok(false);
        }
        let any = EntryFilter::default();
        let unentered = EntryFilter {
            unentered: Some(true),
            ..EntryFilter::default()
        };
        let mut readings = vec![
            self.read(directory, &any, EntrySort::Modified, 1)?,
            self.read(directory, &unentered, EntrySort::Allocated, 1)?,
        ];
        if excludes_may_reach_below(self.rule, directory) {
            let contents = self.read(directory, &any, EntrySort::Allocated, SEARCH_LIMIT)?;
            if contents.truncated {
                self.unexamined = true;
                return Ok(false);
            }
            readings.push(contents);
        }
        if readings.iter().any(|reading| !reading.searched) {
            self.unexamined = true;
            return Ok(false);
        }
        if readings.iter().any(|reading| !reading.complete) {
            self.partial_scan = true;
            return Ok(false);
        }
        Ok(readings
            .iter()
            .all(|reading| contents_allow_rule(self.rule, &reading.entries, self.environment.now)))
    }

    fn limit_sentence(&self) -> String {
        format!(
            "own limit of {} entries and {} bytes stopped the selection, so this is not everything the rule matches.",
            self.rule.maximum_count, self.rule.maximum_bytes
        )
    }

    fn warnings(&mut self) -> Vec<Warning> {
        let name = &self.rule.name;
        let mut warnings = std::mem::take(&mut self.unsearched_roots);
        if self.partial_scan {
            warnings.push(Warning::new(
                "scan-incomplete",
                format!(
                    "Rule '{name}' reads a stored scan that did not reach everything, so it may miss entries. Scan its roots again to be sure."
                ),
            ));
        }
        if self.unexamined {
            warnings.push(Warning::new(
                "findings-truncated",
                format!(
                    "Rule '{name}' could match more entries than one search examines, so it may miss some. Narrow its roots or raise its minimum size."
                ),
            ));
        }
        if self.limited {
            warnings.push(Warning::new(
                "rule-limit",
                format!("Rule '{name}': its {}", self.limit_sentence()),
            ));
        }
        warnings
    }

    fn into_finding(self) -> Result<Finding> {
        let rule = self.rule;
        let roots: Vec<String> = rule.roots.iter().map(RawPath::display).collect();
        let mut evidence = vec![
            format!(
                "Selected by the cleanup rule '{}' in config.toml.",
                rule.name
            ),
            format!(
                "It covers {} under {}, not modified for {} day(s).",
                describe(&rule.globs),
                roots.join(", "),
                rule.minimum_age_days
            ),
        ];
        if !rule.excludes.is_empty() {
            evidence.push(format!("It leaves out {}.", describe(&rule.excludes)));
        }
        if self.limited {
            evidence.push(format!("The rule's {}", self.limit_sentence()));
        }
        if self.partial_scan {
            evidence.push(
                "The scan this reads from did not reach everything under the rule's roots.".into(),
            );
        }
        if self.unexamined {
            evidence.push(
                "More entries could match than one search examines, so this may not be everything the rule matches."
                    .into(),
            );
        }
        Ok(build_finding(FindingInput {
            slug: rule_slug(&rule.name),
            title: format!("Cleanup rule: {}", rule.name),
            evidence,
            paths: self.selected.into_iter().map(|(path, _)| path).collect(),
            size: finding_size(
                Some(self.bytes),
                SizeBasis::MeasuredAllocated,
                "Blocks on disk for the entries this rule selected, as the scan that covered them measured them.",
            )?,
            actions: vec![ActionOperation::Trash, ActionOperation::Permanent],
            regeneration_cost: Some(
                "Whatever these files were for. A rule describes paths, not what depends on them."
                    .into(),
            ),
            ..FindingInput::new(ID, VERSION, FindingCategory::Temporary)
        }))
    }
}

fn describe(patterns: &[String]) -> String {
    let quoted: Vec<String> = patterns
        .iter()
        .map(|pattern| format!("'{pattern}'"))
        .collect();
    quoted.join(", ")
}

#[cfg(test)]
mod tests {
    use std::cmp::Reverse;
    use std::sync::{Arc, Mutex};

    use disktop_core::domain::models::IndexedEntry;
    use disktop_core::domain::rules::validate_rules;
    use disktop_core::ports::providers::{IndexSearch, IndexSearchPort, OwnerUsageReading};
    use serde_json::{Value, json};

    use super::*;
    use crate::support::testing::{discover, displays, environment, is_identifier};

    const DAY: i128 = 86_400_000_000_000;

    struct Index {
        entries: Vec<IndexedEntry>,
        searched: bool,
        complete: bool,
        cap: usize,
        reads: Mutex<usize>,
    }

    impl IndexSearchPort for Index {
        fn directories_named(
            &self,
            _names: &[String],
            _limit: usize,
            _cancel: &CancelToken,
        ) -> Result<IndexSearch> {
            unreachable!()
        }

        fn owner_totals(&self, _limit: usize, _cancel: &CancelToken) -> Result<OwnerUsageReading> {
            unreachable!()
        }

        fn entries_under(
            &self,
            root: &RawPath,
            filter: &EntryFilter,
            sort: EntrySort,
            limit: usize,
            _cancel: &CancelToken,
        ) -> Result<IndexEntries> {
            *self.reads.lock().unwrap() += 1;
            let mut entries: Vec<IndexedEntry> = self
                .entries
                .iter()
                .filter(|entry| {
                    is_within(root.bytes(), entry.path.bytes())
                        && filter
                            .kinds
                            .as_ref()
                            .is_none_or(|kinds| kinds.contains(&entry.kind))
                        && filter
                            .min_allocated_bytes
                            .is_none_or(|minimum| entry.allocated_bytes >= minimum)
                        && filter
                            .modified_before_nanoseconds
                            .is_none_or(|before| entry.modified_nanoseconds < before)
                        && filter.unentered.is_none_or(|wanted| {
                            wanted
                                == (entry.kind == EntryKind::Directory
                                    && entry.child_entries.is_none())
                        })
                })
                .cloned()
                .collect();
            entries.sort_by_key(|entry| {
                Reverse(match sort {
                    EntrySort::Modified => entry.modified_nanoseconds,
                    _ => i128::from(entry.allocated_bytes),
                })
            });
            let limit = limit.min(self.cap);
            let truncated = entries.len() > limit;
            entries.truncate(limit);
            Ok(IndexEntries {
                entries,
                searched: self.searched,
                truncated,
                complete: self.complete,
            })
        }
    }

    fn index(entries: Vec<IndexedEntry>) -> Index {
        Index {
            entries,
            searched: true,
            complete: true,
            cap: usize::MAX,
            reads: Mutex::new(0),
        }
    }

    fn rule(overrides: Value) -> CleanupRule {
        let mut block = json!({
            "name": "old downloads", "roots": ["/h/d"], "globs": ["**/*.iso"],
            "minimum_age_days": 30, "minimum_bytes": 0,
            "maximum_count": 10, "maximum_bytes": 1_000_000_000,
        });
        block
            .as_object_mut()
            .unwrap()
            .extend(overrides.as_object().unwrap().clone());
        validate_rules(&[block]).unwrap().remove(0)
    }

    fn entry(path: &str, allocated_bytes: Bytes) -> IndexedEntry {
        IndexedEntry {
            id: path.into(),
            parent_id: None,
            path: RawPath::from_utf8(path),
            kind: EntryKind::File,
            device: 1,
            inode: 1,
            mount_id: "1".into(),
            link_count: 1,
            apparent_bytes: allocated_bytes,
            allocated_bytes,
            owner_id: 1000,
            modified_nanoseconds: age(60),
            shared: false,
            child_entries: None,
            not_entered: None,
            broken: None,
        }
    }

    fn directory(path: &str, allocated_bytes: Bytes) -> IndexedEntry {
        IndexedEntry {
            kind: EntryKind::Directory,
            child_entries: Some(1),
            ..entry(path, allocated_bytes)
        }
    }

    fn age(days: i128) -> i128 {
        i128::from(environment().now.millis()) * 1_000_000 - days * DAY
    }

    fn run(rules: Vec<CleanupRule>, index: Index) -> DiscoveryResult {
        let environment = DiscoveryEnvironment {
            rules,
            index: Arc::new(index),
            ..environment()
        };
        discover(&RulesProvider::new(), &environment).1
    }

    fn selection(result: &DiscoveryResult) -> (Vec<String>, Option<Bytes>) {
        assert_eq!(result.findings.len(), 1);
        (displays(&result.findings), result.findings[0].size.bytes)
    }

    fn codes(result: &DiscoveryResult) -> Vec<&str> {
        result
            .warnings
            .iter()
            .map(|warning| warning.code.as_str())
            .collect()
    }

    #[test]
    fn a_rule_becomes_one_finding_naming_every_entry_it_selected() {
        let result = run(
            vec![rule(json!({"excludes": ["keep/**"]}))],
            index(vec![
                entry("/h/d/a.iso", 4),
                entry("/h/d/b.iso", 2),
                entry("/h/d/notes.txt", 9),
                entry("/h/d/keep/c.iso", 9),
            ]),
        );
        assert_eq!(
            selection(&result),
            (vec!["/h/d/a.iso".into(), "/h/d/b.iso".into()], Some(6))
        );
        assert!(result.complete && result.warnings.is_empty());
        let finding = &result.findings[0];
        assert_eq!(finding.id, "rules:old-downloads");
        assert_eq!(finding.title, "Cleanup rule: old downloads");
        assert_eq!(finding.size.basis, SizeBasis::MeasuredAllocated);
        assert_eq!(
            finding.available_action_ids,
            [ActionOperation::Trash, ActionOperation::Permanent]
        );
        assert_eq!(finding.manager_scope, None);
        assert_eq!(finding.evidence[2], "It leaves out 'keep/**'.");
    }

    #[test]
    fn nothing_is_reported_without_rules_or_without_matches() {
        for rules in [vec![], vec![rule(json!({}))]] {
            let result = run(rules, index(vec![entry("/h/d/notes.txt", 9)]));
            assert!(result.findings.is_empty() && result.warnings.is_empty());
            assert!(result.complete);
        }
    }

    #[test]
    fn a_rule_stops_at_its_own_limits_and_says_so_without_being_incomplete() {
        for (limits, sizes, count, bytes) in [
            (json!({"maximum_count": 3}), vec![1; 25], 3, 3),
            (json!({"maximum_bytes": 25}), vec![10; 10], 2, 20),
            (json!({"maximum_bytes": 25}), vec![90, 10, 10], 2, 20),
        ] {
            let entries = sizes
                .iter()
                .enumerate()
                .map(|(index, size)| entry(&format!("/h/d/{index}.iso"), *size))
                .collect();
            let result = run(
                vec![rule(limits)],
                Index {
                    cap: 12,
                    ..index(entries)
                },
            );
            let (paths, total) = selection(&result);
            assert_eq!((paths.len(), total), (count, Some(bytes)));
            assert!(result.complete);
            assert_eq!(codes(&result), ["rule-limit"]);
            assert!(result.findings[0].evidence[2].contains("own limit"));
        }
    }

    #[test]
    fn a_rule_whose_only_match_is_too_large_says_why_it_selected_nothing() {
        let result = run(
            vec![rule(json!({"maximum_bytes": 25}))],
            index(vec![entry("/h/d/a.iso", 90)]),
        );
        assert!(result.findings.is_empty() && result.complete);
        assert_eq!(codes(&result), ["rule-limit"]);
        assert!(result.warnings[0].message.contains("old downloads"));
    }

    #[test]
    fn a_search_that_could_not_see_everything_is_incomplete_even_with_no_match() {
        let entries = || vec![entry("/h/d/big.txt", 90), entry("/h/d/a.iso", 1)];
        for (index, code) in [
            (
                Index {
                    cap: 1,
                    ..index(entries())
                },
                "findings-truncated",
            ),
            (
                Index {
                    complete: false,
                    ..index(vec![])
                },
                "scan-incomplete",
            ),
            (
                Index {
                    searched: false,
                    ..index(vec![])
                },
                "no-scan",
            ),
        ] {
            let result = run(vec![rule(json!({}))], index);
            assert!(result.findings.is_empty() && !result.complete, "{code}");
            assert_eq!(codes(&result), [code]);
        }
    }

    #[test]
    fn entries_that_can_never_match_do_not_use_up_the_search() {
        let mut recent = entry("/h/d/recent.iso", 80);
        recent.modified_nanoseconds = age(1);
        let result = run(
            vec![rule(json!({}))],
            Index {
                cap: 1,
                ..index(vec![directory("/h/d", 99), recent, entry("/h/d/a.iso", 1)])
            },
        );
        assert_eq!(selection(&result).0, ["/h/d/a.iso"]);
        assert!(result.complete);
    }

    #[test]
    fn nothing_inside_a_selected_directory_is_counted_again() {
        for (overrides, entries, paths, bytes) in [
            (
                json!({"globs": ["**/target"], "kinds": ["directory"]}),
                vec![
                    directory("/h/d/p/target", 50),
                    directory("/h/d/p/target/x/target", 10),
                ],
                vec!["/h/d/p/target"],
                50,
            ),
            (
                json!({"globs": ["build/**"], "kinds": ["file", "directory"]}),
                vec![
                    entry("/h/d/build/x", 50),
                    entry("/h/d/build!", 50),
                    directory("/h/d/build", 50),
                ],
                vec!["/h/d/build"],
                50,
            ),
            (
                json!({"roots": ["/h/d", "/h/d/b"]}),
                vec![entry("/h/d/b/a.iso", 7)],
                vec!["/h/d/b/a.iso"],
                7,
            ),
        ] {
            let result = run(vec![rule(overrides.clone())], index(entries));
            assert_eq!(
                selection(&result),
                (
                    paths.iter().map(|path| (*path).into()).collect(),
                    Some(bytes)
                ),
                "{overrides}"
            );
            assert!(result.complete);
        }
    }

    #[test]
    fn a_directory_the_scan_did_not_finish_is_never_selected() {
        for excludes in [json!([]), json!(["**/keep"])] {
            let result = run(
                vec![rule(
                    json!({"globs": ["build"], "kinds": ["directory"], "excludes": excludes}),
                )],
                Index {
                    complete: false,
                    ..index(vec![
                        directory("/h/d/build", 50),
                        entry("/h/d/build/old", 1),
                    ])
                },
            );
            assert!(result.findings.is_empty() && !result.complete);
            assert_eq!(codes(&result), ["scan-incomplete"]);
        }
    }

    #[test]
    fn a_directory_is_selected_only_when_everything_below_it_may_go() {
        let mut recent = entry("/h/d/build/new", 1);
        recent.modified_nanoseconds = age(1);
        let mut unread = directory("/h/d/build/locked", 1);
        unread.child_entries = None;
        for (below, excludes, selected) in [
            (entry("/h/d/build/old", 1), json!([]), true),
            (recent, json!([]), false),
            (unread, json!([]), false),
            (entry("/h/d/build/keep", 1), json!(["**/keep"]), false),
            (entry("/h/d/build/old", 1), json!(["**/keep"]), true),
        ] {
            let context = format!("{} {excludes}", below.path.display());
            let result = run(
                vec![rule(
                    json!({"globs": ["build"], "kinds": ["directory"], "excludes": excludes}),
                )],
                index(vec![directory("/h/d/build", 50), below]),
            );
            assert_eq!(!result.findings.is_empty(), selected, "{context}");
            assert!(result.complete, "{context}");
        }
    }

    #[test]
    fn a_directory_whose_excludes_cannot_be_checked_in_full_is_refused() {
        let result = run(
            vec![rule(
                json!({"globs": ["build"], "kinds": ["directory"], "excludes": ["**/keep"]}),
            )],
            Index {
                cap: 1,
                ..index(vec![
                    directory("/h/d/build", 50),
                    entry("/h/d/build/keep", 1),
                ])
            },
        );
        assert!(result.findings.is_empty() && !result.complete);
        assert_eq!(codes(&result), ["findings-truncated"]);
    }

    #[test]
    fn rules_keep_distinct_ids_and_stop_when_cancelled() {
        let rules = vec![
            rule(json!({})),
            rule(json!({"name": "another", "globs": ["*.img"]})),
        ];
        let entries = vec![entry("/h/d/a.iso", 1), entry("/h/d/b.img", 1)];
        let result = run(rules.clone(), index(entries.clone()));
        let ids: Vec<&str> = result
            .findings
            .iter()
            .map(|finding| finding.id.as_str())
            .collect();
        assert_eq!(ids, ["rules:old-downloads", "rules:another"]);
        assert!(ids.iter().all(|id| is_identifier(id)));

        let index = Arc::new(index(entries));
        let environment = DiscoveryEnvironment {
            rules,
            index: index.clone(),
            ..environment()
        };
        let cancel = CancelToken::new();
        cancel.cancel();
        let result = RulesProvider::new()
            .discover(&environment, &cancel)
            .unwrap();
        assert!(result.findings.is_empty() && !result.complete);
        assert_eq!(codes(&result), ["cancelled"]);
        assert_eq!(*index.reads.lock().unwrap(), 0);
    }
}
