use std::borrow::Cow;

use disktop_core::domain::findings::FindingConfidence;
use disktop_core::domain::models::{
    AlertKind, CapabilityStatus, Filesystem, IndexedEntry, RawPath, VolumeState, Warning,
};
use disktop_core::domain::paths::sanitize_text;
use disktop_core::domain::sizes::{Units, format_bytes};
use disktop_core::ports::snapshots::SnapshotSummary;

use super::usage::{filesystem_usage, instant_from_nanoseconds};
use crate::dashboard::InventoryView;
use crate::explore::unentered_reason;
use crate::footprint::FootprintSummary;
use crate::report::{Report, ScanSection, Section, included_sections, report_warnings};

pub const REPORT_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'";
const PATHS_PER_WARNING: usize = 200;

const STYLE: &str = r#"
:root { color-scheme: light dark; --ink: #1d232a; --muted: #5b6672; --line: #d8dee4; --panel: #f6f8fa;
  --fill: #2f6fb3; --warn: #b3261e; --ok: #1f7a3e; --bar: #e3e8ee; }
@media (prefers-color-scheme: dark) {
  :root { --ink: #e6edf3; --muted: #9aa7b3; --line: #30363d; --panel: #161b22; --fill: #4f93d8; --warn: #f2735f;
    --ok: #4fbf72; --bar: #2a313a; }
  body { background: #0d1117; }
}
* { box-sizing: border-box; }
body { margin: 0; padding: 24px 16px 48px; color: var(--ink); font: 15px/1.5 system-ui, -apple-system, "Segoe UI", sans-serif; }
main { max-width: 1100px; margin: 0 auto; }
h1 { font-size: 1.6rem; margin: 0 0 4px; }
h2 { font-size: 1.25rem; margin: 32px 0 8px; padding-bottom: 4px; border-bottom: 1px solid var(--line); }
h3 { font-size: 1.05rem; margin: 20px 0 6px; }
p { margin: 6px 0; }
.meta, .note, caption { color: var(--muted); }
caption { text-align: left; padding: 4px 0; caption-side: top; }
.status { display: inline-block; padding: 2px 10px; border-radius: 999px; font-weight: 600; color: #fff; }
.status.complete { background: var(--ok); }
.status.incomplete { background: var(--warn); }
.warnings { border-left: 4px solid var(--warn); background: var(--panel); padding: 8px 12px 8px 28px; margin: 12px 0; }
.table-wrap { overflow-x: auto; }
table { border-collapse: collapse; width: 100%; margin: 8px 0 16px; font-variant-numeric: tabular-nums; }
th, td { text-align: left; vertical-align: top; padding: 6px 8px; border-bottom: 1px solid var(--line); }
th { background: var(--panel); font-weight: 600; }
td.num, th.num { text-align: right; white-space: nowrap; }
td.nowrap { white-space: nowrap; }
td.path { overflow-wrap: anywhere; word-break: break-all; font-family: ui-monospace, "SFMono-Regular", Menlo, monospace; font-size: 0.9em; }
.bar { display: inline-block; width: 120px; height: 10px; background: var(--bar); border-radius: 5px; overflow: hidden; vertical-align: middle; margin-right: 8px; }
.bar > span { display: block; height: 100%; background: var(--fill); }
.bar.alert > span { background: var(--warn); }
dl { display: grid; grid-template-columns: max-content 1fr; gap: 4px 16px; margin: 8px 0 16px; }
dt { color: var(--muted); }
dd { margin: 0; overflow-wrap: anywhere; }
.flag { color: var(--warn); font-weight: 600; }
details > summary { cursor: pointer; }
details ul { margin: 4px 0 8px; padding-left: 20px; }
footer { margin-top: 40px; color: var(--muted); font-size: 0.85rem; }
"#;

pub fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in sanitize_text(value).chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

struct Page {
    html: String,
    units: Units,
}

impl Page {
    fn line(&mut self, line: impl AsRef<str>) {
        self.html.push_str(line.as_ref());
        self.html.push('\n');
    }

    fn note(&mut self, text: &str) {
        self.line(format!(r#"<p class="note">{}</p>"#, escape_html(text)));
    }

    fn table(
        &mut self,
        caption: Option<&str>,
        headings: &[&str],
        rows: impl Iterator<Item = String>,
    ) {
        self.line(r#"<div class="table-wrap"><table>"#);
        if let Some(caption) = caption {
            self.line(format!("<caption>{caption}</caption>"));
        }
        let headings: String = headings
            .iter()
            .map(|heading| match heading.strip_prefix('>') {
                Some(number) => format!(r#"<th class="num">{number}</th>"#),
                None => format!("<th>{heading}</th>"),
            })
            .collect();
        self.line(format!("<thead><tr>{headings}</tr></thead>"));
        self.line("<tbody>");
        for row in rows {
            self.line(row);
        }
        self.line("</tbody></table></div>");
    }
}

fn size(bytes: u64, units: Units) -> String {
    format!(
        r#"<span title="{bytes} bytes">{}</span>"#,
        format_bytes(bytes, units)
    )
}

pub fn render_html_report(report: &Report, units: Units) -> String {
    let mut page = Page {
        html: String::new(),
        units,
    };
    let warnings = report_warnings(report);
    let generated = report.generated_at.to_iso();
    let version = escape_html(&report.version);
    let sections: Vec<_> = included_sections(report)
        .into_iter()
        .map(|section| section.as_str())
        .collect();
    let (state, label) = state(report.complete);
    let summary = match warnings.len() {
        _ if report.complete => "Every section below read everything it covers.".into(),
        1 => "1 warning says what is missing.".into(),
        count => format!("{count} warnings say what is missing."),
    };
    let unit_note = match units {
        Units::Iec => "IEC units (1 KiB = 1024 bytes)",
        Units::Si => "SI units (1 kB = 1000 bytes)",
    };
    page.line(format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="{REPORT_CSP}">
<meta name="referrer" content="no-referrer">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="generator" content="Disktop {version}">
<title>Disktop report, {generated}</title>
<style>{STYLE}</style>
</head>
<body>
<main>
<header>
<h1>Disktop report</h1>
<p class="meta">Generated {generated} by Disktop {version}. Sizes in {unit_note}; hover a size for its exact byte count.</p>
<p><span class="status {state}">{label}</span> {summary} Sections: {}.</p>
</header>"#,
        sections.join(", ")
    ));
    if !warnings.is_empty() {
        warning_list(&mut page, &warnings);
    }

    capacity_section(&mut page, &report.capacity);
    page.line("<section id=\"scan\">\n<h2>Scan</h2>");
    match &report.scan {
        Section::Included(scan) => scan_section(&mut page, scan),
        Section::Omitted { reason } => page.note(reason),
    }
    page.line("</section>\n<section id=\"findings\">\n<h2>Findings</h2>");
    match &report.findings {
        Section::Included(findings) => {
            findings_section(&mut page, findings.complete, &findings.summary);
        }
        Section::Omitted { reason } => page.note(reason),
    }
    page.line(
        "</section>
<footer>
<p>Made by Disktop from readings on this machine. The page contains no scripts and loads nothing.
Names are shown with control and direction-changing characters replaced; a name marked &#8224; is shown
with substitutions, and its exact bytes are in its tooltip and in the JSON and CSV exports.</p>
</footer>
</main>
</body>
</html>",
    );
    page.html
}

fn state(complete: bool) -> (&'static str, &'static str) {
    if complete {
        ("complete", "Complete")
    } else {
        ("incomplete", "Incomplete")
    }
}

fn section_state(page: &mut Page, complete: bool, explanation: Option<&str>) {
    let (state, label) = state(complete);
    let explanation = explanation
        .map(|text| format!(r#" <span class="note">{}</span>"#, escape_html(text)))
        .unwrap_or_default();
    page.line(format!(
        r#"<p><span class="status {state}">{label}</span>{explanation}</p>"#
    ));
}

fn warning_list(page: &mut Page, warnings: &[Warning]) {
    let mut groups: Vec<(&str, Vec<&Warning>)> = Vec::new();
    for warning in warnings {
        match groups.iter_mut().find(|(code, _)| *code == warning.code) {
            Some((_, group)) => group.push(warning),
            None => groups.push((&warning.code, vec![warning])),
        }
    }
    page.line(r#"<ul class="warnings">"#);
    for (code, group) in groups {
        let code = escape_html(code);
        let shared = escape_html(&group[0].message);
        if let [warning] = group[..] {
            let path = warning
                .path
                .as_ref()
                .map(|path| format!(" ({})", path_text(path)))
                .unwrap_or_default();
            page.line(format!("<li><strong>{code}</strong>: {shared}{path}</li>"));
            continue;
        }
        let same = group
            .iter()
            .all(|warning| warning.message == group[0].message);
        page.line(format!(
            "<li><details><summary><strong>{code}</strong> &times; {}{}</summary><ul>",
            group.len(),
            if same {
                format!(": {shared}")
            } else {
                String::new()
            }
        ));
        for warning in group.iter().take(PATHS_PER_WARNING) {
            let path = warning.path.as_ref().map(path_text);
            let message = (!same).then(|| escape_html(&warning.message));
            let parts: Vec<_> = path.into_iter().chain(message).collect();
            page.line(format!("<li>{}</li>", parts.join(": ")));
        }
        if group.len() > PATHS_PER_WARNING {
            page.line(format!(
                r#"<li class="note">and {} more, listed in the JSON and CSV exports</li>"#,
                group.len() - PATHS_PER_WARNING
            ));
        }
        page.line("</ul></details></li>");
    }
    page.line("</ul>");
}

fn capacity_section(page: &mut Page, capacity: &InventoryView) {
    let units = page.units;
    let alerting = |filesystem: &Filesystem, kind| {
        capacity
            .alerts
            .iter()
            .any(|alert| alert.kind == kind && alert.filesystem_id == filesystem.id)
    };
    page.line("<section id=\"capacity\">\n<h2>Capacity</h2>");
    let explanation = format!(
        "{}: {}",
        capacity.capability.status.as_str(),
        capacity.capability.explanation
    );
    section_state(page, capacity.complete, Some(&explanation));

    if capacity.filesystems.is_empty() {
        page.note("No filesystem could be inspected.");
    } else {
        page.table(
            Some("Filesystems, with the share used counted the way df counts it"),
            &[
                "Mounted at",
                "Type",
                ">Size",
                ">Available",
                "Used",
                ">Inodes used",
                "Source",
            ],
            capacity.filesystems.iter().map(|filesystem| {
                filesystem_row(
                    filesystem,
                    units,
                    alerting(filesystem, AlertKind::LowSpace),
                    alerting(filesystem, AlertKind::LowInodes),
                )
            }),
        );
    }

    if !capacity.alerts.is_empty() {
        page.line("<h3>Alerts</h3>\n<ul>");
        for alert in &capacity.alerts {
            page.line(format!(
                r#"<li><span class="flag">{}</span>: {}</li>"#,
                alert.kind.as_str(),
                escape_html(&alert.message)
            ));
        }
        page.line("</ul>");
    }

    page.line("<h3>Devices</h3>");
    if capacity.devices.is_empty() {
        page.note("No block device could be inspected.");
    } else {
        page.table(
            None,
            &["Device", "Kind", ">Size", "Partitions", "Detail"],
            capacity.devices.iter().map(|device| {
                let detail: Vec<_> = [
                    device.transport.as_deref(),
                    device.model.as_deref(),
                    device.removable.then_some("removable"),
                ]
                .into_iter()
                .flatten()
                .collect();
                format!(
                    r#"<tr><td>{}</td><td>{}</td><td class="num">{}</td><td>{}</td><td>{}</td></tr>"#,
                    escape_html(&device.name),
                    device.kind.as_str(),
                    size(device.size_bytes, units),
                    escape_html(&joined_or_none(&device.partitions)),
                    escape_html(&detail.join(", "))
                )
            }),
        );
    }
    if !capacity.volumes.is_empty() {
        page.line("<h3>Partitions and volumes</h3>");
        page.table(
            Some("All persistent partitions, including firmware, recovery and swap. Usage requires a readable mount; an unknown signature does not imply an empty volume."),
            &["Device", "Type", ">Size", "State", "Label", "On disk"],
            capacity.volumes.iter().map(|volume| {
                format!(
                    r#"<tr><td class="path">{}</td><td>{}</td><td class="num">{}</td><td>{}</td><td>{}</td><td>{}</td></tr>"#,
                    escape_html(&volume.device_path),
                    escape_html(volume.filesystem_type.as_deref().unwrap_or("unknown")),
                    size(volume.size_bytes, units),
                    match volume.state {
                        VolumeState::Unmounted => "not mounted",
                        state => state.as_str(),
                    },
                    escape_html(volume.label.as_deref().unwrap_or_default()),
                    escape_html(&volume.device_ids.join(", "))
                )
            }),
        );
    }
    page.line("</section>");
}

fn joined_or_none(items: &[impl AsRef<str>]) -> String {
    if items.is_empty() {
        return "none".into();
    }
    items
        .iter()
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join(", ")
}

fn filesystem_row(
    filesystem: &Filesystem,
    units: Units,
    alerting: bool,
    inode_alerting: bool,
) -> String {
    let usage = filesystem_usage(filesystem);
    let flags: Vec<_> = [
        (filesystem.read_only == Some(true), "read-only"),
        (filesystem.network, "network"),
        (filesystem.removable, "removable"),
    ]
    .into_iter()
    .filter_map(|(set, flag)| set.then_some(flag))
    .collect();
    let inodes = match usage.inodes_used_percent {
        None => r#"<span class="note">not reported</span>"#.into(),
        Some(percent) if inode_alerting => format!(r#"<span class="flag">{percent}%</span>"#),
        Some(percent) => format!("{percent}%"),
    };
    let flags = if flags.is_empty() {
        String::new()
    } else {
        format!(r#" <span class="note">({})</span>"#, flags.join(", "))
    };
    format!(
        r#"<tr><td class="path">{}</td><td>{}</td><td class="num">{}</td><td class="num">{}</td><td class="nowrap">{}{}%</td><td class="num">{inodes}</td><td>{}{flags}</td></tr>"#,
        path_lines(&filesystem.mounts),
        escape_html(&filesystem.r#type),
        size(filesystem.total_bytes, units),
        size(filesystem.available_bytes, units),
        bar(usage.used_percent as u32, alerting, "used"),
        usage.used_percent,
        escape_html(&filesystem.source)
    )
}

fn bar(percent: u32, alerting: bool, of: &str) -> String {
    let width = percent.min(100);
    let alert = if alerting { " alert" } else { "" };
    format!(
        r#"<span class="bar{alert}" role="img" aria-label="{width}% {of}"><span style="width: {width}%"></span></span>"#
    )
}

fn scan_section(page: &mut Page, scan: &ScanSection) {
    let units = page.units;
    section_state(page, scan.complete, None);
    scan_facts(page, scan);

    let excluded_mounts = &scan.snapshot.completeness.excluded_mounts;
    page.line(format!(
        "<h3>What is inside {}</h3>",
        path_text(&scan.subject)
    ));
    match &scan.children {
        None => page.note(
            "The index could not list what is directly inside the path; the warnings above say why.",
        ),
        Some(children) if children.entries.is_empty() => {
            page.note("Nothing directly inside the path is in the scan.");
        }
        Some(children) => {
            let whole: u128 = children
                .entries
                .iter()
                .map(|entry| u128::from(entry.allocated_bytes))
                .sum();
            let covered: Cow<str> = if children.more {
                format!(
                    "The {} largest of what is directly inside the path",
                    children.limit
                )
                .into()
            } else {
                "Everything directly inside the path".into()
            };
            page.table(
                Some(&format!("{covered}, by allocated bytes. These do not overlap: a directory's size is its whole subtree.")),
                &[
                    ">Allocated",
                    "Share",
                    ">Apparent",
                    "Kind",
                    "Modified",
                    "Name",
                ],
                children
                    .entries
                    .iter()
                    .map(|entry| child_row(entry, whole, excluded_mounts, units)),
            );
        }
    }

    page.line("<h3>Largest files</h3>");
    match &scan.largest_files {
        None => {
            page.note("The index could not list the largest files; the warnings above say why.");
        }
        Some(files) if files.entries.is_empty() => {
            page.note("No regular file under the path is in the scan.");
        }
        Some(files) => {
            let covered: Cow<str> = if files.more {
                format!("The {} largest files under the path", files.limit).into()
            } else {
                "Every file under the path".into()
            };
            page.table(
                Some(&format!("{covered}, by allocated bytes")),
                &[">#", ">Allocated", ">Apparent", "Modified", "Path"],
                files.entries.iter().enumerate().map(|(position, entry)| {
                    format!(
                        r#"<tr><td class="num">{}</td><td class="num">{}</td><td class="num">{}</td><td class="nowrap">{}</td><td class="path">{}{}</td></tr>"#,
                        position + 1,
                        size(entry.allocated_bytes, units),
                        size(entry.apparent_bytes, units),
                        modified(entry),
                        path_text(&entry.path),
                        entry_notes(entry)
                    )
                }),
            );
        }
    }

    page.line("<h3>File types</h3>");
    match scan.type_totals.as_deref() {
        None => page.note("The index could not answer, so the totals per file type are missing."),
        Some([]) => page.note("No regular file under the path."),
        Some(totals) => page.table(
            Some("Regular files under the path, per extension; directories and shared hardlinks are left out"),
            &["Extension", ">Files", ">Allocated", ">Apparent"],
            totals.iter().map(|total| {
                let extension = if total.extension.is_empty() {
                    r#"<span class="note">(none)</span>"#.into()
                } else {
                    escape_html(&format!(".{}", total.extension))
                };
                format!(
                    r#"<tr><td>{extension}</td><td class="num">{}</td><td class="num">{}</td><td class="num">{}</td></tr>"#,
                    total.entries,
                    size(total.allocated_bytes, units),
                    size(total.apparent_bytes, units)
                )
            }),
        ),
    }
}

fn scan_facts(page: &mut Page, scan: &ScanSection) {
    let units = page.units;
    let SnapshotSummary {
        id,
        scanned_at,
        scope,
        totals,
        completeness,
        ..
    } = &scan.snapshot;
    let mounts = if scope.cross_filesystems {
        "crossing into nested mounts"
    } else if scope.same_filesystem_mounts == Some(true) {
        "one filesystem (its other subvolume mounts included)"
    } else {
        "stopping at every mount"
    };
    let depth = scope
        .max_depth
        .as_ref()
        .map(|depth| format!(", at most {} levels deep", escape_html(depth)))
        .unwrap_or_default();
    let administrator = if scope.administrator {
        ", with administrator access"
    } else {
        ""
    };
    page.line("<dl>");
    for (term, value, note) in [
        ("Path", path_text(&scan.subject), ""),
        ("Scan of", path_lines(&scope.roots), ""),
        ("Scanned at", escape_html(scanned_at), ""),
        ("Snapshot", escape_html(id), ""),
        (
            "Accounting",
            format!(
                "{}, {mounts}{depth}{administrator}",
                scope.accounting.as_str()
            ),
            "",
        ),
        (
            "Entries scanned",
            completeness.scanned_entries.to_string(),
            "",
        ),
        (
            "Allocated",
            size(totals.allocated_bytes, units),
            "(blocks on disk, whole scan)",
        ),
        (
            "Apparent",
            size(totals.apparent_bytes, units),
            "(the sizes files claim)",
        ),
        (
            "Shared hardlinks",
            size(totals.shared_bytes, units),
            "(counted once, not added)",
        ),
        (
            "Unreadable directories",
            completeness.inaccessible_directories.to_string(),
            "",
        ),
        (
            "Not entered",
            path_lines(&completeness.excluded_mounts),
            "(other filesystems and excluded paths; not counted)",
        ),
    ] {
        if value.is_empty() {
            continue;
        }
        let note = if note.is_empty() {
            String::new()
        } else {
            format!(r#" <span class="note">{note}</span>"#)
        };
        page.line(format!("<dt>{term}</dt><dd>{value}{note}</dd>"));
    }
    page.line("</dl>");
}

fn child_row(
    entry: &IndexedEntry,
    whole: u128,
    excluded_mounts: &[RawPath],
    units: Units,
) -> String {
    let (allocated, share, apparent, notes) = match unentered_reason(entry, excluded_mounts) {
        Some(reason) => (
            r#"<span class="note">unknown</span>"#.into(),
            String::new(),
            String::new(),
            format!(r#" <span class="flag">({reason})</span>"#),
        ),
        None => {
            let tenths = (u128::from(entry.allocated_bytes) * 1000)
                .checked_div(whole)
                .unwrap_or(0) as u32;
            (
                size(entry.allocated_bytes, units),
                format!(
                    "{}{}.{}%",
                    bar((tenths + 5) / 10, false, "of the path"),
                    tenths / 10,
                    tenths % 10
                ),
                size(entry.apparent_bytes, units),
                entry_notes(entry).into(),
            )
        }
    };
    format!(
        r#"<tr><td class="num">{allocated}</td><td class="nowrap">{share}</td><td class="num">{apparent}</td><td>{}</td><td class="nowrap">{}</td><td class="path">{}{notes}</td></tr>"#,
        entry.kind.as_str(),
        modified(entry),
        path_text(&entry.path)
    )
}

fn findings_section(page: &mut Page, complete: bool, summary: &FootprintSummary) {
    let units = page.units;
    section_state(page, complete, Some(&summary.capability.explanation));
    if !summary.measured {
        page.note("Directory footprints could not be measured, so sizes nothing else reported are unknown.");
    }
    if summary.findings.is_empty() {
        page.note("No detector found anything.");
    } else {
        page.table(
            Some("What the detectors found. Nothing here was changed; acting on a finding is 'disktop clean plan'."),
            &[">Size", "Measured as", "Category", "What", "Paths", "Actions"],
            summary.findings.iter().map(|finding| {
                let notes: Vec<_> = [
                    finding.active.then_some("in use"),
                    (finding.confidence != FindingConfidence::Observed)
                        .then(|| finding.confidence.as_str()),
                ]
                .into_iter()
                .flatten()
                .collect();
                let notes = if notes.is_empty() {
                    String::new()
                } else {
                    format!(r#" <span class="flag">({})</span>"#, notes.join(", "))
                };
                let paths = if finding.paths.is_empty() {
                    let scope = finding.manager_scope.as_deref().unwrap_or("none");
                    format!(r#"<span class="note">{}</span>"#, escape_html(scope))
                } else {
                    path_lines(&finding.paths)
                };
                let actions: Vec<_> = finding
                    .available_action_ids
                    .iter()
                    .map(|action| action.as_str())
                    .collect();
                format!(
                    r#"<tr><td class="num">{}</td><td class="nowrap" title="{}">{}</td><td class="nowrap">{}</td><td>{}{notes}</td><td class="path">{paths}</td><td>{}</td></tr>"#,
                    finding.size.bytes.map_or("unknown".into(), |bytes| size(bytes, units)),
                    escape_html(&finding.size.explanation),
                    finding.size.basis.as_str(),
                    finding.category.as_str(),
                    escape_html(&finding.title),
                    joined_or_none(&actions)
                )
            }),
        );
    }

    if !summary.category_totals.is_empty() {
        page.line("<h3>Per category</h3>");
        page.table(
            Some("Bytes per category, each byte counted once; an unmeasured finding adds nothing"),
            &["Category", ">Findings", ">Bytes", ">Unmeasured", ">Inside another"],
            summary.category_totals.iter().map(|total| {
                format!(
                    r#"<tr><td>{}</td><td class="num">{}</td><td class="num">{}</td><td class="num">{}</td><td class="num">{}</td></tr>"#,
                    total.category.as_str(),
                    total.findings,
                    size(total.bytes, units),
                    total.unmeasured,
                    total.nested
                )
            }),
        );
    }

    page.line("<h3>Detectors</h3>");
    page.table(
        Some("Every detector that was asked, including the ones that could not look"),
        &["Detector", "Capability", "Ran", ">Findings", "Explanation"],
        summary.providers.iter().map(|provider| {
            let status = provider.capability.status;
            format!(
                r#"<tr><td>{}</td><td{}>{}</td><td>{}{}</td><td class="num">{}</td><td>{}</td></tr>"#,
                escape_html(&provider.provider_id),
                if status == CapabilityStatus::Available { "" } else { r#" class="flag""# },
                status.as_str(),
                if provider.ran { "yes" } else { "no" },
                if provider.complete { "" } else { ", incomplete" },
                provider.findings,
                escape_html(&provider.capability.explanation)
            )
        }),
    );
}

fn modified(entry: &IndexedEntry) -> String {
    instant_from_nanoseconds(entry.modified_nanoseconds)
        .and_then(|instant| instant.split_once('T').map(|(date, _)| date.to_owned()))
        .unwrap_or_else(|| "unknown".into())
}

fn entry_notes(entry: &IndexedEntry) -> &'static str {
    match (entry.shared, entry.broken == Some(true)) {
        (false, false) => "",
        (true, false) => {
            r#" <span class="note">(shared hardlink, counted under another path)</span>"#
        }
        (false, true) => r#" <span class="note">(broken symlink)</span>"#,
        (true, true) => {
            r#" <span class="note">(shared hardlink, counted under another path; broken symlink)</span>"#
        }
    }
}

fn path_lines(paths: &[RawPath]) -> String {
    paths.iter().map(path_text).collect::<Vec<_>>().join("<br>")
}

fn path_text(path: &RawPath) -> String {
    let display = path.display();
    let shown = escape_html(&display);
    if path.utf8() == Some(display.as_str()) {
        return shown;
    }
    format!(
        r#"<span title="Shown with substitutions. Raw bytes, base64: {}">{shown}&#8224;</span>"#,
        path.base64()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::models::{EntryKind, NotEntered};

    use crate::report::fixture::{
        BEYOND_DOUBLE, entry, hostile_paths, hostile_report, path, scan_of,
    };

    fn html(report: &Report) -> String {
        render_html_report(report, Units::Iec)
    }

    #[test]
    fn every_name_is_escaped_in_text_and_in_attributes() {
        let html = html(&hostile_report());
        for shown in [
            "=cmd|&#39; /C calc&#39;!A0",
            "&lt;script&gt;alert(1)&lt;/script&gt;",
            "&quot;quoted&quot;, with a comma",
            "a&amp;b&lt;c&gt;d&#39;e&amp;amp;",
            "&lt;b&gt;now&lt;/b&gt;",
            "invoice&lt;U+202E&gt;txt.exe",
            "report \u{1F4C4}\u{200D}\u{1F525}.txt",
            &"l".repeat(255),
        ] {
            assert!(html.contains(shown), "{shown}");
        }
        assert_eq!(
            sanitize_text(&html.replace('\n', "")),
            html.replace('\n', "")
        );
    }

    #[test]
    fn the_page_can_neither_run_nor_load_anything() {
        let html = html(&hostile_report());
        assert!(html.starts_with("<!DOCTYPE html>\n"));
        assert!(html.ends_with("</html>\n"));
        let policy = r#"<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'">"#;
        assert!(html.find(policy).unwrap() < html.find("<title>").unwrap());
        let lower = html.to_lowercase();
        for forbidden in [
            "<script",
            "<iframe",
            "<img",
            "<link",
            "<object",
            "<embed",
            "<form",
            "<base",
            "<svg",
            "<video",
            "<audio",
            "<source",
            " src=",
            " href=",
            " action=",
            " srcset=",
            " on",
            "url(",
            "@import",
            "javascript:",
        ] {
            let found = if forbidden == " on" {
                lower.split('<').any(|tag| {
                    tag.split('>')
                        .next()
                        .unwrap()
                        .split(' ')
                        .skip(1)
                        .any(|attribute| attribute.starts_with("on") && attribute.contains("=\""))
                })
            } else {
                lower.contains(forbidden)
            };
            assert!(!found, "{forbidden}");
        }
        for style in html.split("style=\"").skip(1) {
            let width = style
                .split_once("%\"")
                .and_then(|(value, _)| value.strip_prefix("width: "))
                .and_then(|value| value.parse::<u32>().ok());
            assert!(width.is_some_and(|width| width <= 100), "{style:.40}");
        }
    }

    #[test]
    fn capacity_bars_unknowns_and_substituted_names_are_shown_as_what_they_are() {
        let html = html(&hostile_report());
        assert!(html.contains(r#"<span class="bar alert" role="img" aria-label="52% used"><span style="width: 52%"></span></span>"#));
        assert!(html.contains(r#"<td class="num">unknown</td>"#));
        assert!(html.contains("not reported"));
        let invalid = &hostile_paths()["invalid-utf8"];
        assert!(html.contains(&format!("Raw bytes, base64: {}", invalid.base64())));
        assert!(html.contains(&format!("{}&#8224;", escape_html(&invalid.display()))));
        assert!(html.contains(&format!(r#"title="{BEYOND_DOUBLE} bytes""#)));
        for tag in ["table", "tr", "td", "section", "ul", "li", "dl"] {
            let opened = html.matches(&format!("<{tag}>")).count()
                + html.matches(&format!("<{tag} ")).count();
            assert_eq!(opened, html.matches(&format!("</{tag}>")).count(), "{tag}");
        }
        assert!(html.contains("PiB"));
        assert!(render_html_report(&hostile_report(), Units::Si).contains("GB"));
    }

    #[test]
    fn an_incomplete_or_omitted_section_says_what_is_missing() {
        let mut report = hostile_report();
        report.complete = false;
        report.capacity.complete = false;
        report.capacity.warnings = vec![Warning::new(
            "statfs-unreadable",
            "One mount <could not> be measured.",
        )];
        report.scan = Section::Omitted {
            reason: "No --path was given, so no scan is included.".into(),
        };
        report.findings = Section::Omitted {
            reason: "Detectors were not run.".into(),
        };
        let html = html(&report);
        for shown in [
            r#"class="status incomplete">Incomplete"#,
            "1 warning says what is missing.",
            "<strong>statfs-unreadable</strong>: One mount &lt;could not&gt; be measured.",
            "No --path was given, so no scan is included.",
            "Detectors were not run.",
            "Sections: capacity.",
        ] {
            assert!(html.contains(shown), "{shown}");
        }
    }

    #[test]
    fn many_warnings_of_one_kind_share_one_line_that_opens_to_their_paths() {
        let mut report = hostile_report();
        let scan = scan_of(&mut report);
        scan.warnings = (0..240)
            .map(|index| Warning {
                path: Some(path(&format!("/var/lib/private-{index}"))),
                ..Warning::new("inaccessible-directory", "Permission denied (os error 13)")
            })
            .collect();
        let html = html(&report);
        let summary = "<summary><strong>inaccessible-directory</strong> &times; 240: Permission denied (os error 13)</summary>";
        assert_eq!(html.matches(summary).count(), 1);
        assert_eq!(html.matches("Permission denied (os error 13)").count(), 1);
        assert!(html.contains("<li>/var/lib/private-199</li>"));
        assert!(!html.contains("/var/lib/private-200"));
        assert!(html.contains("and 40 more, listed in the JSON and CSV exports"));
    }

    #[test]
    fn a_directory_never_entered_is_unknown_and_says_why() {
        for (reason, skipped, shown) in [
            (None, false, "unreadable, size unknown"),
            (None, true, "another mount, not scanned"),
            (Some(NotEntered::Snapshot), true, "snapshot, not counted"),
            (
                Some(NotEntered::Depth),
                false,
                "below the depth limit, size unknown",
            ),
        ] {
            let mut report = hostile_report();
            let mut unread = entry("77", path("/home/example/projects/other"));
            unread.kind = EntryKind::Directory;
            unread.not_entered = reason;
            let scan = scan_of(&mut report);
            if skipped {
                scan.snapshot.completeness.excluded_mounts = vec![unread.path.clone()];
            }
            scan.children.as_mut().unwrap().entries = vec![unread];
            let html = html(&report);
            assert!(html.contains(&format!(
                r#"/home/example/projects/other <span class="flag">({shown})</span>"#
            )));
            assert!(html.contains(
                r#"<td class="num"><span class="note">unknown</span></td><td class="nowrap"></td>"#
            ));
        }
    }

    #[test]
    fn shares_of_the_path_are_cut_to_a_tenth_and_add_up() {
        let mut report = hostile_report();
        let sized = |id, bytes| IndexedEntry {
            allocated_bytes: bytes,
            ..entry(id, path("/home/example/projects/x"))
        };
        scan_of(&mut report).children.as_mut().unwrap().entries =
            vec![sized("1", 2), sized("2", 1), sized("3", 0)];
        let html = html(&report);
        for (width, share) in [(67, "66.6"), (33, "33.3"), (0, "0.0")] {
            assert!(html.contains(&format!(
                r#"aria-label="{width}% of the path"><span style="width: {width}%"></span></span>{share}%"#
            )));
        }
    }
}
