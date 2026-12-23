use std::sync::Arc;

use disktop_app::apply_action::{ApplyOutcome, ApplyRequest};
use disktop_app::dashboard::InventoryView;
use disktop_app::explore::{ExploreOutcome, ExploreRequest};
use disktop_app::find::{FindOutcome, FindRequest};
use disktop_app::footprint::{FootprintRequest, FootprintSummary};
use disktop_app::plan_action::{PlanOutcome, PlanRequest};
use disktop_app::scan::{ScanOutcome, ScanOverrides, ScanProgress, ScanSummary};
use disktop_app::snapshots::{DiffOutcome, RecordedScope};
use disktop_app::undo::UndoOutcome;
use disktop_core::domain::models::Filesystem;
use disktop_core::domain::paths::{RawPath, is_within};
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::JournalPage;
use disktop_core::ports::admin::AdminPort;
use disktop_core::ports::snapshots::{RetentionLimits, SnapshotSummary};
use disktop_core::{CancelToken, Result};

#[derive(Clone, Debug, PartialEq)]
pub struct Defaults {
    pub excludes: Vec<RawPath>,
    pub retention: RetentionLimits,
    pub stale_after_days: u32,
    pub ask_administrator: bool,
}

pub trait Services: Send + Sync {
    fn inventory(&self, cancel: &CancelToken) -> Result<InventoryView>;
    fn scan(
        &self,
        roots: &[RawPath],
        overrides: &ScanOverrides,
        on_progress: &mut dyn FnMut(ScanProgress),
        cancel: &CancelToken,
    ) -> Result<ScanOutcome>;
    fn record(
        &self,
        summary: &ScanSummary,
        scope: &RecordedScope,
        cancel: &CancelToken,
    ) -> Result<SnapshotSummary>;
    fn snapshots(&self, cancel: &CancelToken) -> Result<Vec<SnapshotSummary>>;
    fn diff(&self, earlier: &str, later: &str, cancel: &CancelToken) -> Result<DiffOutcome>;
    fn prune(&self, limits: &RetentionLimits) -> Result<usize>;
    fn page(&self, request: &ExploreRequest, cancel: &CancelToken) -> Result<ExploreOutcome>;
    fn find(&self, request: &FindRequest, cancel: &CancelToken) -> Result<FindOutcome>;
    fn discover(
        &self,
        request: &FootprintRequest,
        cancel: &CancelToken,
    ) -> Result<FootprintSummary>;
    fn plan(&self, request: &PlanRequest, cancel: &CancelToken) -> Result<PlanOutcome>;
    fn apply(&self, request: &ApplyRequest, cancel: &CancelToken) -> Result<ApplyOutcome>;
    fn history(
        &self,
        cursor: Option<&str>,
        limit: usize,
        cancel: &CancelToken,
    ) -> Result<JournalPage>;
    fn restore(&self, journal_id: &str, cancel: &CancelToken) -> Result<UndoOutcome>;
    fn admin(&self) -> Arc<dyn AdminPort>;
    fn defaults(&self) -> &Defaults;
    fn home(&self) -> &RawPath;
    fn now(&self) -> Timestamp;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanRoots {
    pub roots: Vec<RawPath>,
    pub network_left_out: Vec<RawPath>,
    pub removable_left_out: Vec<RawPath>,
}

pub fn everything(filesystems: &[Filesystem]) -> ScanRoots {
    let mut found = ScanRoots::default();
    for filesystem in filesystems {
        let Some(first) = filesystem.mounts.first() else {
            continue;
        };
        let system = filesystem.mounts.iter().any(|mount| mount.bytes() == b"/");
        if filesystem.network && !system {
            found.network_left_out.push(first.clone());
        } else if filesystem.removable && !system {
            found.removable_left_out.push(first.clone());
        } else if system || on_local_disk(filesystem) {
            found.roots.extend(entry_points(filesystem, filesystems));
        }
    }
    found.roots.sort();
    found.roots.dedup();
    found
}

fn on_local_disk(filesystem: &Filesystem) -> bool {
    !filesystem.source.starts_with("/dev/loop")
        && (filesystem.device_id.is_some()
            || filesystem.source.starts_with("/dev/")
            || matches!(filesystem.r#type.as_str(), "zfs" | "btrfs" | "bcachefs"))
}

fn entry_points(
    filesystem: &Filesystem,
    filesystems: &[Filesystem],
) -> impl Iterator<Item = RawPath> {
    filesystem
        .mounts
        .iter()
        .filter(|mount| {
            let around =
                |other: &&RawPath| other != mount && is_within(other.bytes(), mount.bytes());
            let nearest = filesystems
                .iter()
                .flat_map(|other| &other.mounts)
                .filter(around)
                .max_by_key(|other| other.bytes().len());
            nearest.is_none_or(|nearest| !filesystem.mounts.contains(nearest))
        })
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filesystem(source: &str, r#type: &str, mounts: &[&str]) -> Filesystem {
        Filesystem {
            source: source.into(),
            r#type: r#type.into(),
            mounts: mounts.iter().map(|path| RawPath::from_utf8(path)).collect(),
            ..Filesystem::default()
        }
    }

    fn paths(texts: &[&str]) -> Vec<RawPath> {
        texts.iter().map(|text| RawPath::from_utf8(text)).collect()
    }

    #[test]
    fn everything_is_every_local_disk_and_names_what_it_leaves_out() {
        let nas = Filesystem {
            network: true,
            ..filesystem("nas:/share", "nfs4", &["/mnt/nas"])
        };
        let stick = Filesystem {
            removable: true,
            ..filesystem("/dev/sdb1", "vfat", &["/run/media/me/STICK"])
        };
        let found = everything(&[
            filesystem("/dev/nvme0n1p2", "btrfs", &["/", "/home", "/var/log"]),
            filesystem("/dev/nvme0n1p1", "vfat", &["/boot"]),
            filesystem("/dev/sda1", "btrfs", &["/srv/a", "/srv/b", "/srv/a/inner"]),
            filesystem("tank/data", "zfs", &["/tank"]),
            filesystem("tmpfs", "tmpfs", &["/tmp"]),
            filesystem("overlay", "overlay", &["/var/lib/docker/overlay2/x"]),
            filesystem("/dev/loop3", "squashfs", &["/snap/core/1"]),
            filesystem("/dev/sdc1", "ext4", &[]),
            nas,
            stick,
        ]);
        assert_eq!(
            found.roots,
            paths(&["/", "/boot", "/srv/a", "/srv/b", "/tank"])
        );
        assert_eq!(found.network_left_out, paths(&["/mnt/nas"]));
        assert_eq!(found.removable_left_out, paths(&["/run/media/me/STICK"]));
    }

    #[test]
    fn a_mount_below_another_filesystem_is_scanned_on_its_own() {
        let found = everything(&[
            filesystem(
                "/dev/sda1",
                "btrfs",
                &["/", "/home/me/vm", "/home/me/vm/old", "/var"],
            ),
            filesystem("/dev/sdb1", "ext4", &["/home"]),
        ]);
        assert_eq!(found.roots, paths(&["/", "/home", "/home/me/vm"]));
    }

    #[test]
    fn the_filesystem_holding_the_root_directory_is_always_scanned() {
        for root in [
            filesystem("overlay", "overlay", &["/"]),
            Filesystem {
                removable: true,
                ..filesystem("/dev/sdb2", "ext4", &["/"])
            },
            Filesystem {
                network: true,
                ..filesystem("nas:/root", "nfs4", &["/"])
            },
        ] {
            assert_eq!(everything(&[root]).roots, paths(&["/"]));
        }
    }
}
