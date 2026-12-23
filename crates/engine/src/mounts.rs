use crate::walk::is_within;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountRow {
    pub id: u64,
    pub parent_id: u64,
    pub superblock: Vec<u8>,
    pub root: Vec<u8>,
    pub mount_point: Vec<u8>,
    pub filesystem_type: Vec<u8>,
}

pub fn read() -> Vec<MountRow> {
    std::fs::read("/proc/self/mountinfo")
        .map(|table| parse(&table))
        .unwrap_or_default()
}

pub fn parse(table: &[u8]) -> Vec<MountRow> {
    table
        .split(|byte| *byte == b'\n')
        .filter_map(parse_line)
        .collect()
}

fn parse_line(line: &[u8]) -> Option<MountRow> {
    let fields: Vec<&[u8]> = line.split(|byte| *byte == b' ').collect();
    let separator = fields.iter().skip(6).position(|field| *field == b"-")? + 6;
    let filesystem_type = fields.get(separator + 1)?;
    Some(MountRow {
        id: number(fields.first()?)?,
        parent_id: number(fields.get(1)?)?,
        superblock: fields.get(2)?.to_vec(),
        root: unescape_octal(fields.get(3)?),
        mount_point: unescape_octal(fields.get(4)?),
        filesystem_type: unescape_octal(filesystem_type),
    })
}

fn number(field: &[u8]) -> Option<u64> {
    std::str::from_utf8(field).ok()?.parse().ok()
}

pub fn unescape_octal(field: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(field.len());
    let mut index = 0;
    while index < field.len() {
        if field[index] == b'\\' && index + 3 < field.len() {
            let digits = &field[index + 1..index + 4];
            if digits.iter().all(|byte| (b'0'..=b'7').contains(byte)) {
                let value = digits
                    .iter()
                    .fold(0u16, |total, byte| total * 8 + u16::from(byte - b'0'));
                decoded.push(value as u8);
                index += 4;
                continue;
            }
        }
        decoded.push(field[index]);
        index += 1;
    }
    decoded
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Enter,
    OtherFilesystem(Vec<u8>),
    Repeats,
    Contains,
}

#[derive(Clone)]
pub struct View {
    pub mount: MountRow,
    at: Vec<u8>,
    tree: Vec<u8>,
}

impl View {
    pub fn of_root(rows: &[MountRow], root_path: &[u8], root_mount: u64) -> Option<View> {
        let mount = rows.iter().find(|row| row.id == root_mount)?;
        Some(View {
            at: root_path.to_vec(),
            tree: rebase(root_path, &mount.mount_point, &mount.root)?,
            mount: mount.clone(),
        })
    }

    fn shows(&self, row: &MountRow, below: &HashMap<u64, Vec<&MountRow>>) -> bool {
        self.may_overlap(row)
            && rebase(&row.root, &self.tree, &self.at)
                .is_some_and(|original| mount_at(below, self.mount.id, &original) == self.mount.id)
    }

    fn may_overlap(&self, row: &MountRow) -> bool {
        // NFS reports "/" as the root of every mount, so its trees cannot be compared.
        self.mount.id != row.id
            && same_filesystem(&self.mount, row)
            && !row.filesystem_type.starts_with(b"nfs")
    }
}

fn same_filesystem(left: &MountRow, right: &MountRow) -> bool {
    left.superblock == right.superblock && left.filesystem_type == right.filesystem_type
}

#[derive(Default)]
pub struct MountPlan {
    decisions: HashMap<u64, Decision>,
    pub unreached: Vec<(u64, Vec<u8>)>,
}

impl MountPlan {
    pub fn new(
        rows: &[MountRow],
        views: &mut Vec<View>,
        root_path: &[u8],
        root_mount: u64,
        cross_filesystems: bool,
    ) -> MountPlan {
        let mut decisions = HashMap::new();
        let Some(root) = View::of_root(rows, root_path, root_mount) else {
            return MountPlan::default();
        };

        let mut below: HashMap<u64, Vec<&MountRow>> = HashMap::new();
        for row in rows.iter().filter(|row| row.id != row.parent_id) {
            below.entry(row.parent_id).or_default().push(row);
        }

        let mut pending = Vec::new();
        for row in rows {
            if row.id == root_mount
                || row.mount_point == root_path
                || !is_within(root_path, &row.mount_point)
            {
                continue;
            }
            if !cross_filesystems && !same_filesystem(row, &root.mount) {
                decisions.insert(
                    row.id,
                    Decision::OtherFilesystem(row.filesystem_type.clone()),
                );
            } else if mount_at(&below, root_mount, &row.mount_point) == row.id {
                pending.push((
                    mount_at(&below, root_mount, parent_of(&row.mount_point)),
                    row,
                ));
            }
        }
        // Mount IDs are recycled, so table order alone could count a small bind mount before the tree it repeats.
        pending.sort_by_key(|(_, row)| row.root.len());

        let mut inside = vec![root];
        while let Some(next) = pending
            .iter()
            .position(|(holder, _)| inside.iter().any(|view| view.mount.id == *holder))
        {
            let (_, row) = pending.remove(next);
            let repeats = views
                .iter()
                .chain(&inside)
                .any(|view| view.shows(row, &below));
            let contains = inside
                .iter()
                .any(|view| view.may_overlap(row) && is_within(&row.root, &view.tree));
            let decision = if repeats {
                Decision::Repeats
            } else if contains {
                Decision::Contains
            } else {
                let entered = View {
                    mount: row.clone(),
                    at: row.mount_point.clone(),
                    tree: row.root.clone(),
                };
                views.push(entered.clone());
                inside.push(entered);
                Decision::Enter
            };
            decisions.insert(row.id, decision);
        }
        let unreached = pending
            .into_iter()
            .filter(|(_, row)| !views.iter().any(|view| view.shows(row, &below)))
            .map(|(_, row)| (row.id, row.mount_point.clone()))
            .collect();
        MountPlan {
            decisions,
            unreached,
        }
    }

    pub fn decision(&self, mount_id: u64) -> Option<&Decision> {
        self.decisions.get(&mount_id)
    }
}

fn parent_of(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|byte| *byte == b'/') {
        Some(slash) if slash > 0 => &path[..slash],
        _ => b"/",
    }
}

fn mount_at(below: &HashMap<u64, Vec<&MountRow>>, from: u64, path: &[u8]) -> u64 {
    let mut mount = from;
    while let Some(next) = below.get(&mount).and_then(|rows| {
        rows.iter()
            .filter(|row| is_within(&row.mount_point, path))
            .min_by_key(|row| row.mount_point.len())
    }) {
        mount = next.id;
    }
    mount
}

pub fn rebase(path: &[u8], from: &[u8], to: &[u8]) -> Option<Vec<u8>> {
    if !is_within(from, path) {
        return None;
    }
    let suffix: &[u8] = if from == b"/" {
        path
    } else {
        &path[from.len()..]
    };
    if to == b"/" {
        return Some(if suffix.is_empty() {
            b"/".to_vec()
        } else {
            suffix.to_vec()
        });
    }
    if suffix == b"/" {
        return Some(to.to_vec());
    }
    let mut rebased = to.to_vec();
    rebased.extend_from_slice(suffix);
    Some(rebased)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planned(rows: &[MountRow], root_path: &[u8], root_mount: u64) -> MountPlan {
        plan_with(rows, &[(root_path, root_mount)], false)
    }

    fn plan_with(rows: &[MountRow], roots: &[(&[u8], u64)], cross: bool) -> MountPlan {
        let mut views = roots
            .iter()
            .filter_map(|(path, mount)| View::of_root(rows, path, *mount))
            .collect();
        let (path, mount) = roots[0];
        MountPlan::new(rows, &mut views, path, mount, cross)
    }

    const DESKTOP: &[u8] = b"\
24 30 0:23 / /proc rw,nosuid,nodev,noexec,relatime shared:5 - proc proc rw
25 30 0:24 / /sys rw,nosuid,nodev,noexec,relatime shared:6 - sysfs sys rw
26 30 0:6 / /dev rw,nosuid,relatime shared:2 - devtmpfs dev rw,size=16037728k
27 30 0:25 / /run rw,nosuid,nodev,relatime shared:12 - tmpfs run rw,mode=755
30 1 0:28 /@ / rw,relatime shared:1 - btrfs /dev/mapper/root rw,ssd,subvolid=256,subvol=/@
49 30 0:28 /@snapshots /.snapshots rw,relatime shared:109 - btrfs /dev/mapper/root rw,subvolid=260,subvol=/@snapshots
48 30 0:28 /@home /home rw,relatime shared:113 - btrfs /dev/mapper/root rw,subvolid=257,subvol=/@home
50 30 0:28 /@tmp /tmp rw,relatime shared:117 - btrfs /dev/mapper/root rw,subvolid=261,subvol=/@tmp
60 30 0:28 /@log /var/log rw,relatime shared:121 - btrfs /dev/mapper/root rw,subvolid=258,subvol=/@log
61 30 0:28 /@pkg /var/cache/pacman/pkg rw,relatime shared:125 - btrfs /dev/mapper/root rw,subvolid=259,subvol=/@pkg
156 30 259:7 / /boot rw,relatime shared:129 - vfat /dev/nvme0n1p4 rw,fmask=0022
267 27 0:66 / /run/user/1000 rw,nosuid,nodev,relatime shared:458 - tmpfs tmpfs rw,size=3226616k
";

    #[test]
    fn a_line_is_read_field_by_field_and_its_paths_unescaped() {
        let rows = parse(
            b"36 35 98:0 /mnt\\0401 /mnt/with\\040space rw,noatime master:1 shared:2 - ext3 /dev/root rw\n",
        );
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.id, 36);
        assert_eq!(row.parent_id, 35);
        assert_eq!(row.superblock, b"98:0");
        assert_eq!(row.root, b"/mnt 1");
        assert_eq!(row.mount_point, b"/mnt/with space");
        assert_eq!(row.filesystem_type, b"ext3");
    }

    #[test]
    fn a_line_without_the_separator_is_skipped_rather_than_guessed_at() {
        assert!(parse(b"36 35 98:0 / /mnt rw ext3 /dev/root rw\n").is_empty());
        assert!(parse(b"\n\n").is_empty());
    }

    #[test]
    fn every_subvolume_of_the_scanned_btrfs_is_entered_and_nothing_else() {
        let rows = parse(DESKTOP);
        let plan = planned(&rows, b"/", 30);
        for subvolume in [49, 48, 50, 60, 61] {
            assert_eq!(
                plan.decision(subvolume),
                Some(&Decision::Enter),
                "mount {subvolume}"
            );
        }
        assert_eq!(
            plan.decision(156),
            Some(&Decision::OtherFilesystem(b"vfat".to_vec()))
        );
        assert_eq!(
            plan.decision(24),
            Some(&Decision::OtherFilesystem(b"proc".to_vec()))
        );
        assert_eq!(
            plan.decision(27),
            Some(&Decision::OtherFilesystem(b"tmpfs".to_vec()))
        );
        assert_eq!(
            plan.decision(267),
            Some(&Decision::OtherFilesystem(b"tmpfs".to_vec()))
        );
        assert_eq!(plan.decision(30), None);
    }

    #[test]
    fn a_scan_below_a_subvolume_mount_enters_only_what_is_below_it() {
        let rows = parse(DESKTOP);
        let plan = planned(&rows, b"/var", 30);
        assert_eq!(plan.decision(60), Some(&Decision::Enter));
        assert_eq!(plan.decision(61), Some(&Decision::Enter));
        assert_eq!(plan.decision(48), None, "/home is not below /var");
    }

    #[test]
    fn a_bind_mount_repeating_a_tree_the_scan_reaches_is_not_entered() {
        let mut table = DESKTOP.to_vec();
        table.extend_from_slice(
            b"70 30 0:28 /@home/me/data /srv/data rw - btrfs /dev/mapper/root rw\n\
              71 30 0:28 / /mnt/top rw - btrfs /dev/mapper/root rw,subvolid=5\n",
        );
        let rows = parse(&table);
        let plan = planned(&rows, b"/", 30);
        assert_eq!(plan.decision(48), Some(&Decision::Enter));
        assert_eq!(plan.decision(70), Some(&Decision::Repeats));
        assert_eq!(plan.decision(71), Some(&Decision::Contains));
    }

    #[test]
    fn a_mount_hiding_the_tree_it_shows_is_the_only_way_to_reach_it() {
        let nix = b"\
30 1 8:1 / / rw - ext4 /dev/sda1 rw
40 30 8:1 /nix/store /nix/store ro - ext4 /dev/sda1 rw
41 40 8:1 /nix/store /nix/store ro - ext4 /dev/sda1 rw
42 30 8:1 /nix/store /srv/store ro - ext4 /dev/sda1 rw
";
        let plan = planned(&parse(nix), b"/", 30);
        assert_eq!(plan.decision(40), None, "hidden by the mount stacked on it");
        assert_eq!(plan.decision(41), Some(&Decision::Enter));
        assert_eq!(plan.decision(42), Some(&Decision::Repeats));

        let top_level = b"\
30 1 0:28 / / rw - btrfs /dev/sda1 rw
31 30 0:28 /home /home rw - btrfs /dev/sda1 rw
32 30 0:28 /home /srv/home rw - btrfs /dev/sda1 rw
";
        let plan = planned(&parse(top_level), b"/", 30);
        assert_eq!(plan.decision(31), Some(&Decision::Enter));
        assert_eq!(plan.decision(32), Some(&Decision::Repeats));
    }

    #[test]
    fn a_bind_mount_of_a_tree_another_filesystem_hides_is_entered() {
        let table = b"\
30 1 8:1 / / rw - ext4 /dev/sda1 rw
31 30 8:1 /data /mnt/data rw - ext4 /dev/sda1 rw
32 30 0:50 / /data rw - tmpfs tmpfs rw
";
        let plan = planned(&parse(table), b"/", 30);
        assert_eq!(plan.decision(31), Some(&Decision::Enter));
    }

    #[test]
    fn a_small_bind_mount_with_a_recycled_id_never_displaces_the_tree_around_it() {
        let table = b"\
20 30 0:28 /@home/me/data /srv/data rw - btrfs /dev/sda1 rw
30 1 0:28 /@ / rw - btrfs /dev/sda1 rw
48 30 0:28 /@home /home rw - btrfs /dev/sda1 rw
";
        let plan = planned(&parse(table), b"/", 30);
        assert_eq!(plan.decision(48), Some(&Decision::Enter));
        assert_eq!(plan.decision(20), Some(&Decision::Repeats));
    }

    #[test]
    fn of_two_mounts_of_one_subvolume_the_first_is_counted() {
        let mut table = DESKTOP.to_vec();
        table.extend_from_slice(
            b"72 30 0:28 /@home /srv/home-again rw - btrfs /dev/mapper/root rw\n",
        );
        let rows = parse(&table);
        let plan = planned(&rows, b"/", 30);
        assert_eq!(plan.decision(48), Some(&Decision::Enter));
        assert_eq!(plan.decision(72), Some(&Decision::Repeats));
    }

    #[test]
    fn a_tree_from_outside_the_scan_root_is_entered_and_one_from_inside_is_not() {
        let table = b"\
1 0 0:5 / / rw - ext4 /dev/sda1 rw
10 1 0:90 / /t rw - tmpfs tmpfs rw
11 10 0:90 /other /t/root/inner rw - tmpfs tmpfs rw
12 10 0:90 /root/a /t/root/b rw - tmpfs tmpfs rw
";
        let rows = parse(table);
        let plan = planned(&rows, b"/t/root", 10);
        assert_eq!(plan.decision(11), Some(&Decision::Enter));
        assert_eq!(plan.decision(12), Some(&Decision::Repeats));
    }

    #[test]
    fn a_mount_showing_a_tree_below_another_root_is_not_entered_again() {
        let table = b"\
30 1 8:1 / / rw - ext4 /dev/sda1 rw
40 30 8:1 /home/data /www/data rw - ext4 /dev/sda1 rw
41 30 8:1 /srv /www/wide rw - ext4 /dev/sda1 rw
42 30 8:1 /home /home rw - ext4 /dev/sda1 rw
";
        let rows = parse(table);
        let alone = planned(&rows, b"/www", 30);
        assert_eq!(alone.decision(40), Some(&Decision::Enter));
        let both = plan_with(&rows, &[(b"/www", 30), (b"/home", 42)], false);
        assert_eq!(both.decision(40), Some(&Decision::Repeats));
        let inner = plan_with(&rows, &[(b"/www", 30), (b"/srv/x", 30)], false);
        assert_eq!(
            inner.decision(41),
            Some(&Decision::Enter),
            "the walk recognises the root inside it, so the rest is not left out"
        );
        let nested = plan_with(&rows, &[(b"/", 30), (b"/home", 42)], false);
        assert_eq!(
            nested.decision(42),
            planned(&rows, b"/", 30).decision(42),
            "a mount is never a repeat of itself"
        );
    }

    #[test]
    fn crossing_filesystems_enters_each_tree_of_each_filesystem_once() {
        let table = b"\
30 1 8:1 / / rw - ext4 /dev/sda1 rw
40 30 8:1 /one/x /one/y rw - ext4 /dev/sda1 rw
41 30 0:50 /@a /mnt/a rw - btrfs /dev/sdb1 rw
42 30 0:50 / /mnt/top rw - btrfs /dev/sdb1 rw
43 30 0:50 /@b /srv/b rw - btrfs /dev/sdb1 rw
44 41 0:60 / /mnt/a/usb rw - vfat /dev/sdc1 rw
45 30 0:70 / /net/one rw - nfs4 nas:/one rw
46 30 0:70 / /net/two rw - nfs4 nas:/two rw
";
        let rows = parse(table);
        let plan = plan_with(&rows, &[(b"/", 30)], true);
        assert_eq!(plan.decision(40), Some(&Decision::Repeats));
        assert_eq!(plan.decision(42), Some(&Decision::Enter));
        for repeated in [41, 43] {
            assert_eq!(plan.decision(repeated), Some(&Decision::Repeats));
        }
        for separate in [45, 46] {
            assert_eq!(plan.decision(separate), Some(&Decision::Enter));
        }
        assert_eq!(plan.unreached, [(44, b"/mnt/a/usb".to_vec())]);
    }

    #[test]
    fn an_unknown_root_mount_enters_nothing() {
        let rows = parse(DESKTOP);
        let plan = planned(&rows, b"/", 999);
        assert_eq!(plan.decision(48), None);
    }

    #[test]
    fn rebasing_keeps_whole_segments() {
        assert_eq!(rebase(b"/", b"/", b"/@").unwrap(), b"/@");
        assert_eq!(
            rebase(b"/home/me", b"/home", b"/@home").unwrap(),
            b"/@home/me"
        );
        assert_eq!(rebase(b"/home", b"/home", b"/@home").unwrap(), b"/@home");
        assert_eq!(rebase(b"/t/root", b"/t", b"/").unwrap(), b"/root");
        assert_eq!(rebase(b"/t", b"/t", b"/").unwrap(), b"/");
        assert!(rebase(b"/homer", b"/home", b"/@home").is_none());
    }
}
