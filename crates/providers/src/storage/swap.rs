use disktop_core::domain::findings::{FindingCategory, FindingConfidence, SizeBasis, finding_size};
use disktop_core::domain::models::{Capability, CapabilityStatus, EntryKind};
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use crate::support::{
    FindingInput, absolute_path, available, build_finding, exists, missing_tool, slug_for_path,
};

const ID: &str = "storage.swap";
const VERSION: u32 = 1;
const SWAPS: &str = "/proc/swaps";
const HIBERNATION_CANDIDATES: [&str; 3] = ["/swapfile", "/swap.img", "/var/swap"];
const SWAPS_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Default)]
pub struct SwapProvider;

impl SwapProvider {
    pub fn new() -> Self {
        Self
    }
}

fn swap_areas(environment: &DiscoveryEnvironment) -> Result<Vec<SwapArea>> {
    let text = environment
        .paths
        .read_text(&RawPath::from_utf8(SWAPS), SWAPS_BYTES)?
        .unwrap_or_default();
    Ok(parse_swaps(&text))
}

impl FindingProvider for SwapProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::Swap]
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        if !exists(environment, &RawPath::from_utf8(SWAPS))? {
            return Ok(Capability {
                status: CapabilityStatus::UnsupportedKernel,
                explanation: format!("{SWAPS} is not readable on this machine."),
            });
        }
        let areas = swap_areas(environment)?.len();
        Ok(if areas > 0 {
            available(format!("{areas} swap areas are active."))
        } else {
            missing_tool("No swap area is active on this machine.")
        })
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let mut areas = swap_areas(environment)?;
        areas.retain(|area| !is_memory_backed(&area.filename));
        let mut findings = Vec::new();

        for area in &areas {
            let path = absolute_path(Some(&area.filename));
            findings.push(build_finding(FindingInput {
                slug: slug_for_path(path.as_ref().unwrap_or(&RawPath::from_utf8(SWAPS))),
                title: format!("Swap {} {}", area.kind, area.filename),
                evidence: vec![
                    format!(
                        "{SWAPS} reports it as an active swap {} at priority {}.",
                        area.kind, area.priority
                    ),
                    format!(
                        "{} KiB of {} KiB are in use right now.",
                        area.used_kibibytes, area.size_kibibytes
                    ),
                    "Removing it frees no usable space: it is where memory overflows, and on a machine that hibernates it is where memory is written.".into(),
                ],
                paths: path.into_iter().collect(),
                size: finding_size(
                    Some(area.size_kibibytes.saturating_mul(1024)),
                    SizeBasis::Stat,
                    &format!("The size {SWAPS} reports, in bytes."),
                )?,
                active: true,
                ..FindingInput::new(ID, VERSION, FindingCategory::Swap)
            }));
        }

        for candidate in HIBERNATION_CANDIDATES {
            if areas.iter().any(|area| area.filename == candidate) {
                continue;
            }
            let path = RawPath::from_utf8(candidate);
            let Some(facts) = environment
                .paths
                .facts(&path)?
                .filter(|facts| facts.kind == EntryKind::File)
            else {
                continue;
            };
            findings.push(build_finding(FindingInput {
                slug: slug_for_path(&path),
                title: format!("Inactive swap file {candidate}"),
                evidence: vec![
                    format!("{candidate} exists but {SWAPS} does not list it as active."),
                    "It may still be the hibernation target, so it is reported rather than offered."
                        .into(),
                ],
                paths: vec![path],
                size: finding_size(
                    Some(facts.allocated_bytes),
                    SizeBasis::Stat,
                    "Blocks on disk from one stat call.",
                )?,
                confidence: FindingConfidence::Uncertain,
                active: true,
                ..FindingInput::new(ID, VERSION, FindingCategory::Swap)
            }));
        }

        Ok(DiscoveryResult {
            findings,
            warnings: vec![],
            complete: true,
        })
    }
}

fn is_memory_backed(filename: &str) -> bool {
    ["/dev/zram", "/dev/ram"].iter().any(|device| {
        filename.strip_prefix(device).is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
    })
}

struct SwapArea {
    filename: String,
    kind: String,
    size_kibibytes: u64,
    used_kibibytes: u64,
    priority: String,
}

fn parse_swaps(text: &str) -> Vec<SwapArea> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let mut columns = line.split_whitespace();
            Some(SwapArea {
                filename: columns.next()?.into(),
                kind: columns.next()?.into(),
                size_kibibytes: columns.next()?.parse().ok()?,
                used_kibibytes: columns.next()?.parse().ok()?,
                priority: columns.next()?.into(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{Tree, at, discover, environment, status};

    const HEADER: &str = "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n";

    #[test]
    fn swap_areas_are_reported_in_bytes_with_no_action() {
        let table = format!("{HEADER}/swapfile   file\t\t8388604\t\t262144\t\t-2\nshort line\n");
        let environment = environment(Tree::default().file(SWAPS, &table).file("/swapfile", "s"));
        let found = discover(&SwapProvider, &environment).findings;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].size.bytes, Some(8_589_930_496));
        assert!(found[0].available_action_ids.is_empty() && found[0].active);
        assert!(found[0].evidence[0].contains("-2"));
    }

    #[test]
    fn compressed_memory_is_not_space_on_a_disk() {
        let table = format!(
            "{HEADER}/dev/zram0 partition\t16133116\t681160\t\t100\n/dev/nvme0n1p5 partition\t8388604\t\t0\t\t-2\n"
        );
        let environment = environment(Tree::default().file(SWAPS, &table));
        assert_eq!(
            status(&SwapProvider, &environment),
            CapabilityStatus::Available
        );
        let found = discover(&SwapProvider, &environment).findings;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Swap partition /dev/nvme0n1p5");
    }

    #[test]
    fn an_inactive_swap_file_is_reported_and_never_offered() {
        let tree = Tree::default()
            .file(SWAPS, HEADER)
            .file("/swap.img", "swap")
            .dir("/var/swap");
        let found = discover(&SwapProvider, &environment(tree)).findings;
        assert_eq!(found.len(), 1);
        let inactive = at(&found, "/swap.img");
        assert_eq!(inactive.size.bytes, Some(4));
        assert_eq!(inactive.confidence, FindingConfidence::Uncertain);
        assert!(inactive.available_action_ids.is_empty());
    }

    #[test]
    fn no_table_and_no_active_area_are_different_answers() {
        assert_eq!(
            status(&SwapProvider, &environment(Tree::default())),
            CapabilityStatus::UnsupportedKernel
        );
        assert_eq!(
            status(
                &SwapProvider,
                &environment(Tree::default().file(SWAPS, HEADER))
            ),
            CapabilityStatus::MissingTool
        );
    }
}
