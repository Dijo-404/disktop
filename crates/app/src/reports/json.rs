use disktop_core::ports::snapshots::SnapshotSummary;
use serde_json::{Value, json};

use super::usage::filesystem_usage;
use crate::dashboard::InventoryView;
use crate::encode::{
    encode_alert, encode_capability, encode_category_total, encode_completeness, encode_device,
    encode_filesystem, encode_finding, encode_indexed_entry, encode_number, encode_provider_report,
    encode_raw_path, encode_raw_paths, encode_scan_totals, encode_storage_volume,
    encode_type_total, encode_unmounted_volume, encode_warning, without_nulls,
};
use crate::report::{
    FindingsSection, LargestEntries, Report, ScanSection, Section, included_sections,
};

pub const REPORT_SCHEMA_VERSION: &str = "1";

pub fn render_json_report(report: &Report) -> String {
    format!("{:#}\n", report_document(report))
}

pub fn report_document(report: &Report) -> Value {
    json!({
        "schemaVersion": REPORT_SCHEMA_VERSION,
        "document": "disktop-report",
        "generatedAt": report.generated_at.to_iso(),
        "generator": { "name": "disktop", "version": report.version },
        "status": if report.complete { "complete" } else { "incomplete" },
        "sections": list(&included_sections(report), |section| section.as_str().into()),
        "capacity": capacity(&report.capacity),
        "scan": section(&report.scan, scan),
        "findings": section(&report.findings, findings),
    })
}

fn section<T>(section: &Section<T>, encode: fn(&T) -> Value) -> Value {
    match section {
        Section::Included(included) => encode(included),
        Section::Omitted { reason } => json!({ "included": false, "reason": reason }),
    }
}

fn list<T>(items: &[T], encode: impl Fn(&T) -> Value) -> Vec<Value> {
    items.iter().map(encode).collect()
}

fn capacity(capacity: &InventoryView) -> Value {
    json!({
        "complete": capacity.complete,
        "warnings": list(&capacity.warnings, encode_warning),
        "capability": encode_capability(&capacity.capability),
        "devices": list(&capacity.devices, encode_device),
        "filesystems": list(&capacity.filesystems, |filesystem| {
            let usage = filesystem_usage(filesystem);
            without_nulls(json!({
                "filesystem": encode_filesystem(filesystem),
                "usedPercent": encode_number(usage.used_percent),
                "inodesUsedPercent": usage.inodes_used_percent.map(encode_number),
            }))
        }),
        "alerts": list(&capacity.alerts, encode_alert),
        "unmounted": list(&capacity.unmounted, encode_unmounted_volume),
        "volumes": list(&capacity.volumes, encode_storage_volume),
    })
}

fn scan(scan: &ScanSection) -> Value {
    without_nulls(json!({
        "included": true,
        "complete": scan.complete,
        "warnings": list(&scan.warnings, encode_warning),
        "subject": encode_raw_path(&scan.subject),
        "snapshot": snapshot(&scan.snapshot),
        "entries": scan.largest.as_ref().map(ranked),
        "children": scan.children.as_ref().map(ranked),
        "largestFiles": scan.largest_files.as_ref().map(ranked),
        "typeTotals": scan.type_totals.as_ref().map(|totals| list(totals, encode_type_total)),
    }))
}

fn ranked(ranked: &LargestEntries) -> Value {
    json!({
        "sort": "allocated",
        "order": "descending",
        "limit": ranked.limit,
        "more": ranked.more,
        "items": list(&ranked.entries, encode_indexed_entry),
    })
}

fn snapshot(snapshot: &SnapshotSummary) -> Value {
    let scope = &snapshot.scope;
    json!({
        "id": snapshot.id,
        "scanId": snapshot.scan_id,
        "scannedAt": snapshot.scanned_at,
        "scope": without_nulls(json!({
            "roots": encode_raw_paths(&scope.roots),
            "excludes": encode_raw_paths(&scope.excludes),
            "accounting": scope.accounting.as_str(),
            "crossFilesystems": scope.cross_filesystems,
            "filesystems": scope.filesystems,
            "maxDepth": scope.max_depth,
            "administrator": scope.administrator.then_some(true),
        })),
        "totals": encode_scan_totals(&snapshot.totals),
        "completeness": encode_completeness(&snapshot.completeness),
    })
}

fn findings(findings: &FindingsSection) -> Value {
    let summary = &findings.summary;
    json!({
        "included": true,
        "complete": findings.complete,
        "warnings": list(&findings.warnings, encode_warning),
        "capability": encode_capability(&summary.capability),
        "measured": summary.measured,
        "findings": list(&summary.findings, encode_finding),
        "providers": list(&summary.providers, encode_provider_report),
        "categoryTotals": list(&summary.category_totals, encode_category_total),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::fixture::{BEYOND_DOUBLE, hostile_paths, hostile_report, scan_of};
    use disktop_core::domain::models::Warning;

    #[test]
    fn byte_counts_stay_exact_and_every_name_carries_its_bytes() {
        let text = render_json_report(&hostile_report());
        assert!(text.starts_with("{\n  \"schemaVersion\": \"1\",\n  \"document\""));
        assert!(text.ends_with("}\n"));
        assert!(text.contains(&format!("\"allocatedBytes\": \"{BEYOND_DOUBLE}\"")));
        let document: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(document["generator"]["version"], "1.2.3");
        assert_eq!(document["generatedAt"], "2026-09-29T08:15:04.117Z");
        assert_eq!(
            document["sections"],
            json!(["capacity", "scan", "findings"])
        );
        let items = document["scan"]["entries"]["items"].as_array().unwrap();
        for (name, path) in hostile_paths() {
            assert!(
                items
                    .iter()
                    .any(|item| item["path"]["bytesBase64"] == path.base64()),
                "{name} is missing its bytes"
            );
        }
        let unknown = &document["findings"]["findings"][1]["size"];
        assert_eq!(unknown["basis"], "unknown");
        assert_eq!(unknown.get("bytes"), None);
        let filesystems = &document["capacity"]["filesystems"];
        assert_eq!(filesystems[0]["usedPercent"].to_string(), "52");
        assert_eq!(filesystems[2].get("inodesUsedPercent"), None);
    }

    #[test]
    fn omitted_and_unanswered_parts_are_absent_and_named() {
        let mut report = hostile_report();
        report.complete = false;
        report.findings = Section::Omitted {
            reason: "Detectors were not run.".into(),
        };
        let scan = scan_of(&mut report);
        scan.complete = false;
        scan.warnings = vec![Warning::new(
            "index-unavailable",
            "The index could not be read.",
        )];
        (scan.largest, scan.children, scan.largest_files) = (None, None, None);
        scan.type_totals = None;
        let document = report_document(&report);
        assert_eq!(document["status"], "incomplete");
        assert_eq!(document["sections"], json!(["capacity", "scan"]));
        let keys: Vec<_> = document["scan"].as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["included", "complete", "warnings", "subject", "snapshot"]
        );
        assert_eq!(
            document["findings"],
            json!({ "included": false, "reason": "Detectors were not run." })
        );
    }

    #[test]
    fn an_administrator_scan_and_its_depth_limit_are_in_the_scope() {
        let mut report = hostile_report();
        let scope = |report: &Report| report_document(report)["scan"]["snapshot"]["scope"].clone();
        assert_eq!(scope(&report).get("administrator"), None);
        assert_eq!(scope(&report).get("maxDepth"), None);
        let stored = &mut scan_of(&mut report).snapshot.scope;
        stored.administrator = true;
        stored.max_depth = Some("4".into());
        assert_eq!(scope(&report)["administrator"], true);
        assert_eq!(scope(&report)["maxDepth"], "4");
    }
}
