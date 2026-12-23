use disktop_core::domain::findings::{Finding, FindingCategory, FindingConfidence};
use disktop_core::domain::models::{Capability, CapabilityStatus, Warning};
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{
    DiscoveryEnvironment, DiscoveryResult, FindingProvider, ToolOutput,
};
use disktop_core::{CancelToken, Error, Result};

use super::is_whole_number;
use crate::support::{
    FindingInput, available, basename, build_finding, child_directories, join_path, safe_slug,
    safe_text, slug_for_path,
};

const ID: &str = "storage.system-snapshots";
const VERSION: u32 = 1;
const TIMESHIFT_ROOTS: [&str; 3] = ["/timeshift", "/run/timeshift", "/mnt/timeshift"];

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemSnapshotsProvider;

impl SystemSnapshotsProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for SystemSnapshotsProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::SystemSnapshot]
    }

    fn probe(
        &self,
        _environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        Ok(available("Snapshot sources are read where they exist."))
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
        for root in TIMESHIFT_ROOTS {
            stop_if_cancelled(cancel)?;
            for snapshot in child_directories(
                environment,
                &join_path(&RawPath::from_utf8(root), &["snapshots"]),
            )? {
                result.findings.push(snapshot_finding(
                    slug_for_path(&snapshot),
                    format!("Timeshift snapshot {}", basename(&snapshot)),
                    vec![
                        "A system restore point Timeshift owns; remove it with Timeshift so its own index stays correct.".into(),
                        "A snapshot shares blocks with the live filesystem, so deleting it may free nothing.".into(),
                    ],
                    vec![snapshot],
                ));
            }
        }
        stop_if_cancelled(cancel)?;
        let btrfs = environment
            .tools
            .run("btrfs", &["subvolume", "list", "/"], cancel);
        stop_if_cancelled(cancel)?;
        read_btrfs(&btrfs, &mut result);
        let zfs = environment.tools.run(
            "zfs",
            &["list", "-H", "-p", "-t", "snapshot", "-o", "name,used"],
            cancel,
        );
        stop_if_cancelled(cancel)?;
        read_zfs(&zfs, &mut result);
        Ok(result)
    }
}

fn stop_if_cancelled(cancel: &CancelToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn snapshot_finding(
    slug: String,
    title: String,
    evidence: Vec<String>,
    paths: Vec<RawPath>,
) -> Finding {
    build_finding(FindingInput {
        slug,
        title,
        evidence,
        paths,
        confidence: FindingConfidence::Uncertain,
        ..FindingInput::new(ID, VERSION, FindingCategory::SystemSnapshot)
    })
}

fn read_btrfs(outcome: &ToolOutput, result: &mut DiscoveryResult) {
    match outcome.capability.status {
        CapabilityStatus::Available => {}
        CapabilityStatus::MissingTool => return,
        _ => {
            result.warnings.push(Warning::new(
                "subvolumes-unavailable",
                "btrfs subvolumes were not read: either this filesystem is not btrfs, or listing its subvolumes needs privilege.",
            ));
            return;
        }
    }
    for line in outcome.stdout.lines() {
        let Some((id, path)) = parse_subvolume(line.trim()) else {
            continue;
        };
        result.findings.push(snapshot_finding(
            format!("btrfs-{}", safe_slug(id, 32)),
            format!("btrfs subvolume {}", safe_text(path, 120)),
            vec![
                format!(
                    "btrfs subvolume list reported it as subvolume {}.",
                    safe_text(id, 32)
                ),
                "Subvolumes share extents, so a subvolume's size is not space that deleting it would free.".into(),
            ],
            vec![],
        ));
    }
}

fn parse_subvolume(line: &str) -> Option<(&str, &str)> {
    let (id, rest) = line.strip_prefix("ID ")?.split_once(' ')?;
    let (_, path) = rest.split_once(" path ")?;
    (is_whole_number(id) && !path.is_empty()).then_some((id, path))
}

fn ran_and_failed(explanation: &str) -> bool {
    let explanation = explanation.to_ascii_lowercase();
    [
        "failed",
        "disappeared before it could run",
        "could not be started",
        "did not finish",
        "was stopped",
        "was terminated",
    ]
    .iter()
    .any(|sign| explanation.contains(sign))
}

fn read_zfs(outcome: &ToolOutput, result: &mut DiscoveryResult) {
    let status = outcome.capability.status;
    let explanation = &outcome.capability.explanation;
    let absent = status == CapabilityStatus::MissingTool
        && outcome.exit_code.is_none()
        && outcome.stdout.is_empty()
        && outcome.stderr.is_empty()
        && !ran_and_failed(explanation);
    if absent {
        return;
    }
    if status != CapabilityStatus::Available || outcome.exit_code != Some(0) {
        let (code, advice) = if status == CapabilityStatus::PermissionDenied {
            (
                "zfs-denied",
                "Ask the pool administrator to grant this account read access.",
            )
        } else {
            (
                "zfs-unavailable",
                "Check that the installed ZFS tools can query the pool.",
            )
        };
        result.warnings.push(Warning::new(
            code,
            format!(
                "ZFS snapshots were not read: {}. {advice}",
                safe_text(explanation, 256)
            ),
        ));
        result.complete = false;
        return;
    }

    let mut malformed = 0;
    for line in outcome.stdout.split('\n').filter(|line| !line.is_empty()) {
        let row = line.split_once('\t').filter(|(name, used)| {
            is_whole_number(used)
                && name
                    .split_once('@')
                    .is_some_and(|(dataset, snapshot)| !dataset.is_empty() && !snapshot.is_empty())
        });
        let Some((name, used)) = row else {
            malformed += 1;
            continue;
        };
        result.findings.push(snapshot_finding(
            format!("zfs-{}", safe_slug(name, 64)),
            format!("ZFS snapshot {}", safe_text(name, 120)),
            vec![
                format!("zfs list reports {used} bytes as used by this snapshot alone."),
                "That figure counts only blocks no other snapshot references; destroying several at once can free more.".into(),
            ],
            vec![],
        ));
    }
    if malformed > 0 {
        let rows = if malformed == 1 {
            "row was"
        } else {
            "rows were"
        };
        result.warnings.push(Warning::new(
            "zfs-output-unreadable",
            format!(
                "{malformed} ZFS snapshot {rows} unreadable; valid rows are retained. Check the installed ZFS tool's output format."
            ),
        ));
        result.complete = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{
        Tree, absent, answered, assert_printable, at, codes, discover, environment, output, tools,
    };

    fn read(btrfs: ToolOutput, zfs: ToolOutput) -> DiscoveryResult {
        let mut environment = environment(Tree::default());
        environment.tools = tools(move |name, _| match name {
            "btrfs" => btrfs.clone(),
            _ => zfs.clone(),
        });
        let result = discover(&SystemSnapshotsProvider, &environment);
        assert_printable(&result.findings);
        for finding in &result.findings {
            assert!(finding.available_action_ids.is_empty(), "{}", finding.id);
        }
        result
    }

    #[test]
    fn timeshift_snapshots_are_read_only_on_a_machine_with_no_snapshot_tools() {
        let environment =
            environment(Tree::default().dir("/mnt/timeshift/snapshots/2026-09-01_00-00-01/x"));
        let result = discover(&SystemSnapshotsProvider, &environment);
        assert!(result.complete && result.warnings.is_empty());
        assert_eq!(result.findings.len(), 1);
        let snapshot = at(
            &result.findings,
            "/mnt/timeshift/snapshots/2026-09-01_00-00-01",
        );
        assert!(snapshot.available_action_ids.is_empty());
        assert!(snapshot.evidence[1].contains("may free nothing"));
    }

    #[test]
    fn btrfs_subvolumes_are_read_and_a_refusal_does_not_make_the_run_incomplete() {
        let listing = "ID 256 gen 12 top level 5 path @\nID 257 gen 44 top level 5 path @home\nnoise\nID x gen 1 path y\n";
        let result = read(answered(listing), absent());
        let titles: Vec<&str> = result
            .findings
            .iter()
            .map(|finding| finding.title.as_str())
            .collect();
        assert_eq!(titles, ["btrfs subvolume @", "btrfs subvolume @home"]);

        let refused = output(
            CapabilityStatus::PermissionDenied,
            "/usr/bin/btrfs could not be run by this user.",
            "",
            Some(1),
        );
        let result = read(refused, absent());
        assert!(result.complete);
        assert_eq!(codes(&result), ["subvolumes-unavailable"]);
        assert!(result.warnings[0].message.contains("not btrfs"));
    }

    #[test]
    fn an_absent_or_empty_zfs_is_complete_and_a_failed_one_is_not() {
        for zfs in [absent(), answered("")] {
            let result = read(absent(), zfs);
            assert!(result.complete && result.warnings.is_empty() && result.findings.is_empty());
        }
        let missing = CapabilityStatus::MissingTool;
        for (zfs, code) in [
            (
                output(missing, "zfs failed: cannot open /dev/zfs", "", Some(1)),
                "zfs-unavailable",
            ),
            (
                output(
                    missing,
                    "/usr/sbin/zfs disappeared before it could run.",
                    "",
                    None,
                ),
                "zfs-unavailable",
            ),
            (
                output(
                    missing,
                    "zfs did not finish within 10000 ms and was stopped.",
                    "",
                    None,
                ),
                "zfs-unavailable",
            ),
            (
                output(CapabilityStatus::Available, "zfs responded.", "", Some(1)),
                "zfs-unavailable",
            ),
            (
                output(CapabilityStatus::UnsupportedKernel, "No module.", "", None),
                "zfs-unavailable",
            ),
            (
                output(
                    CapabilityStatus::PermissionDenied,
                    "Refused.\u{1b}[31m",
                    "",
                    Some(1),
                ),
                "zfs-denied",
            ),
        ] {
            let result = read(answered("ID 256 gen 12 top level 5 path @\n"), zfs);
            assert!(!result.complete);
            assert_eq!(result.findings.len(), 1);
            assert_eq!(codes(&result), [code]);
            assert!(!result.warnings[0].message.contains('\u{1b}'));
        }
    }

    #[test]
    fn malformed_zfs_rows_are_counted_and_valid_ones_kept() {
        let long = format!("tank/{}@snap", "d".repeat(300));
        let rows = format!(
            "tank/data@good\t4096\n{long}\t1\nnot-a-snapshot\t2048\ntank/data@bad\tunknown\ntank/data@extra\t1\textra\n"
        );
        let result = read(absent(), answered(&rows));
        assert!(!result.complete);
        assert_eq!(result.findings.len(), 2);
        assert!(result.findings[0].title.contains("good"));
        assert_eq!(codes(&result), ["zfs-output-unreadable"]);
        assert!(
            result.warnings[0]
                .message
                .contains("3 ZFS snapshot rows were unreadable")
        );
    }

    #[test]
    fn a_cancelled_query_is_never_an_empty_success() {
        for (stop, expected) in [("btrfs", 1), ("zfs", 2)] {
            let cancel = CancelToken::new();
            let during = cancel.clone();
            let port = tools(move |name, _| {
                if name == stop {
                    during.cancel();
                }
                absent()
            });
            let mut environment = environment(Tree::default());
            environment.tools = port.clone();
            assert_eq!(
                SystemSnapshotsProvider.discover(&environment, &cancel),
                Err(Error::Cancelled)
            );
            assert_eq!(port.calls.lock().unwrap().len(), expected);
        }
    }
}
