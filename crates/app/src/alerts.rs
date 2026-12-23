use disktop_core::domain::models::{Alert, AlertKind, Filesystem};
use disktop_core::domain::sizes::{
    Units, format_bytes, used_percent_of_inodes, used_percent_of_space,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AlertThresholds {
    pub space_percent: f64,
    pub inode_percent: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlertFormat {
    pub units: Units,
}

pub fn evaluate_alerts(
    filesystems: &[Filesystem],
    thresholds: AlertThresholds,
    format: AlertFormat,
) -> Vec<Alert> {
    let mut alerts = Vec::new();
    for filesystem in filesystems {
        if filesystem.network || filesystem.read_only == Some(true) {
            continue;
        }
        let mut alert = |kind, used_percent, threshold_percent, message| {
            if used_percent >= threshold_percent {
                alerts.push(Alert {
                    filesystem_id: filesystem.id.clone(),
                    kind,
                    used_percent,
                    threshold_percent,
                    message,
                });
            }
        };
        let mounts = describe_mounts(filesystem);

        let space = used_percent_of_space(
            filesystem.total_bytes,
            filesystem.free_bytes,
            filesystem.available_bytes,
        );
        let available = format_bytes(filesystem.available_bytes, format.units);
        alert(
            AlertKind::LowSpace,
            space,
            thresholds.space_percent,
            format!(
                "{mounts} {} filesystem is {space}% used with {available} available.",
                filesystem.r#type
            ),
        );

        if let (Some(total @ 1..), Some(free)) = (filesystem.total_inodes, filesystem.free_inodes) {
            alert(
                AlertKind::LowInodes,
                used_percent_of_inodes(total, free),
                thresholds.inode_percent,
                format!(
                    "{mounts} has {free} inodes left; low inodes fail writes even when blocks are free."
                ),
            );
        }
    }
    alerts
}

fn describe_mounts(filesystem: &Filesystem) -> String {
    let points: Vec<_> = filesystem
        .mounts
        .iter()
        .map(|mount| mount.display())
        .collect();
    match points.as_slice() {
        [first, second, rest @ ..] if !rest.is_empty() => {
            format!("{first}, {second} and {} more", rest.len())
        }
        _ => points.join(" and "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::paths::RawPath;

    fn filesystem(free: u64) -> Filesystem {
        Filesystem {
            id: "fs-8-1".into(),
            r#type: "ext4".into(),
            source: "/dev/sda1".into(),
            mounts: vec![RawPath::from_utf8("/")],
            total_bytes: 1000,
            free_bytes: free,
            available_bytes: free,
            ..Filesystem::default()
        }
    }

    fn evaluate(filesystem: Filesystem) -> Vec<Alert> {
        let thresholds = AlertThresholds {
            space_percent: 90.0,
            inode_percent: 90.0,
        };
        let format = AlertFormat { units: Units::Iec };
        evaluate_alerts(&[filesystem], thresholds, format)
    }

    #[test]
    fn an_alert_needs_the_threshold_to_be_really_reached() {
        assert_eq!(evaluate(filesystem(101)), []);
        assert_eq!(
            evaluate(filesystem(100)),
            [Alert {
                filesystem_id: "fs-8-1".into(),
                kind: AlertKind::LowSpace,
                used_percent: 90.0,
                threshold_percent: 90.0,
                message: "/ ext4 filesystem is 90% used with 100 B available.".into(),
            }]
        );
    }

    #[test]
    fn low_inodes_are_their_own_alert() {
        let with_inodes = |total, free| Filesystem {
            total_inodes: Some(total),
            free_inodes: Some(free),
            ..filesystem(900)
        };
        let alerts = evaluate(with_inodes(100, 2));
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].kind, AlertKind::LowInodes);
        assert_eq!(
            alerts[0].message,
            "/ has 2 inodes left; low inodes fail writes even when blocks are free."
        );
        assert_eq!(evaluate(with_inodes(0, 0)), []);
    }

    #[test]
    fn a_network_or_read_only_filesystem_raises_nothing() {
        let full = Filesystem {
            total_inodes: Some(10),
            free_inodes: Some(0),
            ..filesystem(0)
        };
        assert_eq!(evaluate(full.clone()).len(), 2);
        assert_eq!(
            evaluate(Filesystem {
                network: true,
                ..full.clone()
            }),
            []
        );
        assert_eq!(
            evaluate(Filesystem {
                r#type: "iso9660".into(),
                read_only: Some(true),
                ..full
            }),
            []
        );
    }

    #[test]
    fn one_alert_names_every_mount_of_a_filesystem() {
        for (mounts, text) in [
            (&["/", "/home"][..], "/ and /home ext4"),
            (&["/", "/home", "/var", "/srv"], "/, /home and 2 more ext4"),
        ] {
            let alerts = evaluate(Filesystem {
                mounts: mounts.iter().map(|at| RawPath::from_utf8(at)).collect(),
                ..filesystem(1)
            });
            assert_eq!(alerts.len(), 1);
            assert!(alerts[0].message.starts_with(text), "{}", alerts[0].message);
        }
    }
}
