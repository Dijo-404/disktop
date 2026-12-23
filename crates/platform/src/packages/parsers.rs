use disktop_core::domain::models::Bytes;
use disktop_core::ports::packages::InstalledPackage;
use serde_json::Value;

fn package(name: &str, version: Option<&str>, reported_bytes: Option<Bytes>) -> InstalledPackage {
    InstalledPackage {
        name: name.into(),
        version: version.map(Into::into),
        reported_bytes,
    }
}

pub fn parse_dpkg(text: &str) -> Vec<InstalledPackage> {
    lines(text)
        .filter_map(|line| {
            let mut columns = line.split('\t');
            let (name, size, status) = (columns.next()?, columns.next()?, columns.next()?);
            let bytes = whole_number(size).map(|kibibytes| kibibytes.saturating_mul(1024));
            (!name.is_empty() && status.starts_with("install ok"))
                .then(|| package(name, None, bytes))
        })
        .collect()
}

pub fn parse_rpm(text: &str) -> Vec<InstalledPackage> {
    lines(text)
        .filter_map(|line| {
            let mut columns = line.split('\t');
            let name = columns.next().filter(|name| !name.is_empty())?;
            Some(package(name, None, columns.next().and_then(whole_number)))
        })
        .collect()
}

pub fn parse_pacman(text: &str) -> Vec<InstalledPackage> {
    let mut packages: Vec<InstalledPackage> = Vec::new();
    let mut open = false;
    for line in text.split('\n') {
        if line.trim().is_empty() {
            open = false;
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let current = packages.last_mut().filter(|_| open);
        match (key.trim(), current) {
            ("Name", _) if !value.is_empty() => {
                packages.push(package(value, None, None));
                open = true;
            }
            ("Version", Some(current)) => current.version = Some(value.into()),
            ("Installed Size", Some(current)) => current.reported_bytes = human_size(value),
            _ => {}
        }
    }
    packages
}

pub fn parse_snap(text: &str) -> Vec<InstalledPackage> {
    lines(text)
        .skip(1)
        .filter_map(|line| {
            let mut columns = line.split_whitespace();
            Some(package(columns.next()?, Some(columns.next()?), None))
        })
        .collect()
}

pub fn parse_flatpak(text: &str) -> Vec<InstalledPackage> {
    lines(text)
        .filter_map(|line| {
            let mut columns = line.split('\t');
            let (name, size) = (columns.next()?, columns.next()?);
            (!name.is_empty()).then(|| package(name, None, human_size(size)))
        })
        .collect()
}

pub fn parse_npm_global(text: &str) -> Vec<InstalledPackage> {
    let document: Value = serde_json::from_str(text).unwrap_or_default();
    document["dependencies"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, value)| package(name, value["version"].as_str(), None))
        .collect()
}

pub fn parse_pip(text: &str) -> Vec<InstalledPackage> {
    let document: Value = serde_json::from_str(text).unwrap_or_default();
    document
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            Some(package(
                entry["name"].as_str()?,
                entry["version"].as_str(),
                None,
            ))
        })
        .collect()
}

pub fn lists_nothing(text: &str) -> bool {
    match serde_json::from_str(text) {
        Ok(Value::Array(packages)) => packages.is_empty(),
        Ok(Value::Object(document)) => match document.get("dependencies") {
            Some(packages) => packages
                .as_object()
                .is_some_and(|packages| packages.is_empty()),
            None => !document.contains_key("error"),
        },
        _ => false,
    }
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n').filter(|line| !line.trim().is_empty())
}

fn whole_number(value: &str) -> Option<Bytes> {
    let digits = value.trim();
    digits
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| digits.parse().ok())
        .flatten()
}

fn human_size(value: &str) -> Option<Bytes> {
    let value = value.trim();
    let split = value
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | ',')))
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(split);
    let (whole, fraction) = number.split_once(['.', ',']).unwrap_or((number, "0"));
    let all_digits =
        |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !all_digits(whole) || !all_digits(fraction) {
        return None;
    }
    let unit = unit.trim_start().to_ascii_uppercase();
    let unit = unit.strip_suffix('B').unwrap_or(&unit);
    let (prefix, base) = match unit.strip_suffix('I') {
        Some(prefix) => (prefix, 1024f64),
        None => (unit, 1000f64),
    };
    let exponent = match prefix {
        "" => 0,
        "K" => 1,
        "M" => 2,
        "G" => 3,
        "T" => 4,
        "P" => 5,
        _ => return None,
    };
    let amount: f64 = format!("{whole}.{fraction}").parse().ok()?;
    amount
        .is_finite()
        .then(|| (amount * base.powi(exponent)).round() as Bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DPKG: &str = "bash\t1800\tinstall ok installed\nlinux-image-6.8.0-45-generic\t392144\tinstall ok installed\nremoved-but-configured\t120\tdeinstall ok config-files\nweird\tnot-a-number\tinstall ok installed\n";
    const PACMAN: &str = "Name            : bash\nVersion         : 5.2.037-1\nInstalled Size  : 8.52 MiB\n\nName            : linux\nInstalled Size  : 142.04 MiB\n\nName            : nosize\nVersion         : 1.0\n";
    const SNAP: &str = "Name               Version      Rev    Tracking       Publisher   Notes\ncore22             20240823     1612   latest/stable  canonical✓  base\nfirefox            130.0-2      4793   latest/stable  mozilla✓    -\n";

    #[test]
    fn each_manager_is_read_in_its_own_units() {
        let sized = |name, bytes| package(name, None, bytes);
        for (packages, expected) in [
            (
                parse_dpkg(DPKG),
                vec![
                    sized("bash", Some(1800 * 1024)),
                    sized("linux-image-6.8.0-45-generic", Some(392_144 * 1024)),
                    sized("weird", None),
                ],
            ),
            (
                parse_rpm("bash\t1680000\nkernel\t401408000\nbroken\t\n"),
                vec![
                    sized("bash", Some(1_680_000)),
                    sized("kernel", Some(401_408_000)),
                    sized("broken", None),
                ],
            ),
            (
                parse_pacman(PACMAN),
                vec![
                    package("bash", Some("5.2.037-1"), Some(8_933_868)),
                    sized("linux", Some(148_939_735)),
                    package("nosize", Some("1.0"), None),
                ],
            ),
            (
                parse_snap(SNAP),
                vec![
                    package("core22", Some("20240823"), None),
                    package("firefox", Some("130.0-2"), None),
                ],
            ),
            (
                parse_flatpak(
                    "org.gnome.Boxes\t1.2 GB\tflathub\norg.freedesktop.Platform\t612.4\u{a0}MB\tflathub\nbroken-line\n",
                ),
                vec![
                    sized("org.gnome.Boxes", Some(1_200_000_000)),
                    sized("org.freedesktop.Platform", Some(612_400_000)),
                ],
            ),
            (
                parse_npm_global(
                    r#"{"dependencies":{"typescript":{"version":"6.0.3"},"eslint":{}}}"#,
                ),
                vec![
                    package("typescript", Some("6.0.3"), None),
                    sized("eslint", None),
                ],
            ),
            (
                parse_pip(
                    r#"[{"name":"requests","version":"2.32.3"},{"name":7},{"name":"numpy"}]"#,
                ),
                vec![
                    package("requests", Some("2.32.3"), None),
                    sized("numpy", None),
                ],
            ),
        ] {
            assert_eq!(packages, expected);
        }
    }

    #[test]
    fn an_empty_answer_is_told_from_one_that_cannot_be_read() {
        for (text, nothing) in [
            (r#"{"name": "lib"}"#, true),
            ("{}", true),
            (r#"{"dependencies":{}}"#, true),
            ("[]\n", true),
            (r#"{"dependencies":null}"#, false),
            (r#"{"error":{"code":"EACCES"}}"#, false),
            (r#"[{"title":"requests"}]"#, false),
            ("null", false),
            ("no packages", false),
        ] {
            assert_eq!(lists_nothing(text), nothing, "{text}");
        }
    }

    #[test]
    fn printed_sizes_are_whole_or_absent() {
        let huge = format!("{} GB", "9".repeat(320));
        for (text, expected) in [
            ("12", Some(12)),
            ("1,5 kB", Some(1500)),
            ("2 KiB", Some(2048)),
            ("3i", Some(3)),
            ("1. MB", None),
            ("1.2.3 MB", None),
            ("5 apples", None),
            ("", None),
            (&huge, None),
        ] {
            assert_eq!(human_size(text), expected, "{text}");
        }
        assert_eq!(
            parse_flatpak(&format!("org.example.Huge\t{huge}\tflathub\n")),
            [package("org.example.Huge", None, None)]
        );
    }

    #[test]
    fn every_parser_is_total_on_hostile_input() {
        let long = "x".repeat(10_000);
        for parse in [
            parse_dpkg,
            parse_rpm,
            parse_pacman,
            parse_snap,
            parse_flatpak,
            parse_npm_global,
            parse_pip,
        ] {
            for input in [
                "",
                "\n\n\n",
                "{",
                "[",
                "null",
                r#"{"dependencies":null}"#,
                "Name            :",
                "a\tb",
                "\t\t\t",
                &long,
                "name\t1\textra\tcolumn\tinstall ok installed",
            ] {
                assert!(parse(input).iter().all(|entry| !entry.name.contains('\t')));
            }
        }
        assert_eq!(parse_dpkg("na\tme\t1800\tinstall ok installed\n"), []);
    }
}
