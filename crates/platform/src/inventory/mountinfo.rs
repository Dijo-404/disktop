use disktop_core::domain::models::Warning;
use disktop_core::domain::paths::{RawPath, sanitize_for_display};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountEntry {
    pub major: u32,
    pub minor: u32,
    pub root: RawPath,
    pub mount_point: RawPath,
    pub options: Vec<String>,
    pub filesystem_type: String,
    pub source: RawPath,
    pub super_options: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MountinfoResult {
    pub mounts: Vec<MountEntry>,
    pub warnings: Vec<Warning>,
}

pub fn parse_mountinfo(bytes: &[u8]) -> MountinfoResult {
    let mut result = MountinfoResult::default();
    let lines = bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty());
    for (index, line) in lines.enumerate() {
        let fields: Vec<&[u8]> = line
            .split(|byte| *byte == b' ')
            .filter(|field| !field.is_empty())
            .collect();
        let separator = fields.iter().position(|field| *field == b"-");
        let Some(separator) = separator.filter(|at| *at >= 6 && fields.len() - at >= 4) else {
            result.warnings.push(Warning::new(
                "mountinfo-malformed-line",
                format!(
                    "Line {} of /proc/self/mountinfo has no recognizable field layout and was skipped.",
                    index + 1
                ),
            ));
            continue;
        };
        match parse_fields(&fields, separator) {
            Some(entry) => result.mounts.push(entry),
            None => result.warnings.push(Warning::new(
                "mountinfo-unparsable-identity",
                format!(
                    "Line {} of /proc/self/mountinfo has an unreadable mount or device ID and was skipped.",
                    index + 1
                ),
            )),
        }
    }
    result
}

fn parse_fields(fields: &[&[u8]], separator: usize) -> Option<MountEntry> {
    for id in &fields[..2] {
        parse_decimal(std::str::from_utf8(id).ok()?)?;
    }
    let (major, minor) = parse_device_number(std::str::from_utf8(fields[2]).ok()?)?;
    Some(MountEntry {
        major,
        minor,
        root: RawPath::from_bytes(unescape_octal(fields[3])),
        mount_point: RawPath::from_bytes(unescape_octal(fields[4])),
        options: comma_list(fields[5]),
        filesystem_type: sanitize_for_display(&unescape_octal(fields[separator + 1])),
        source: RawPath::from_bytes(unescape_octal(fields[separator + 2])),
        super_options: comma_list(fields[separator + 3]),
    })
}

fn unescape_octal(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut index = 0;
    while index < field.len() {
        if let [b'\\', a @ b'0'..=b'7', b @ b'0'..=b'7', c @ b'0'..=b'7', ..] = field[index..] {
            out.push((a - b'0') << 6 | (b - b'0') << 3 | (c - b'0'));
            index += 4;
        } else {
            out.push(field[index]);
            index += 1;
        }
    }
    out
}

fn decode(field: &[u8]) -> String {
    String::from_utf8_lossy(field).into_owned()
}

fn comma_list(field: &[u8]) -> Vec<String> {
    decode(field).split(',').map(str::to_owned).collect()
}

pub(super) fn parse_decimal(text: &str) -> Option<u64> {
    let canonical = text == "0" || !text.starts_with('0');
    (canonical && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

pub(super) fn parse_device_number(text: &str) -> Option<(u32, u32)> {
    let (major, minor) = text.split_once(':')?;
    Some((
        parse_decimal(major)?.try_into().ok()?,
        parse_decimal(minor)?.try_into().ok()?,
    ))
}

pub fn filesystem_id_of(entry: &MountEntry) -> String {
    format!("fs-{}-{}", entry.major, entry.minor)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL_SAMPLE: &str =
        "25 30 0:23 / /proc rw,nosuid,nodev,noexec,relatime shared:5 - proc proc rw
30 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw,errors=remount-ro
48 30 259:2 /home /home rw,relatime shared:2 - ext4 /dev/nvme0n1p2 rw,errors=remount-ro
52 30 259:1 / /boot/efi rw,relatime shared:9 - vfat /dev/nvme0n1p1 ro,fmask=0077";

    fn one(line: &[u8]) -> MountEntry {
        let mut result = parse_mountinfo(line);
        assert_eq!((result.mounts.len(), result.warnings.len()), (1, 0));
        result.mounts.remove(0)
    }

    #[test]
    fn a_real_sample_yields_one_entry_per_mount_with_its_own_identity() {
        let MountinfoResult { mounts, warnings } = parse_mountinfo(REAL_SAMPLE.as_bytes());
        assert_eq!((mounts.len(), warnings.len()), (4, 0));
        let root = &mounts[1];
        assert_eq!(root.mount_point.display(), "/");
        assert_eq!(root.filesystem_type, "ext4");
        assert_eq!(root.source.display(), "/dev/nvme0n1p2");
        assert_eq!((root.major, root.minor), (259, 2));
        assert!(root.options.iter().any(|option| option == "relatime"));
        assert_eq!(filesystem_id_of(root), filesystem_id_of(&mounts[2]));
        assert_ne!(filesystem_id_of(root), filesystem_id_of(&mounts[3]));
    }

    #[test]
    fn mount_points_keep_their_exact_bytes() {
        for (escaped, bytes) in [
            (&b"/mnt/two\\040words"[..], &b"/mnt/two words"[..]),
            (b"/mnt/a\\012b\\011c\\134d", b"/mnt/a\nb\tc\\d"),
            (b"/mnt/\xff\xfe", b"/mnt/\xff\xfe"),
            (b"/mnt/lone\\9", b"/mnt/lone\\9"),
        ] {
            let line = [b"36 30 8:1 / ", escaped, b" rw - ext4 /dev/sda1 rw"].concat();
            let point = one(&line).mount_point;
            assert_eq!(point.bytes(), bytes);
            assert!(!point.display().chars().any(char::is_control));
        }
        assert_eq!(
            one(b"36 30 8:1 / /mnt/\xff rw - ext4 /dev/sda1 rw")
                .mount_point
                .utf8(),
            None
        );
    }

    #[test]
    fn optional_fields_do_not_shift_the_filesystem_type() {
        let mount = one(b"36 30 8:1 / /mnt rw shared:1 master:2 propagate_from:3 - btrfs /dev/sda1 rw,subvol=/data");
        assert_eq!(mount.filesystem_type, "btrfs");
        assert_eq!(mount.source.display(), "/dev/sda1");
        assert_eq!(mount.super_options, ["rw", "subvol=/data"]);
    }

    #[test]
    fn unreadable_lines_are_skipped_with_a_warning() {
        let result = parse_mountinfo(
            b"nonsense\n30 1 259:2 / / rw - ext4 /dev/sda rw\n030 1 1:1 / / rw - ext4 a rw\n30 1 1 / / rw - ext4 a rw\n",
        );
        assert_eq!(result.mounts.len(), 1);
        assert_eq!(
            result
                .warnings
                .iter()
                .map(|warning| warning.code.as_str())
                .collect::<Vec<_>>(),
            [
                "mountinfo-malformed-line",
                "mountinfo-unparsable-identity",
                "mountinfo-unparsable-identity"
            ]
        );
        assert_eq!(parse_mountinfo(b""), MountinfoResult::default());
    }
}
