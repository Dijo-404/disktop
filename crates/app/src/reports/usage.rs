use disktop_core::domain::models::Filesystem;
use disktop_core::domain::sizes::{used_percent_of_inodes, used_percent_of_space};
use disktop_core::domain::time::Timestamp;

const LAST_JAVASCRIPT_MILLISECOND: i128 = 8_640_000_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilesystemUsage {
    pub used_percent: f64,
    pub inodes_used_percent: Option<f64>,
}

pub fn filesystem_usage(filesystem: &Filesystem) -> FilesystemUsage {
    FilesystemUsage {
        used_percent: used_percent_of_space(
            filesystem.total_bytes,
            filesystem.free_bytes,
            filesystem.available_bytes,
        ),
        inodes_used_percent: filesystem
            .total_inodes
            .filter(|total| *total != 0)
            .zip(filesystem.free_inodes)
            .map(|(total, free)| used_percent_of_inodes(total, free)),
    }
}

pub fn instant_from_nanoseconds(nanoseconds: i128) -> Option<String> {
    let milliseconds = nanoseconds / 1_000_000;
    (nanoseconds > 0 && milliseconds <= LAST_JAVASCRIPT_MILLISECOND)
        .then(|| Timestamp::from_millis(milliseconds as i64).to_iso())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_nobody_recorded_or_a_date_cannot_hold_is_absent() {
        for (nanoseconds, instant) in [
            (0, None),
            (-1, None),
            (1, Some("1970-01-01T00:00:00.000Z")),
            (1_759_190_400_123_456_789, Some("2025-09-30T00:00:00.123Z")),
            (
                LAST_JAVASCRIPT_MILLISECOND * 1_000_000,
                Some("+275760-09-13T00:00:00.000Z"),
            ),
            ((LAST_JAVASCRIPT_MILLISECOND + 1) * 1_000_000, None),
        ] {
            assert_eq!(instant_from_nanoseconds(nanoseconds).as_deref(), instant);
        }
    }

    #[test]
    fn a_filesystem_without_inode_counts_has_no_inode_share() {
        let filesystem = |total_inodes, free_inodes| Filesystem {
            total_bytes: 1000,
            free_bytes: 100,
            available_bytes: 50,
            total_inodes,
            free_inodes,
            ..Filesystem::default()
        };
        for (total, free, share) in [
            (None, None, None),
            (Some(10), None, None),
            (Some(0), Some(0), None),
            (Some(10), Some(5), Some(50.0)),
        ] {
            let usage = filesystem_usage(&filesystem(total, free));
            assert_eq!(usage.used_percent, 94.0);
            assert_eq!(usage.inodes_used_percent, share);
        }
    }
}
