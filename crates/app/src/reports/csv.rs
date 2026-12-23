use disktop_core::domain::models::{EntryKind, IndexedEntry, RawPath, Warning};
use disktop_core::domain::paths::sanitize_text;

use super::usage::{filesystem_usage, instant_from_nanoseconds};
use crate::dashboard::InventoryView;
use crate::report::{FindingsSection, Report, ScanSection, Section};

pub const CSV_COLUMNS: [&str; 20] = [
    "section",
    "id",
    "kind",
    "path_display",
    "path_bytes_base64",
    "allocated_bytes",
    "apparent_bytes",
    "shared_bytes",
    "size_bytes",
    "size_basis",
    "total_bytes",
    "free_bytes",
    "available_bytes",
    "used_percent",
    "inodes_used_percent",
    "threshold_percent",
    "entries",
    "modified_at",
    "status",
    "detail",
];

#[derive(Default)]
struct Row {
    section: &'static str,
    id: String,
    kind: String,
    path_display: String,
    path_bytes_base64: String,
    allocated_bytes: String,
    apparent_bytes: String,
    shared_bytes: String,
    size_bytes: String,
    size_basis: String,
    total_bytes: String,
    free_bytes: String,
    available_bytes: String,
    used_percent: String,
    inodes_used_percent: String,
    threshold_percent: String,
    entries: String,
    modified_at: String,
    status: String,
    detail: String,
}

impl Row {
    fn new(section: &'static str, id: &str) -> Self {
        Self {
            section,
            id: id.into(),
            ..Self::default()
        }
    }

    fn at(section: &'static str, id: &str, path: Option<&RawPath>) -> Self {
        Self {
            path_display: path.map(RawPath::display).unwrap_or_default(),
            path_bytes_base64: path.map(RawPath::base64).unwrap_or_default(),
            ..Self::new(section, id)
        }
    }

    fn cells(&self) -> [&str; CSV_COLUMNS.len()] {
        [
            self.section,
            &self.id,
            &self.kind,
            &self.path_display,
            &self.path_bytes_base64,
            &self.allocated_bytes,
            &self.apparent_bytes,
            &self.shared_bytes,
            &self.size_bytes,
            &self.size_basis,
            &self.total_bytes,
            &self.free_bytes,
            &self.available_bytes,
            &self.used_percent,
            &self.inodes_used_percent,
            &self.threshold_percent,
            &self.entries,
            &self.modified_at,
            &self.status,
            &self.detail,
        ]
    }
}

pub fn csv_cell(value: &str) -> String {
    let mut cell = sanitize_text(value);
    if cell.starts_with(['=', '+', '-', '@', '\'']) {
        cell.insert(0, '\'');
    }
    if cell.contains([',', '"']) {
        cell = format!("\"{}\"", cell.replace('"', "\"\""));
    }
    cell
}

pub fn render_csv_report(report: &Report) -> String {
    let mut rows = vec![
        Row {
            detail: "1".into(),
            ..Row::new("report", "schema-version")
        },
        Row {
            detail: report.generated_at.to_iso(),
            ..Row::new("report", "generated-at")
        },
        Row {
            detail: format!("disktop {}", report.version),
            ..Row::new("report", "generator")
        },
        Row {
            status: state(report.complete),
            ..Row::new("report", "status")
        },
        Row {
            kind: "section".into(),
            status: state(report.capacity.complete),
            ..Row::new("report", "capacity")
        },
        section_row("scan", &report.scan, |scan| scan.complete),
        section_row("findings", &report.findings, |findings| findings.complete),
    ];
    capacity_rows(&report.capacity, &mut rows);
    if let Section::Included(scan) = &report.scan {
        scan_rows(scan, &mut rows);
    }
    if let Section::Included(findings) = &report.findings {
        findings_rows(findings, &mut rows);
    }

    let mut text = CSV_COLUMNS.join(",") + "\r\n";
    for row in &rows {
        text += &row.cells().map(csv_cell).join(",");
        text += "\r\n";
    }
    text
}

fn state(complete: bool) -> String {
    if complete { "complete" } else { "incomplete" }.into()
}

fn section_row<T>(id: &str, section: &Section<T>, complete: fn(&T) -> bool) -> Row {
    let (status, detail) = match section {
        Section::Included(included) => (state(complete(included)), String::new()),
        Section::Omitted { reason } => ("omitted".into(), reason.clone()),
    };
    Row {
        kind: "section".into(),
        status,
        detail,
        ..Row::new("report", id)
    }
}

fn warning_rows<'a>(kind: &'a str, warnings: &'a [Warning]) -> impl Iterator<Item = Row> + 'a {
    warnings.iter().map(move |warning| Row {
        kind: kind.into(),
        detail: warning.message.clone(),
        ..Row::at("warning", &warning.code, warning.path.as_ref())
    })
}

fn details<const N: usize>(parts: [Option<String>; N]) -> String {
    parts.into_iter().flatten().collect::<Vec<_>>().join("; ")
}

fn labelled(name: &str, value: Option<&String>) -> Option<String> {
    value.map(|value| format!("{name} {value}"))
}

fn capacity_rows(capacity: &InventoryView, rows: &mut Vec<Row>) {
    rows.push(Row {
        status: capacity.capability.status.as_str().into(),
        detail: capacity.capability.explanation.clone(),
        ..Row::new("capability", "capacity")
    });
    for filesystem in &capacity.filesystems {
        let usage = filesystem_usage(filesystem);
        rows.push(Row {
            kind: filesystem.r#type.clone(),
            total_bytes: filesystem.total_bytes.to_string(),
            free_bytes: filesystem.free_bytes.to_string(),
            available_bytes: filesystem.available_bytes.to_string(),
            used_percent: usage.used_percent.to_string(),
            inodes_used_percent: usage
                .inodes_used_percent
                .map(|percent| percent.to_string())
                .unwrap_or_default(),
            status: match filesystem.read_only {
                Some(true) => "read-only".into(),
                Some(false) => "read-write".into(),
                None => String::new(),
            },
            detail: details([
                Some(format!("source {}", filesystem.source)),
                labelled("device", filesystem.device_id.as_ref()),
                filesystem.network.then(|| "network".into()),
                filesystem.removable.then(|| "removable".into()),
            ]),
            ..Row::at("filesystem", &filesystem.id, filesystem.mounts.first())
        });
        rows.extend(
            filesystem
                .mounts
                .iter()
                .skip(1)
                .map(|mount| Row::at("mount", &filesystem.id, Some(mount))),
        );
    }
    for device in &capacity.devices {
        rows.push(Row {
            kind: device.kind.as_str().into(),
            total_bytes: device.size_bytes.to_string(),
            entries: device.partitions.len().to_string(),
            detail: details([
                Some(format!("name {}", device.name)),
                labelled("model", device.model.as_ref()),
                labelled("transport", device.transport.as_ref()),
                device.removable.then(|| "removable".into()),
                (!device.partitions.is_empty())
                    .then(|| format!("partitions {}", device.partitions.join(" "))),
            ]),
            ..Row::new("device", &device.id)
        });
    }
    for volume in &capacity.unmounted {
        rows.push(Row {
            kind: volume.filesystem_type.clone(),
            path_display: volume.device_path.clone(),
            total_bytes: volume.size_bytes.to_string(),
            status: volume.state.as_str().into(),
            detail: details([
                Some(format!("device {}", volume.device_id)),
                labelled("label", volume.label.as_ref()),
                Some("usage unknown until mounted".into()),
            ]),
            ..Row::new("unmounted", &volume.id)
        });
    }
    for volume in &capacity.volumes {
        let mounts: Vec<_> = volume
            .mounts
            .iter()
            .map(|mount| format!("mount {}", mount.display()))
            .collect();
        rows.push(Row {
            kind: volume
                .filesystem_type
                .as_deref()
                .unwrap_or("unknown")
                .into(),
            path_display: volume.device_path.clone(),
            total_bytes: volume.size_bytes.to_string(),
            status: volume.state.as_str().into(),
            detail: details([
                Some(format!("devices {}", volume.device_ids.join(" "))),
                Some(format!("type {}", volume.r#type)),
                (!mounts.is_empty()).then(|| mounts.join("; ")),
                labelled("label", volume.label.as_ref()),
            ]),
            ..Row::new("volume", &volume.id)
        });
    }
    for alert in &capacity.alerts {
        rows.push(Row {
            kind: alert.kind.as_str().into(),
            used_percent: alert.used_percent.to_string(),
            threshold_percent: alert.threshold_percent.to_string(),
            detail: alert.message.clone(),
            ..Row::new("alert", &alert.filesystem_id)
        });
    }
    rows.extend(warning_rows("capacity", &capacity.warnings));
}

fn entry_row(section: &'static str, entry: &IndexedEntry) -> Row {
    let unentered = entry.kind == EntryKind::Directory && entry.child_entries.is_none();
    let bytes = |bytes: u64| {
        if unentered {
            String::new()
        } else {
            bytes.to_string()
        }
    };
    let status = if entry.shared {
        "shared-hardlink"
    } else if entry.broken == Some(true) {
        "broken-symlink"
    } else if unentered {
        "not-entered"
    } else {
        ""
    };
    Row {
        kind: entry.kind.as_str().into(),
        allocated_bytes: bytes(entry.allocated_bytes),
        apparent_bytes: bytes(entry.apparent_bytes),
        entries: entry
            .child_entries
            .map(|entries| entries.to_string())
            .unwrap_or_default(),
        modified_at: instant_from_nanoseconds(entry.modified_nanoseconds).unwrap_or_default(),
        status: status.into(),
        ..Row::at(section, &entry.id, Some(&entry.path))
    }
}

fn scan_rows(scan: &ScanSection, rows: &mut Vec<Row>) {
    let snapshot = &scan.snapshot;
    let completeness = &snapshot.completeness;
    rows.push(Row {
        kind: snapshot.scope.accounting.as_str().into(),
        allocated_bytes: snapshot.totals.allocated_bytes.to_string(),
        apparent_bytes: snapshot.totals.apparent_bytes.to_string(),
        shared_bytes: snapshot.totals.shared_bytes.to_string(),
        entries: completeness.scanned_entries.to_string(),
        modified_at: snapshot.scanned_at.clone(),
        status: state(scan.complete),
        detail: format!(
            "snapshot {}; {} unreadable director{}; totals cover the whole scan, entries cover the path",
            snapshot.id,
            completeness.inaccessible_directories,
            if completeness.inaccessible_directories == 1 {
                "y"
            } else {
                "ies"
            }
        ),
        ..Row::at("scan", &snapshot.scan_id, Some(&scan.subject))
    });
    for (section, paths) in [
        ("scan-root", &snapshot.scope.roots),
        ("excluded-mount", &completeness.excluded_mounts),
    ] {
        rows.extend(
            paths
                .iter()
                .map(|path| Row::at(section, &snapshot.scan_id, Some(path))),
        );
    }
    for (section, ranked) in [
        ("child", &scan.children),
        ("largest-file", &scan.largest_files),
        ("entry", &scan.largest),
    ] {
        rows.extend(
            ranked
                .iter()
                .flat_map(|ranked| &ranked.entries)
                .map(|entry| entry_row(section, entry)),
        );
    }
    if let Some(largest) = scan.largest.as_ref().filter(|largest| largest.more) {
        rows.push(Row {
            entries: largest.limit.to_string(),
            detail: format!(
                "Only the {} largest entries are listed; more exist under the path.",
                largest.limit
            ),
            ..Row::new("entry-limit", &snapshot.scan_id)
        });
    }
    for total in scan.type_totals.iter().flatten() {
        rows.push(Row {
            kind: "extension".into(),
            allocated_bytes: total.allocated_bytes.to_string(),
            apparent_bytes: total.apparent_bytes.to_string(),
            entries: total.entries.to_string(),
            detail: if total.extension.is_empty() {
                "files with no extension".into()
            } else {
                String::new()
            },
            ..Row::new("type-total", &total.extension)
        });
    }
    rows.extend(warning_rows("scan", &scan.warnings));
}

fn findings_rows(findings: &FindingsSection, rows: &mut Vec<Row>) {
    let summary = &findings.summary;
    rows.push(Row {
        status: summary.capability.status.as_str().into(),
        detail: summary.capability.explanation.clone(),
        ..Row::new("capability", "findings")
    });
    for finding in &summary.findings {
        let actions: Vec<_> = finding
            .available_action_ids
            .iter()
            .map(|action| action.as_str())
            .collect();
        rows.push(Row {
            kind: finding.category.as_str().into(),
            size_bytes: finding
                .size
                .bytes
                .map(|bytes| bytes.to_string())
                .unwrap_or_default(),
            size_basis: finding.size.basis.as_str().into(),
            entries: finding.paths.len().to_string(),
            status: finding.capability.status.as_str().into(),
            detail: details([
                Some(finding.title.clone()),
                Some(format!("confidence {}", finding.confidence.as_str())),
                finding.active.then(|| "in use".into()),
                labelled("runs", finding.manager_scope.as_ref()),
                Some(if actions.is_empty() {
                    "actions none".into()
                } else {
                    format!("actions {}", actions.join(" "))
                }),
            ]),
            ..Row::new("finding", &finding.id)
        });
        rows.extend(
            finding
                .paths
                .iter()
                .map(|path| Row::at("finding-path", &finding.id, Some(path))),
        );
    }
    for provider in &summary.providers {
        rows.push(Row {
            kind: if provider.ran { "ran" } else { "did-not-run" }.into(),
            entries: provider.findings.to_string(),
            status: provider.capability.status.as_str().into(),
            detail: format!(
                "{}; {}",
                state(provider.complete),
                provider.capability.explanation
            ),
            ..Row::new("provider", &provider.provider_id)
        });
    }
    for total in &summary.category_totals {
        rows.push(Row {
            size_bytes: total.bytes.to_string(),
            entries: total.findings.to_string(),
            detail: format!(
                "{} unmeasured; {} inside another finding, counted once",
                total.unmeasured, total.nested
            ),
            ..Row::new("category-total", total.category.as_str())
        });
    }
    rows.extend(warning_rows("findings", &findings.warnings));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::fixture::{
        BEYOND_DOUBLE, HOSTILE_EXTENSIONS, entry, hostile_paths, hostile_report, scan_of,
    };
    use std::collections::BTreeMap;

    type Record = BTreeMap<&'static str, String>;

    fn records(text: &str) -> Vec<Vec<String>> {
        let body = text
            .strip_suffix("\r\n")
            .expect("the last record ends in CRLF");
        body.split("\r\n")
            .map(|line| {
                assert!(!line.contains(['\r', '\n']), "a bare line break: {line:?}");
                let (mut cells, mut quoted) = (vec![String::new()], false);
                let mut characters = line.chars().peekable();
                while let Some(character) = characters.next() {
                    let cell = cells.last_mut().unwrap();
                    match character {
                        '"' if quoted && characters.next_if_eq(&'"').is_some() => cell.push('"'),
                        '"' => {
                            assert!(
                                quoted || cell.is_empty(),
                                "a quote inside a field: {line:?}"
                            );
                            quoted = !quoted;
                        }
                        ',' if !quoted => cells.push(String::new()),
                        _ => cell.push(character),
                    }
                }
                assert!(!quoted, "a field never closed: {line:?}");
                assert_eq!(cells.len(), CSV_COLUMNS.len(), "{cells:?}");
                cells
            })
            .collect()
    }

    fn rows(report: &Report) -> Vec<Record> {
        let mut records = records(&render_csv_report(report)).into_iter();
        assert_eq!(records.next().unwrap(), CSV_COLUMNS);
        records
            .map(|cells| CSV_COLUMNS.into_iter().zip(cells).collect())
            .collect()
    }

    fn find<'a>(rows: &'a [Record], section: &str, id: &str) -> &'a Record {
        rows.iter()
            .find(|row| row["section"] == section && row["id"] == id)
            .unwrap_or_else(|| panic!("no {section} row {id}"))
    }

    #[test]
    fn a_cell_a_spreadsheet_would_evaluate_is_text_and_quoted_only_when_needed() {
        for (value, cell) in [
            ("=cmd|' /C calc'!A0", "'=cmd|' /C calc'!A0"),
            ("+1+1", "'+1+1"),
            ("-2+3", "'-2+3"),
            ("@SUM(A1)", "'@SUM(A1)"),
            ("\t=1", "␉=1"),
            ("\r=1", "␍=1"),
            ("'=1", "''=1"),
            ("'plain", "''plain"),
            ("/home/example/=x", "/home/example/=x"),
            ("9007199254740993", "9007199254740993"),
            ("", ""),
            ("plain", "plain"),
            ("a,b", "\"a,b\""),
            ("say \"hi\"", "\"say \"\"hi\"\"\""),
            ("=a,\"b\"", "\"'=a,\"\"b\"\"\""),
            ("one\ntwo", "one␊two"),
        ] {
            assert_eq!(csv_cell(value), cell);
        }
    }

    #[test]
    fn no_cell_starts_a_formula_or_carries_a_control_character() {
        let report = hostile_report();
        for cell in records(&render_csv_report(&report)).iter().flatten() {
            assert!(!cell.starts_with(['=', '+', '-', '@']), "{cell:?}");
            assert_eq!(sanitize_text(cell), *cell);
        }
        let rows = rows(&report);
        let extensions: Vec<_> = rows
            .iter()
            .filter(|row| row["section"] == "type-total")
            .map(|row| row["id"].strip_prefix('\'').unwrap_or(&row["id"]))
            .collect();
        assert_eq!(extensions[..HOSTILE_EXTENSIONS.len()], HOSTILE_EXTENSIONS);
        assert_eq!(extensions[HOSTILE_EXTENSIONS.len()..], [""]);
        assert!(find(&rows, "finding", "rules:formula")["detail"].starts_with("'=HYPERLINK("));
    }

    #[test]
    fn every_path_carries_its_exact_bytes_beside_a_safe_display_form() {
        let rows = rows(&hostile_report());
        for (name, path) in hostile_paths() {
            let row = rows
                .iter()
                .find(|row| row["section"] == "entry" && row["path_bytes_base64"] == path.base64())
                .unwrap_or_else(|| panic!("{name} did not survive"));
            assert_eq!(row["path_display"], path.display());
        }
    }

    #[test]
    fn byte_counts_are_exact_and_an_unknown_size_is_never_zero() {
        let rows = rows(&hostile_report());
        let root = find(&rows, "entry", "9182");
        assert_eq!(root["allocated_bytes"], BEYOND_DOUBLE.to_string());
        assert_eq!(root["entries"], "14");
        assert_eq!(root["modified_at"], "2025-09-30T00:00:00.123Z");
        let unknown = find(&rows, "finding", "rules:formula");
        assert_eq!(unknown["size_bytes"], "");
        assert_eq!(unknown["size_basis"], "unknown");
        assert_eq!(
            find(&rows, "finding", "cache.language:cargo-registry")["size_bytes"],
            BEYOND_DOUBLE.to_string()
        );
        assert_eq!(
            find(&rows, "filesystem", "fs-0-99")["inodes_used_percent"],
            ""
        );
        assert_eq!(find(&rows, "filesystem", "fs-259-2")["used_percent"], "52");
        assert_eq!(find(&rows, "entry", "9400")["status"], "shared-hardlink");
        assert_eq!(
            find(&rows, "entry-limit", "scan-1759190400-0a1b2c3d")["entries"],
            "50"
        );
        let count = |section, id| {
            rows.iter()
                .filter(|row| row["section"] == section && row["id"] == id)
                .count()
        };
        assert_eq!(count("mount", "fs-259-2"), 1);
        assert_eq!(count("finding-path", "rules:formula"), 2);
    }

    #[test]
    fn a_directory_never_entered_has_no_size_in_any_listing() {
        let mut report = hostile_report();
        let mut unread = entry("77", RawPath::from_utf8("/home/example/projects/other"));
        unread.kind = EntryKind::Directory;
        let scan = scan_of(&mut report);
        for ranked in [&mut scan.largest, &mut scan.children] {
            ranked.as_mut().unwrap().entries.push(unread.clone());
        }
        let rows = rows(&report);
        for section in ["entry", "child"] {
            let row = find(&rows, section, "77");
            assert_eq!(row["status"], "not-entered");
            assert_eq!(row["allocated_bytes"], "");
            assert_eq!(row["apparent_bytes"], "");
        }
    }

    #[test]
    fn a_short_report_says_which_sections_are_short_and_what_they_missed() {
        let mut report = hostile_report();
        report.complete = false;
        report.scan = Section::Omitted {
            reason: "No --path was given.".into(),
        };
        let Section::Included(findings) = &mut report.findings else {
            unreachable!()
        };
        findings.complete = false;
        findings.warnings = vec![Warning::new("provider-denied", "-lsof was denied")];
        let rows = rows(&report);
        assert_eq!(find(&rows, "report", "status")["status"], "incomplete");
        assert_eq!(find(&rows, "report", "findings")["status"], "incomplete");
        let omitted = find(&rows, "report", "scan");
        assert_eq!(omitted["status"], "omitted");
        assert_eq!(omitted["detail"], "No --path was given.");
        let warning = find(&rows, "warning", "provider-denied");
        assert_eq!(warning["kind"], "findings");
        assert_eq!(warning["detail"], "'-lsof was denied");
        assert!(rows.iter().all(|row| row["section"] != "entry"));
    }
}
