use super::errors::{Error, Result};
use std::ffi::OsStr;
use std::fmt::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

#[derive(Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RawPath(Vec<u8>);

impl RawPath {
    pub fn from_bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Self(bytes.into())
    }

    pub fn from_utf8(text: &str) -> Self {
        Self(text.as_bytes().to_vec())
    }

    pub fn from_base64(text: &str) -> Result<Self> {
        decode_base64(text)
            .map(Self)
            .ok_or_else(|| Error::Invalid("Path bytes are not canonical base64".into()))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn base64(&self) -> String {
        encode_base64(&self.0)
    }

    pub fn display(&self) -> String {
        sanitize_for_display(&self.0)
    }

    pub fn utf8(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }

    pub fn as_path(&self) -> &Path {
        Path::new(OsStr::from_bytes(&self.0))
    }
}

impl fmt::Debug for RawPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "RawPath({})", self.display())
    }
}

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode_base64(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let at = |index: usize| u32::from(chunk.get(index).copied().unwrap_or(0));
        let word = at(0) << 16 | at(1) << 8 | at(2);
        for index in 0..4 {
            text.push(if index <= chunk.len() {
                char::from(BASE64_ALPHABET[(word >> (18 - 6 * index)) as usize & 63])
            } else {
                '='
            });
        }
    }
    text
}

pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let body = text.trim_end_matches('=');
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let (mut word, mut bits) = (0u32, 0);
    for byte in body.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        word = word << 6 | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((word >> bits) as u8);
        }
    }
    (encode_base64(&bytes) == text).then_some(bytes)
}

pub fn sanitize_text(value: &str) -> String {
    let mut display = String::with_capacity(value.len());
    for character in value.chars() {
        let code = u32::from(character);
        if code == 0x7f {
            display.push('\u{2421}');
        } else if code < 0x20 {
            display.extend(char::from_u32(0x2400 + code));
        } else if is_display_unsafe(code) {
            let _ = write!(display, "<U+{code:04X}>");
        } else {
            display.push(character);
        }
    }
    display
}

pub fn sanitize_for_display(bytes: &[u8]) -> String {
    sanitize_text(&String::from_utf8_lossy(bytes))
}

fn is_display_unsafe(code: u32) -> bool {
    matches!(code, 0x80..=0x9f | 0x061c | 0x200e..=0x200f | 0x2028..=0x202e | 0x2066..=0x2069)
}

pub fn is_absolute_normalized(bytes: &[u8]) -> bool {
    bytes == b"/"
        || bytes.first() == Some(&b'/')
            && path_segments(bytes)
                .iter()
                .all(|segment| !matches!(*segment, b"" | b"." | b".."))
}

pub fn path_segments(bytes: &[u8]) -> Vec<&[u8]> {
    match bytes.get(1..) {
        Some(rest) => rest.split(|byte| *byte == b'/').collect(),
        None => Vec::new(),
    }
}

pub fn is_within(parent: &[u8], child: &[u8]) -> bool {
    child
        .strip_prefix(parent)
        .is_some_and(|rest| rest.is_empty() || parent.ends_with(b"/") || rest.starts_with(b"/"))
}

pub fn scan_reaches(
    roots: &[RawPath],
    excludes: &[RawPath],
    skipped_mounts: &[RawPath],
    target: &RawPath,
) -> bool {
    let covers = |parent: &RawPath, child: &RawPath| is_within(parent.bytes(), child.bytes());
    roots.iter().any(|root| covers(root, target))
        && !excludes.iter().any(|exclude| covers(exclude, target))
        && !skipped_mounts
            .iter()
            .any(|mount| covers(mount, target) && !roots.iter().any(|root| covers(mount, root)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(values: &[&str]) -> Vec<RawPath> {
        values
            .iter()
            .map(|value| RawPath::from_utf8(value))
            .collect()
    }

    #[test]
    fn a_raw_path_keeps_its_bytes_through_base64() {
        let path = RawPath::from_bytes(b"/home/\xff\xfe");
        assert_eq!(path.bytes(), b"/home/\xff\xfe");
        assert_eq!(path.utf8(), None);
        assert_eq!(path.base64(), "L2hvbWUv//4=");
        assert_eq!(RawPath::from_base64(&path.base64()).unwrap(), path);
        assert_eq!(path.as_path().as_os_str().as_bytes(), path.bytes());
    }

    #[test]
    fn base64_is_canonical_only() {
        for (bytes, text) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
        ] {
            assert_eq!(encode_base64(bytes), text);
            assert_eq!(decode_base64(text).as_deref(), Some(bytes));
        }
        for text in ["Zg", "Zg=", "Zh==", "Zm9v=", "Z", "Zm 9v", "Zm9-", "===="] {
            assert_eq!(
                RawPath::from_base64(text),
                Err(Error::Invalid("Path bytes are not canonical base64".into())),
                "{text}"
            );
        }
    }

    #[test]
    fn legitimate_text_is_left_intact() {
        for name in [
            "/home/example/résumé 📄.pdf",
            "/home/example/famille \u{1F468}\u{200d}\u{1F469}\u{200d}\u{1F467}.txt",
        ] {
            let path = RawPath::from_utf8(name);
            assert_eq!(path.utf8(), Some(name));
            assert_eq!(path.display(), name);
            assert_eq!(path.bytes(), name.as_bytes());
        }
    }

    #[test]
    fn display_text_neutralizes_everything_that_commands_a_terminal() {
        for (bytes, display) in [
            (&b"/\x1b[2Kfake\nsecond"[..], "/␛[2Kfake␊second"),
            (b"/\x00\x7f", "/␀␡"),
            (b"/\xff", "/\u{fffd}"),
            ("/\u{9b}2K".as_bytes(), "/<U+009B>2K"),
            ("/\u{202e}gnp.exe".as_bytes(), "/<U+202E>gnp.exe"),
            (
                "/\u{2066}spoof\u{2069}".as_bytes(),
                "/<U+2066>spoof<U+2069>",
            ),
            ("/a\u{2028}b".as_bytes(), "/a<U+2028>b"),
            ("/a\u{200f}b".as_bytes(), "/a<U+200F>b"),
            ("/a\u{61c}b".as_bytes(), "/a<U+061C>b"),
        ] {
            assert_eq!(RawPath::from_bytes(bytes).display(), display);
        }
    }

    #[test]
    fn only_absolute_normalized_paths_are_targets() {
        for good in ["/", "/home", "/home/example/.cache", "/home/..x", "/..."] {
            assert!(is_absolute_normalized(good.as_bytes()), "{good}");
        }
        for bad in [
            "",
            "home",
            "/home/",
            "/home//example",
            "/home/./x",
            "/home/../etc",
            "/..",
            "//",
        ] {
            assert!(!is_absolute_normalized(bad.as_bytes()), "{bad}");
        }
    }

    #[test]
    fn containment_compares_whole_segments() {
        for (parent, child, within) in [
            ("/home/example", "/home/example/.cache", true),
            ("/home/example", "/home/example", true),
            ("/home/example", "/home/example-backup", false),
            ("/", "/etc", true),
            ("/home/example/.cache", "/home/example", false),
        ] {
            assert_eq!(
                is_within(parent.as_bytes(), child.as_bytes()),
                within,
                "{parent} {child}"
            );
        }
    }

    #[test]
    fn a_scan_reaches_only_what_it_walked() {
        for (roots, excludes, mounts, target, reached) in [
            (&["/"][..], &[][..], &[][..], "/home/me", true),
            (&["/"], &[], &["/home"], "/home/me", false),
            (&["/", "/home"], &[], &["/home"], "/home/me", true),
            (&["/home/me"], &[], &["/home"], "/home/me/a", true),
            (&["/srv"], &[], &[], "/home/me", false),
            (
                &["/home"],
                &["/home/me/.cache"],
                &[],
                "/home/me/.cache/pip",
                false,
            ),
            (&["/home"], &["/home/me/.cache"], &[], "/home/me", true),
        ] {
            assert_eq!(
                scan_reaches(
                    &paths(roots),
                    &paths(excludes),
                    &paths(mounts),
                    &RawPath::from_utf8(target)
                ),
                reached,
                "{roots:?} {excludes:?} {mounts:?} {target}"
            );
        }
    }

    #[test]
    fn an_excluded_root_was_never_reached() {
        let usb = "/run/media/me/USB";
        for exclude in ["/run", usb] {
            assert!(!scan_reaches(
                &paths(&[usb]),
                &paths(&[exclude]),
                &[],
                &RawPath::from_utf8(usb)
            ));
        }
    }
}
