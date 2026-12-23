use super::errors::{Error, Result};
use super::models::Bytes;

crate::string_enum!(Units {
    Iec => "iec",
    Si => "si",
});

pub fn allocated_bytes_from_blocks(blocks: u64) -> Bytes {
    blocks.saturating_mul(512)
}

pub fn decimal_bytes(value: Bytes) -> String {
    value.to_string()
}

pub fn parse_decimal_bytes(value: &str) -> Result<Bytes> {
    let canonical = value == "0"
        || !value.starts_with('0')
            && !value.is_empty()
            && value.bytes().all(|b| b.is_ascii_digit());
    canonical
        .then(|| value.parse().ok())
        .flatten()
        .ok_or_else(|| Error::Invalid("Expected a non-negative decimal byte count".into()))
}

pub fn used_percent_of_space(total: Bytes, free: Bytes, available: Bytes) -> f64 {
    let used = total.saturating_sub(free);
    percent(used, u128::from(used) + u128::from(available))
}

pub fn used_percent_of_inodes(total: u64, free: u64) -> f64 {
    percent(total.saturating_sub(free), total.into())
}

fn percent(used: u64, whole: u128) -> f64 {
    (u128::from(used) * 100)
        .checked_div(whole)
        .map_or(0.0, |value| value.min(100) as f64)
}

pub fn format_bytes(value: impl Into<i128>, units: Units) -> String {
    let value = value.into();
    let (base, names) = match units {
        Units::Iec => (1024, ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"]),
        Units::Si => (1000, ["B", "kB", "MB", "GB", "TB", "PB", "EB"]),
    };
    let sign = if value < 0 { "-" } else { "" };
    let mut magnitude = value.unsigned_abs();
    let (mut index, mut remainder) = (0, 0);
    while magnitude >= base && index < names.len() - 1 {
        remainder = magnitude % base;
        magnitude /= base;
        index += 1;
    }
    if index == 0 {
        return format!("{sign}{magnitude} B");
    }
    format!(
        "{sign}{magnitude}.{} {}",
        remainder * 10 / base,
        names[index]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocated_size_uses_512_byte_blocks() {
        assert_eq!(allocated_bytes_from_blocks(3), 1536);
        assert_eq!(allocated_bytes_from_blocks(0), 0);
        assert_eq!(allocated_bytes_from_blocks(u64::MAX), u64::MAX);
    }

    #[test]
    fn decimal_transport_is_exact_and_canonical() {
        assert_eq!(parse_decimal_bytes(&decimal_bytes(u64::MAX)), Ok(u64::MAX));
        assert_eq!(parse_decimal_bytes("0"), Ok(0));
        for invalid in [
            "-1",
            "+1",
            "01",
            "00",
            "1.0",
            "1e6",
            "",
            " 1 ",
            "18446744073709551616",
        ] {
            assert!(parse_decimal_bytes(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn sizes_are_truncated_and_never_read_larger() {
        for (value, units, text) in [
            (0, Units::Iec, "0 B"),
            (1023, Units::Iec, "1023 B"),
            (1024, Units::Iec, "1.0 KiB"),
            (2_147_000_000, Units::Iec, "1.9 GiB"),
            (1_000_000_000, Units::Si, "1.0 GB"),
            (1_000_000_000, Units::Iec, "953.6 MiB"),
            (i128::from(u64::MAX), Units::Iec, "15.9 EiB"),
            (-1536, Units::Iec, "-1.5 KiB"),
        ] {
            assert_eq!(format_bytes(value, units), text);
        }
        assert_eq!(format_bytes(1024u64, Units::Iec), "1.0 KiB");
    }

    #[test]
    fn used_share_leaves_reserved_blocks_out_and_rounds_down() {
        for (total, free, available, percent) in [
            (1000, 100, 50, 94.0),
            (100, 0, 0, 100.0),
            (0, 0, 0, 0.0),
            (100, 200, 100, 0.0),
            (u64::MAX, 0, u64::MAX, 50.0),
        ] {
            assert_eq!(used_percent_of_space(total, free, available), percent);
        }
        assert_eq!(used_percent_of_inodes(1000, 101), 89.0);
        assert_eq!(used_percent_of_inodes(0, 0), 0.0);
        assert_eq!(used_percent_of_inodes(10, 20), 0.0);
    }
}
