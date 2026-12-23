use std::collections::BTreeMap;

use disktop_core::domain::findings::{
    Finding, FindingCategory, FindingConfidence, SizeBasis, finding_size,
};
use disktop_core::domain::models::{Capability, Warning};
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{
    DiscoveryEnvironment, DiscoveryResult, FindingProvider, OwnerUsage,
};
use disktop_core::{CancelToken, Result};

use crate::support::{FindingInput, available, build_finding, safe_text};

const ID: &str = "diagnostic.per-user";
const VERSION: u32 = 1;
const PASSWD: &str = "/etc/passwd";
const PASSWD_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default)]
pub struct PerUserProvider;

impl PerUserProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for PerUserProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::PerUserUsage]
    }

    fn probe(
        &self,
        _environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        Ok(available(
            "Owner totals are read from the stored scan index.",
        ))
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let reading = environment
            .index
            .owner_totals(environment.max_findings_per_provider, cancel)?;
        if !reading.searched {
            return Ok(DiscoveryResult {
                findings: vec![],
                warnings: vec![Warning::new(
                    "no-stored-scan",
                    "No stored scan covers the home directory, so per-user usage was not worked out. Scan your home directory first.",
                )],
                complete: false,
            });
        }

        let names = user_names(environment)?;
        let mut warnings = Vec::new();
        if !reading.complete {
            warnings.push(Warning::new(
                "partial-scan",
                "The last scan of the home directory was incomplete, so the real sizes may be larger. Scan your home directory again.",
            ));
        }
        if reading.truncated {
            warnings.push(Warning::new(
                "owners-truncated",
                format!(
                    "More users own files in this scan than the index reports; the {} largest are listed.",
                    reading.owners.len()
                ),
            ));
        }
        if names.is_empty() {
            warnings.push(Warning::new(
                "passwd-unreadable",
                format!("{PASSWD} could not be read, so users are identified by their numeric id."),
            ));
        }
        Ok(DiscoveryResult {
            findings: reading
                .owners
                .iter()
                .map(|owner| owner_finding(owner, names.get(&owner.owner_id), reading.complete))
                .collect::<Result<_>>()?,
            complete: warnings.is_empty(),
            warnings,
        })
    }
}

fn owner_finding(owner: &OwnerUsage, name: Option<&String>, complete: bool) -> Result<Finding> {
    let id = owner.owner_id;
    let label = name.map_or_else(|| format!("User {id}"), Clone::clone);
    Ok(build_finding(FindingInput {
        slug: format!("owner-{id}"),
        title: format!("{label} owns {} files in the last scan", owner.entries),
        evidence: vec![
            match name {
                Some(name) => format!("User id {id} is {name}."),
                None => format!("No name for user id {id} was found, so the id is used."),
            },
            "Counted over regular files only: directory rows carry their subtree, and a second hardlink carries bytes already attributed elsewhere.".into(),
            if complete {
                "The scan these totals come from reached everything in its scope."
            } else {
                "The scan these totals come from was partial, so this is a floor and not a total."
            }
            .into(),
        ],
        size: finding_size(
            Some(owner.allocated_bytes),
            SizeBasis::MeasuredAllocated,
            if complete {
                "Blocks on disk, summed over the files this user owns in the last scan."
            } else {
                "Blocks on disk over the part of the tree the last scan reached; the real figure is larger."
            },
        )?,
        confidence: if complete {
            FindingConfidence::Observed
        } else {
            FindingConfidence::Uncertain
        },
        active: true,
        ..FindingInput::new(ID, VERSION, FindingCategory::PerUserUsage)
    }))
}

fn user_names(environment: &DiscoveryEnvironment) -> Result<BTreeMap<u64, String>> {
    let text = environment
        .paths
        .read_text(&RawPath::from_utf8(PASSWD), PASSWD_BYTES)?
        .unwrap_or_default();
    Ok(text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next().filter(|name| !name.is_empty())?;
            Some((fields.nth(1)?.parse().ok()?, safe_text(name, 64)))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{Index, Tree, assert_printable, codes, discover, environment};
    use disktop_core::ports::providers::{IndexSearch, OwnerUsageReading};
    use std::sync::Arc;

    const ACCOUNTS: &str =
        "root:x:0:0::/root:/bin/bash\nexample:x:1000:1000::/home/example:/bin/zsh\n";

    fn run(passwd: Option<&str>, change: impl FnOnce(&mut OwnerUsageReading)) -> DiscoveryResult {
        let owner = |owner_id, entries, allocated_bytes| OwnerUsage {
            owner_id,
            entries,
            allocated_bytes,
            apparent_bytes: allocated_bytes,
        };
        let mut owners = OwnerUsageReading {
            owners: vec![
                owner(1000, 418_223, 214_748_364_800),
                owner(0, 90_114, 12_884_901_888),
            ],
            truncated: false,
            searched: true,
            complete: true,
        };
        change(&mut owners);
        let tree = Tree::default();
        let mut environment = environment(match passwd {
            Some(text) => tree.file(PASSWD, text),
            None => tree,
        });
        environment.index = Arc::new(Index {
            search: IndexSearch::default(),
            owners,
        });
        let result = discover(&PerUserProvider, &environment);
        assert_printable(&result.findings);
        for finding in &result.findings {
            assert!(finding.available_action_ids.is_empty());
        }
        result
    }

    #[test]
    fn each_owner_is_named_from_the_account_file() {
        let result = run(Some(ACCOUNTS), |_| {});
        assert!(result.complete);
        let titles: Vec<&str> = result
            .findings
            .iter()
            .map(|finding| finding.title.as_str())
            .collect();
        assert_eq!(
            titles,
            [
                "example owns 418223 files in the last scan",
                "root owns 90114 files in the last scan"
            ]
        );
        assert_eq!(result.findings[0].size.bytes, Some(214_748_364_800));
        assert_eq!(result.findings[0].size.basis, SizeBasis::MeasuredAllocated);
    }

    #[test]
    fn every_incomplete_reading_says_why() {
        type Change = fn(&mut OwnerUsageReading);
        let cases: [(Option<&str>, Change, &str); 4] = [
            (None, |_| {}, "passwd-unreadable"),
            (
                Some(ACCOUNTS),
                |reading| reading.complete = false,
                "partial-scan",
            ),
            (
                Some(ACCOUNTS),
                |reading| reading.truncated = true,
                "owners-truncated",
            ),
            (
                Some(ACCOUNTS),
                |reading| reading.searched = false,
                "no-stored-scan",
            ),
        ];
        for (passwd, change, code) in cases {
            let result = run(passwd, change);
            assert!(!result.complete, "{code}");
            assert_eq!(codes(&result), [code]);
        }
    }

    #[test]
    fn a_partial_scan_gives_floors_and_an_unknown_id_stays_numeric() {
        let partial = run(None, |reading| reading.complete = false);
        let finding = &partial.findings[0];
        assert!(finding.title.starts_with("User 1000 owns"));
        assert_eq!(finding.confidence, FindingConfidence::Uncertain);
        assert!(finding.size.explanation.contains("larger"));
        assert!(finding.evidence[2].contains("floor and not a total"));
    }

    #[test]
    fn an_account_name_cannot_command_the_terminal() {
        let hostile = run(Some("ev\u{1b}[31mil:x:1000:1000::/h:/bin/sh\n"), |_| {});
        assert!(hostile.findings[0].title.starts_with("ev"));
    }
}
