use std::collections::BTreeSet;

use disktop_core::domain::findings::{
    Finding, FindingCategory, FindingConfidence, SizeBasis, finding_size,
};
use disktop_core::domain::models::{Bytes, Capability, CapabilityStatus, EntryKind, Warning};
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use super::parsing::parse_journal_usage;
use crate::support::{
    FindingInput, available, basename, build_finding, exists, missing_tool, slug_for_path,
};

const ID: &str = "diagnostic.logs";
const VERSION: u32 = 1;
const LOG_ROOT: &str = "/var/log";
const LOGROTATE_DIRECTORY: &str = "/etc/logrotate.d";
const RULE_BYTES: usize = 32 * 1024;

#[derive(Clone, Copy, Debug, Default)]
pub struct LogProvider;

impl LogProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for LogProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::Log]
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        Ok(if exists(environment, &RawPath::from_utf8(LOG_ROOT))? {
            available(format!("{LOG_ROOT} exists."))
        } else {
            missing_tool(format!("{LOG_ROOT} does not exist on this machine."))
        })
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let mut findings = Vec::new();
        let mut warnings = Vec::new();
        let rules = logrotate_rules(environment)?;
        let log_root = RawPath::from_utf8(LOG_ROOT);

        let entries = environment.paths.list(&log_root)?;
        if entries.is_empty() {
            warnings.push(Warning {
                path: Some(log_root),
                ..Warning::new(
                    "log-directory-unreadable",
                    format!(
                        "{LOG_ROOT} listed nothing, which usually means this user cannot read it."
                    ),
                )
            });
        }
        for entry in entries {
            if let Some(facts) = environment.paths.facts(&entry)?.filter(|facts| {
                facts.kind == EntryKind::File
                    && facts.allocated_bytes >= environment.large_log_bytes
            }) {
                findings.push(log_finding(entry, facts.allocated_bytes, &rules)?);
            }
        }

        let usage = environment
            .tools
            .run("journalctl", &["--disk-usage"], cancel);
        match usage.capability.status {
            CapabilityStatus::Available => {
                findings.push(journal_finding(parse_journal_usage(&usage.stdout))?);
            }
            CapabilityStatus::PermissionDenied => warnings.push(Warning::new(
                "journal-unreadable",
                format!(
                    "The journal's size was not read: {}",
                    usage.capability.explanation
                ),
            )),
            _ => {}
        }

        Ok(DiscoveryResult {
            findings,
            complete: warnings.is_empty(),
            warnings,
        })
    }
}

fn log_finding(path: RawPath, bytes: Bytes, rules: &BTreeSet<String>) -> Result<Finding> {
    let name = basename(&path);
    let stem = name.split('.').next().unwrap_or_default();
    let rotated = rules
        .iter()
        .any(|rule| name.starts_with(rule) || rule.starts_with(stem));
    Ok(build_finding(FindingInput {
        slug: slug_for_path(&path),
        title: format!("Large log file {name}"),
        evidence: vec![
            if rotated {
                "A logrotate rule names it, so it should be being rotated; if it is this large anyway, the rule's size or interval is not keeping up."
            } else {
                "No rule Disktop could read under /etc/logrotate.d names it, so nothing is known to rotate it."
            }
            .into(),
            "Truncating a log a process still holds open frees nothing until that process closes it."
                .into(),
        ],
        paths: vec![path],
        size: finding_size(
            Some(bytes),
            SizeBasis::Stat,
            "Blocks on disk from one stat call.",
        )?,
        active: true,
        ..FindingInput::new(ID, VERSION, FindingCategory::Log)
    }))
}

fn journal_finding(bytes: Option<Bytes>) -> Result<Finding> {
    Ok(build_finding(FindingInput {
        slug: "systemd-journal".into(),
        title: "systemd journal".into(),
        evidence: vec![
            "journalctl --disk-usage reports what archived and active journals occupy.".into(),
            "`journalctl --vacuum-size` is how this shrinks: it knows which files are sealed and which one is still being written. Disktop offers that as managers:journald.vacuum.".into(),
        ],
        manager_scope: Some("journalctl --vacuum-size".into()),
        size: match bytes {
            None => finding_size(
                None,
                SizeBasis::Unknown,
                "journalctl answered in a form Disktop could not read a size from.",
            ),
            bytes => finding_size(
                bytes,
                SizeBasis::ManagerReported,
                "The figure journalctl --disk-usage printed.",
            ),
        }?,
        confidence: FindingConfidence::Likely,
        active: true,
        ..FindingInput::new(ID, VERSION, FindingCategory::Log)
    }))
}

fn logrotate_rules(environment: &DiscoveryEnvironment) -> Result<BTreeSet<String>> {
    let mut rules = BTreeSet::new();
    for entry in environment
        .paths
        .list(&RawPath::from_utf8(LOGROTATE_DIRECTORY))?
    {
        rules.insert(basename(&entry));
        let text = environment
            .paths
            .read_text(&entry, RULE_BYTES)?
            .unwrap_or_default();
        for path in text
            .lines()
            .filter_map(|line| line.split_whitespace().next())
        {
            if let Some(name) = path
                .strip_prefix("/var/log/")
                .filter(|name| !name.is_empty())
            {
                rules.insert(name.rsplit('/').next().unwrap_or_default().into());
            }
        }
    }
    Ok(rules)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{
        Tree, answered, at, codes, discover, displays, environment, output, status, tools,
    };

    fn logs() -> DiscoveryEnvironment {
        let large = "L".repeat(400);
        environment(
            Tree::default()
                .file("/var/log/huge.log", &large)
                .file("/var/log/unrotated.log", &large)
                .file("/var/log/small.log", "s")
                .file(
                    "/etc/logrotate.d/system",
                    "  /var/log/huge.log {\n  weekly\n}\n",
                ),
        )
    }

    #[test]
    fn only_large_logs_are_reported_with_their_rotation_evidence_and_no_action() {
        let result = discover(&LogProvider, &logs());
        assert!(result.complete);
        assert_eq!(
            displays(&result.findings),
            ["/var/log/huge.log", "/var/log/unrotated.log"]
        );
        for (path, evidence) in [
            ("/var/log/huge.log", "should be being rotated"),
            ("/var/log/unrotated.log", "No rule Disktop could read"),
        ] {
            let finding = at(&result.findings, path);
            assert!(finding.evidence[0].contains(evidence), "{path}");
            assert!(finding.available_action_ids.is_empty());
        }
    }

    #[test]
    fn the_journal_is_reported_through_journalctl() {
        for (reply, bytes) in [
            (
                "Archived and active journals take up 1.2G in the file system.\n",
                Some(1_288_490_189),
            ),
            ("no size", None),
        ] {
            let mut environment = logs();
            environment.tools = tools(move |_, _| answered(reply));
            let result = discover(&LogProvider, &environment);
            let journal = result.findings.last().unwrap();
            assert_eq!(journal.id, "diagnostic.logs:systemd-journal");
            assert_eq!(journal.size.bytes, bytes);
            assert!(journal.available_action_ids.is_empty());
            assert!(journal.evidence[1].contains("managers:journald.vacuum"));
        }
    }

    #[test]
    fn a_refused_journal_or_an_empty_log_directory_is_incomplete() {
        let mut environment = environment(Tree::default().dir("/var/log"));
        environment.tools =
            tools(|_, _| output(CapabilityStatus::PermissionDenied, "Refused.", "", Some(1)));
        let result = discover(&LogProvider, &environment);
        assert!(!result.complete);
        assert_eq!(
            codes(&result),
            ["log-directory-unreadable", "journal-unreadable"]
        );
    }

    #[test]
    fn an_absent_log_directory_is_not_a_refusal() {
        assert_eq!(
            status(&LogProvider, &environment(Tree::default())),
            CapabilityStatus::MissingTool
        );
    }
}
