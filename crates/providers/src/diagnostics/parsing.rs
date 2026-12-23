use disktop_core::domain::models::Bytes;
use serde_json::Value;

pub use disktop_core::domain::tool_output::parse_journal_usage;

const PSEUDO_PREFIXES: [&str; 11] = [
    "/memfd:",
    "/dev/shm/",
    "/dev/zero",
    "/drm mm object",
    "/[",
    "anon_inode:",
    "/proc/",
    "/sys/",
    "/run/user/",
    "socket:",
    "pipe:",
];

pub fn is_filesystem_path(path: &str) -> bool {
    path.starts_with('/')
        && !PSEUDO_PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    pub command: String,
    pub process_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenDeletedFile {
    pub path: String,
    pub bytes: Option<Bytes>,
    pub holders: Vec<Holder>,
}

#[derive(Default)]
struct OpenRecord<'a> {
    device: Option<&'a str>,
    inode: Option<&'a str>,
    size: Option<Bytes>,
    links: Option<&'a str>,
}

pub fn parse_open_deleted(text: &str) -> Vec<OpenDeletedFile> {
    let mut files: Vec<(Option<(&str, &str)>, OpenDeletedFile)> = Vec::new();
    let mut command = "";
    let mut process_id = "";
    let mut record = OpenRecord::default();

    for line in text.split('\n') {
        let mut characters = line.chars();
        let kind = characters.next();
        let value = characters.as_str();
        match kind {
            Some('p') => {
                process_id = value;
                command = "";
            }
            Some('c') => command = value,
            Some('f') => record = OpenRecord::default(),
            Some('D') => record.device = Some(value),
            Some('i') => record.inode = Some(value),
            Some('s') => record.size = whole_digits(value),
            Some('k') => record.links = Some(value),
            Some('n') => {
                let OpenRecord {
                    device,
                    inode,
                    size,
                    links,
                } = std::mem::take(&mut record);
                let path = strip_deleted(value);
                if !matches!(links, None | Some("0")) || !is_filesystem_path(path) {
                    continue;
                }
                let holder = Holder {
                    command: command.into(),
                    process_id: process_id.into(),
                };
                let identity = device.zip(inode);
                match files
                    .iter_mut()
                    .find(|(known, _)| identity.is_some() && *known == identity)
                {
                    Some((_, file)) => {
                        file.bytes = file.bytes.max(size);
                        if !file.holders.contains(&holder) {
                            file.holders.push(holder);
                        }
                    }
                    None => files.push((
                        identity,
                        OpenDeletedFile {
                            path: path.into(),
                            bytes: size,
                            holders: vec![holder],
                        },
                    )),
                }
            }
            _ => {}
        }
    }
    files.into_iter().map(|(_, file)| file).collect()
}

fn strip_deleted(value: &str) -> &str {
    value
        .trim_end()
        .strip_suffix("(deleted)")
        .map_or(value, str::trim_end)
}

pub fn parse_smart_scan(text: &str) -> Vec<String> {
    parse_json(text)["devices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|device| Some(device["name"].as_str()?.into()))
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SmartHealth {
    pub passed: Option<bool>,
    pub model: Option<String>,
    pub reallocated_sectors: Option<u64>,
    pub power_on_hours: Option<u64>,
    pub percentage_used: Option<u64>,
}

pub fn parse_smart_health(text: &str) -> Option<SmartHealth> {
    let document = parse_json(text);
    let nvme = &document["nvme_smart_health_information_log"];
    let health = SmartHealth {
        passed: document["smart_status"]["passed"].as_bool(),
        model: document["model_name"].as_str().map(Into::into),
        reallocated_sectors: document["ata_smart_attributes"]["table"]
            .as_array()
            .and_then(|rows| rows.iter().rfind(|row| row["id"] == 5))
            .and_then(|row| whole_number(&row["raw"]["value"])),
        power_on_hours: whole_number(&nvme["power_on_hours"]),
        percentage_used: whole_number(&nvme["percentage_used"]),
    };
    (health != SmartHealth::default()).then_some(health)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SmartMessages {
    pub denied: bool,
    pub message: Option<String>,
}

pub fn parse_smart_messages(text: &str) -> SmartMessages {
    let document = parse_json(text);
    let messages: Vec<&str> = document["smartctl"]["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["string"].as_str())
        .collect();
    SmartMessages {
        denied: messages.iter().any(|message| {
            let message = message.to_ascii_lowercase();
            message.contains("permission denied") || message.contains("not permitted")
        }),
        message: messages.first().map(|message| (*message).into()),
    }
}

fn whole_number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| whole_digits(value.as_str()?))
}

fn whole_digits(text: &str) -> Option<u64> {
    text.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| text.parse().ok())
        .flatten()
}

fn parse_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn paths(lines: &[&str]) -> Vec<String> {
        parse_open_deleted(&lines.join("\n"))
            .into_iter()
            .map(|file| file.path)
            .collect()
    }

    #[test]
    fn lsof_field_format_keeps_spaces_and_the_first_file_of_every_process() {
        let files = parse_open_deleted(
            &[
                "p1842",
                "cjournald",
                "Lexample",
                "s1073741824",
                "k0",
                "n/var/log/journal/old.journal (deleted)",
                "s512",
                "k0",
                "n/tmp/scratch file with spaces (deleted)",
                "p9001",
                "cfirefox",
                "s8388608",
                "k0",
                "n/home/example/.cache/mozilla/entry",
                "",
            ]
            .join("\n"),
        );
        let seen: Vec<(&str, &str, &str, Option<u64>)> = files
            .iter()
            .map(|file| {
                (
                    file.path.as_str(),
                    file.holders[0].command.as_str(),
                    file.holders[0].process_id.as_str(),
                    file.bytes,
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                (
                    "/var/log/journal/old.journal",
                    "journald",
                    "1842",
                    Some(1_073_741_824)
                ),
                (
                    "/tmp/scratch file with spaces",
                    "journald",
                    "1842",
                    Some(512)
                ),
                (
                    "/home/example/.cache/mozilla/entry",
                    "firefox",
                    "9001",
                    Some(8_388_608)
                ),
            ]
        );
    }

    #[test]
    fn linked_files_and_memory_backed_names_are_not_deleted_files_on_a_disk() {
        assert!(
            paths(&[
                "p7",
                "cbash",
                "Ldj",
                "s100",
                "k2",
                "n/home/example/notes.txt"
            ])
            .is_empty()
        );
        assert_eq!(
            paths(&[
                "p700",
                "cniri",
                "s29360128",
                "k0",
                "n/memfd:awww-ipc (deleted)",
                "k0",
                "n/dev/shm/wayland.1 (deleted)",
                "k0",
                "n/[aio] (deleted)",
                "k0",
                "n/home/example/real.db (deleted)",
            ]),
            ["/home/example/real.db"]
        );
    }

    #[test]
    fn records_merge_by_device_and_inode_and_never_without_both() {
        let files = parse_open_deleted(
            &[
                "p1", "cnginx", "f3", "D0x1", "s100", "i7", "k0", "n/v/log", "f4", "D0x1", "s100",
                "i7", "k0", "n/v/log", "p2", "cnginx", "f3", "D0x1", "s100", "i7", "k0", "n/v/log",
                "f5", "D0x2", "s100", "i7", "k0", "n/v/log", "f6", "s5", "i7", "k0", "n/v/a", "f7",
                "s5", "i7", "k0", "n/v/a",
            ]
            .join("\n"),
        );
        let holders: Vec<usize> = files.iter().map(|file| file.holders.len()).collect();
        assert_eq!(holders, [2, 1, 1, 1]);
    }

    #[test]
    fn smart_documents_are_understood_for_both_drive_kinds() {
        let scan = json!({"devices": [
            {"name": "/dev/nvme0n1", "type": "nvme"},
            {"name": "/dev/sda"},
            {"type": "missing name"},
        ]});
        assert_eq!(
            parse_smart_scan(&scan.to_string()),
            ["/dev/nvme0n1", "/dev/sda"]
        );

        let nvme = json!({
            "model_name": "Example NVMe 1TB",
            "smart_status": {"passed": true},
            "nvme_smart_health_information_log": {"power_on_hours": 8123, "percentage_used": 4},
        });
        assert_eq!(
            parse_smart_health(&nvme.to_string()),
            Some(SmartHealth {
                passed: Some(true),
                model: Some("Example NVMe 1TB".into()),
                power_on_hours: Some(8123),
                percentage_used: Some(4),
                reallocated_sectors: None,
            })
        );

        let ata = json!({
            "smart_status": {"passed": false},
            "ata_smart_attributes": {"table": [
                {"id": 9, "raw": {"value": 41000}},
                {"id": 5, "raw": {"value": 128}},
            ]},
        });
        let ata = parse_smart_health(&ata.to_string()).unwrap();
        assert_eq!(
            (ata.passed, ata.reallocated_sectors),
            (Some(false), Some(128))
        );
    }

    #[test]
    fn every_parser_is_total_on_hostile_input() {
        let long = "x".repeat(5000);
        for text in [
            "",
            "\n\n",
            "{",
            "[",
            "[]",
            "{}",
            "null",
            "p",
            "n",
            "n (deleted)",
            "é",
            "\0\u{1}",
            "{\"smart_status\":",
            &long,
        ] {
            assert!(parse_open_deleted(text).is_empty());
            assert!(parse_smart_scan(text).is_empty());
            assert_eq!(parse_smart_health(text), None);
            assert_eq!(parse_smart_messages(text), SmartMessages::default());
            assert_eq!(parse_journal_usage(text), None);
        }
    }
}
