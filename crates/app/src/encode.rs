use crate::footprint::ProviderReport;
use disktop_core::domain::findings::{CategoryTotal, Finding, FindingSize};
use disktop_core::domain::models::{
    Alert, Capability, Filesystem, IndexedEntry, RawPath, ScanCompleteness, StorageDevice,
    StorageVolume, UnmountedVolume, Warning,
};
use disktop_core::domain::sizes::decimal_bytes;
use disktop_core::ports::scan::{ScanTotals, TypeTotal};
use serde_json::{Value, json};

pub fn without_nulls(mut value: Value) -> Value {
    if let Value::Object(fields) = &mut value {
        fields.retain(|_, field| !field.is_null());
    }
    value
}

pub fn encode_number(value: f64) -> Value {
    if value.fract() == 0.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

pub fn encode_raw_paths(paths: &[RawPath]) -> Vec<Value> {
    paths.iter().map(encode_raw_path).collect()
}

pub fn encode_raw_path(path: &RawPath) -> Value {
    without_nulls(json!({
        "bytesBase64": path.base64(),
        "display": path.display(),
        "utf8": path.utf8(),
    }))
}

pub fn encode_warning(warning: &Warning) -> Value {
    without_nulls(json!({
        "code": warning.code,
        "message": warning.message,
        "path": warning.path.as_ref().map(encode_raw_path),
    }))
}

pub fn encode_capability(capability: &Capability) -> Value {
    json!({
        "status": capability.status.as_str(),
        "explanation": capability.explanation,
    })
}

pub fn encode_filesystem(filesystem: &Filesystem) -> Value {
    without_nulls(json!({
        "id": filesystem.id,
        "type": filesystem.r#type,
        "source": filesystem.source,
        "mounts": encode_raw_paths(&filesystem.mounts),
        "totalBytes": decimal_bytes(filesystem.total_bytes),
        "freeBytes": decimal_bytes(filesystem.free_bytes),
        "availableBytes": decimal_bytes(filesystem.available_bytes),
        "totalInodes": filesystem.total_inodes.map(decimal_bytes),
        "freeInodes": filesystem.free_inodes.map(decimal_bytes),
        "network": filesystem.network,
        "removable": filesystem.removable,
        "readOnly": filesystem.read_only,
        "deviceId": filesystem.device_id,
    }))
}

pub fn encode_device(device: &StorageDevice) -> Value {
    without_nulls(json!({
        "id": device.id,
        "name": device.name,
        "kind": device.kind.as_str(),
        "removable": device.removable,
        "sizeBytes": decimal_bytes(device.size_bytes),
        "model": device.model,
        "transport": device.transport,
        "partitions": device.partitions,
    }))
}

pub fn encode_unmounted_volume(volume: &UnmountedVolume) -> Value {
    without_nulls(json!({
        "id": volume.id,
        "devicePath": volume.device_path,
        "deviceId": volume.device_id,
        "sizeBytes": decimal_bytes(volume.size_bytes),
        "filesystemType": volume.filesystem_type,
        "label": volume.label,
        "state": volume.state.as_str(),
    }))
}

pub fn encode_storage_volume(volume: &StorageVolume) -> Value {
    without_nulls(json!({
        "id": volume.id,
        "devicePath": volume.device_path,
        "deviceId": volume.device_id,
        "deviceIds": volume.device_ids,
        "type": volume.r#type,
        "sizeBytes": decimal_bytes(volume.size_bytes),
        "filesystemType": volume.filesystem_type,
        "label": volume.label,
        "mounts": encode_raw_paths(&volume.mounts),
        "state": volume.state.as_str(),
    }))
}

pub fn encode_alert(alert: &Alert) -> Value {
    json!({
        "filesystemId": alert.filesystem_id,
        "kind": alert.kind.as_str(),
        "usedPercent": encode_number(alert.used_percent),
        "thresholdPercent": encode_number(alert.threshold_percent),
        "message": alert.message,
    })
}

pub fn encode_completeness(completeness: &ScanCompleteness) -> Value {
    json!({
        "complete": completeness.complete,
        "scannedEntries": decimal_bytes(completeness.scanned_entries),
        "inaccessibleDirectories": decimal_bytes(completeness.inaccessible_directories),
        "excludedMounts": encode_raw_paths(&completeness.excluded_mounts),
    })
}

pub fn encode_scan_totals(totals: &ScanTotals) -> Value {
    json!({
        "allocatedBytes": decimal_bytes(totals.allocated_bytes),
        "apparentBytes": decimal_bytes(totals.apparent_bytes),
        "sharedBytes": decimal_bytes(totals.shared_bytes),
    })
}

pub fn encode_indexed_entry(entry: &IndexedEntry) -> Value {
    without_nulls(json!({
        "id": entry.id,
        "parentId": entry.parent_id,
        "path": encode_raw_path(&entry.path),
        "kind": entry.kind.as_str(),
        "device": decimal_bytes(entry.device),
        "inode": decimal_bytes(entry.inode),
        "mountId": entry.mount_id,
        "linkCount": decimal_bytes(entry.link_count),
        "apparentBytes": decimal_bytes(entry.apparent_bytes),
        "allocatedBytes": decimal_bytes(entry.allocated_bytes),
        "ownerId": decimal_bytes(entry.owner_id),
        "modifiedNanoseconds": entry.modified_nanoseconds.max(0).to_string(),
        "shared": entry.shared,
        "childEntries": entry.child_entries.map(decimal_bytes),
        "notEntered": entry.not_entered.map(|reason| reason.as_str()),
        "broken": entry.broken,
    }))
}

pub fn encode_type_total(total: &TypeTotal) -> Value {
    json!({
        "extension": total.extension,
        "entries": decimal_bytes(total.entries),
        "allocatedBytes": decimal_bytes(total.allocated_bytes),
        "apparentBytes": decimal_bytes(total.apparent_bytes),
    })
}

pub fn encode_finding_size(size: &FindingSize) -> Value {
    without_nulls(json!({
        "bytes": size.bytes.map(decimal_bytes),
        "basis": size.basis.as_str(),
        "explanation": size.explanation,
    }))
}

pub fn encode_finding(finding: &Finding) -> Value {
    let actions: Vec<_> = finding
        .available_action_ids
        .iter()
        .map(|action| action.as_str())
        .collect();
    without_nulls(json!({
        "id": finding.id,
        "providerId": finding.provider_id,
        "providerVersion": finding.provider_version,
        "category": finding.category.as_str(),
        "title": finding.title,
        "evidence": finding.evidence,
        "paths": encode_raw_paths(&finding.paths),
        "managerScope": finding.manager_scope,
        "managerAction": finding.manager_action,
        "size": encode_finding_size(&finding.size),
        "confidence": finding.confidence.as_str(),
        "capability": encode_capability(&finding.capability),
        "availableActionIds": actions,
        "regenerationCost": finding.regeneration_cost,
        "active": finding.active,
    }))
}

pub fn encode_provider_report(report: &ProviderReport) -> Value {
    json!({
        "providerId": report.provider_id,
        "version": report.version,
        "capability": encode_capability(&report.capability),
        "findings": report.findings,
        "complete": report.complete,
        "ran": report.ran,
    })
}

pub fn encode_category_total(total: &CategoryTotal) -> Value {
    json!({
        "category": total.category.as_str(),
        "findings": total.findings,
        "bytes": decimal_bytes(total.bytes),
        "unmeasured": total.unmeasured,
        "nested": total.nested,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::models::{AlertKind, EntryKind, NotEntered};

    #[test]
    fn whole_percentages_are_written_as_javascript_writes_them() {
        let alert = Alert {
            filesystem_id: "root".into(),
            kind: AlertKind::LowSpace,
            used_percent: 91.0,
            threshold_percent: 87.5,
            message: "full".into(),
        };
        assert_eq!(
            encode_alert(&alert).to_string(),
            r#"{"filesystemId":"root","kind":"low-space","usedPercent":91,"thresholdPercent":87.5,"message":"full"}"#
        );
    }

    #[test]
    fn a_path_that_is_not_utf8_has_no_utf8_field() {
        assert_eq!(
            encode_raw_path(&RawPath::from_bytes(b"/a\xff".to_vec())).get("utf8"),
            None
        );
        assert_eq!(
            encode_raw_path(&RawPath::from_utf8("/a")).to_string(),
            r#"{"bytesBase64":"L2E=","display":"/a","utf8":"/a"}"#
        );
    }

    #[test]
    fn an_entry_keeps_field_order_and_drops_what_nobody_knows() {
        let entry = IndexedEntry {
            id: "7".into(),
            parent_id: None,
            path: RawPath::from_utf8("/a"),
            kind: EntryKind::Directory,
            device: u64::MAX,
            inode: 2,
            mount_id: "1".into(),
            link_count: 1,
            apparent_bytes: 0,
            allocated_bytes: 4096,
            owner_id: 0,
            modified_nanoseconds: -1,
            shared: false,
            child_entries: None,
            not_entered: Some(NotEntered::Permission),
            broken: None,
        };
        let encoded = encode_indexed_entry(&entry);
        let keys: Vec<_> = encoded.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "id",
                "path",
                "kind",
                "device",
                "inode",
                "mountId",
                "linkCount",
                "apparentBytes",
                "allocatedBytes",
                "ownerId",
                "modifiedNanoseconds",
                "shared",
                "notEntered"
            ]
        );
        assert_eq!(encoded["device"], "18446744073709551615");
        assert_eq!(encoded["modifiedNanoseconds"], "0");
        assert_eq!(encoded["notEntered"], "permission");
    }
}
