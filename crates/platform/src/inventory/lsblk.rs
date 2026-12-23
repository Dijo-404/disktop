use std::collections::BTreeMap;

use disktop_core::domain::models::{Bytes, DeviceKind, Warning};
use disktop_core::domain::paths::sanitize_text;
use serde_json::Value;

use super::mountinfo::{parse_decimal, parse_device_number};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockDevice {
    pub name: String,
    pub kernel_name: String,
    pub r#type: String,
    pub size_bytes: Bytes,
    pub rotational: Option<bool>,
    pub removable: bool,
    pub model: Option<String>,
    pub transport: Option<String>,
    pub device_number: Option<(u32, u32)>,
    pub parent_names: Vec<String>,
    pub path: Option<String>,
    pub filesystem_type: Option<String>,
    pub filesystem_uuid: Option<String>,
    pub label: Option<String>,
    pub partition_type: Option<String>,
    pub mount_point: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LsblkResult {
    pub devices: Vec<BlockDevice>,
    pub warnings: Vec<Warning>,
}

pub const LSBLK_ARGUMENTS: [&str; 5] = [
    "--all",
    "--json",
    "--bytes",
    "--output",
    "NAME,KNAME,PATH,TYPE,SIZE,ROTA,RM,MODEL,TRAN,MAJ:MIN,PKNAME,FSTYPE,UUID,LABEL,PARTTYPE,MOUNTPOINT",
];

pub fn parse_lsblk(source: &str) -> LsblkResult {
    let refused = |code: &str, message: &str| LsblkResult {
        devices: Vec::new(),
        warnings: vec![Warning::new(code, message)],
    };
    let Ok(document) = serde_json::from_str::<Value>(source) else {
        return refused(
            "lsblk-invalid-json",
            "lsblk did not produce readable JSON; no block topology is available.",
        );
    };
    let Some(rows) = document["blockdevices"].as_array() else {
        return refused(
            "lsblk-unexpected-shape",
            "lsblk JSON has no blockdevices array; no block topology is available.",
        );
    };

    let mut result = LsblkResult::default();
    let mut positions: BTreeMap<String, usize> = BTreeMap::new();
    let mut pending: Vec<(&Value, Option<String>)> =
        rows.iter().rev().map(|row| (row, None)).collect();
    while let Some((row, parent)) = pending.pop() {
        if !row.is_object() {
            continue;
        }
        let Some(name) = text(&row["name"]) else {
            result.warnings.push(Warning::new(
                "lsblk-unnamed-device",
                "An lsblk row has no name and was skipped.",
            ));
            continue;
        };
        let kernel_name = text(&row["kname"]).unwrap_or_else(|| name.clone());
        if let Some(children) = row["children"].as_array() {
            pending.extend(
                children
                    .iter()
                    .rev()
                    .map(|child| (child, Some(kernel_name.clone()))),
            );
        }
        let Some(size_bytes) = exact_bytes(&row["size"]) else {
            result.warnings.push(Warning::new(
                "lsblk-unreadable-size",
                format!("lsblk reported a size for {name} that cannot be represented exactly; the device is omitted rather than rounded."),
            ));
            continue;
        };
        let mut parent_names = Vec::new();
        add_names(
            &mut parent_names,
            text(&row["pkname"]).into_iter().chain(parent),
        );
        if let Some(position) = positions.get(&kernel_name) {
            add_names(&mut result.devices[*position].parent_names, parent_names);
            continue;
        }
        positions.insert(kernel_name.clone(), result.devices.len());
        result.devices.push(BlockDevice {
            name,
            kernel_name,
            r#type: text(&row["type"]).unwrap_or_else(|| "unknown".into()),
            size_bytes,
            rotational: tristate(&row["rota"]),
            removable: tristate(&row["rm"]).unwrap_or(false),
            model: text(&row["model"]),
            transport: text(&row["tran"]),
            device_number: row["maj:min"].as_str().and_then(parse_device_number),
            parent_names,
            path: text(&row["path"]),
            filesystem_type: text(&row["fstype"]),
            filesystem_uuid: text(&row["uuid"]),
            label: text(&row["label"]),
            partition_type: text(&row["parttype"]).map(|kind| kind.to_lowercase()),
            mount_point: text(&row["mountpoint"]),
        });
    }
    result
}

fn add_names(names: &mut Vec<String>, more: impl IntoIterator<Item = String>) {
    for name in more {
        if !names.contains(&name) {
            names.push(name);
        }
    }
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(sanitize_text)
}

fn tristate(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        Value::String(text) if text == "1" => Some(true),
        Value::String(text) if text == "0" => Some(false),
        Value::Number(number) => match number.as_u64() {
            Some(1) => Some(true),
            Some(0) => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn exact_bytes(value: &Value) -> Option<Bytes> {
    match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => parse_decimal(text),
        _ => None,
    }
}

pub fn is_memory_backed_device(device: &BlockDevice) -> bool {
    ["zram", "ram"].iter().any(|prefix| {
        device
            .kernel_name
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

pub fn device_kind_of(device: &BlockDevice) -> DeviceKind {
    match device.rotational {
        None => DeviceKind::Unknown,
        Some(true) => DeviceKind::Hdd,
        Some(false) => DeviceKind::Ssd,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> LsblkResult {
        parse_lsblk(&json!({ "blockdevices": [
            { "name": "nvme0n1", "kname": "nvme0n1", "type": "disk", "size": 1000204886016u64, "rota": false, "rm": false,
              "model": "Example NVMe 1TB", "tran": "nvme", "maj:min": "259:0", "pkname": null,
              "children": [
                { "name": "nvme0n1p1", "type": "part", "size": 536870912, "pkname": "nvme0n1" },
                { "name": "nvme0n1p2", "type": "part", "size": 999667990528u64, "pkname": "nvme0n1" },
              ] },
            { "name": "sda", "type": "disk", "size": 4000787030016u64, "rota": true, "maj:min": "8:0" },
            { "name": "loop0", "type": "loop", "size": 129654784, "rota": false },
        ] }).to_string())
    }

    #[test]
    fn the_nested_tree_flattens_to_one_row_per_device() {
        let LsblkResult { devices, warnings } = sample();
        assert_eq!(warnings, []);
        let names: Vec<_> = devices.iter().map(|device| device.name.as_str()).collect();
        assert_eq!(names, ["nvme0n1", "nvme0n1p1", "nvme0n1p2", "sda", "loop0"]);
        assert_eq!(devices[0].size_bytes, 1_000_204_886_016);
        assert_eq!(devices[0].device_number, Some((259, 0)));
        assert_eq!(devices[1].parent_names, ["nvme0n1"]);
        assert_eq!(device_kind_of(&devices[0]), DeviceKind::Ssd);
        assert_eq!(device_kind_of(&devices[3]), DeviceKind::Hdd);
    }

    #[test]
    fn booleans_are_read_in_every_spelling_and_absence_is_unknown() {
        for (rota, kind) in [
            ("null", DeviceKind::Unknown),
            ("\"1\"", DeviceKind::Hdd),
            ("1", DeviceKind::Hdd),
            ("\"0\"", DeviceKind::Ssd),
            ("2", DeviceKind::Unknown),
        ] {
            let source = format!(
                r#"{{"blockdevices":[{{"name":"vda","type":"disk","size":"8","rota":{rota},"rm":{rota}}}]}}"#
            );
            let device = &parse_lsblk(&source).devices[0];
            assert_eq!(device_kind_of(device), kind, "{rota}");
            assert_eq!(device.removable, kind == DeviceKind::Hdd);
        }
    }

    #[test]
    fn sizes_are_exact_or_refused() {
        for (size, expected) in [
            ("9007199254740993", Some(9_007_199_254_740_993)),
            ("\"9007199254740993\"", Some(9_007_199_254_740_993)),
            ("1e3", None),
            ("-1", None),
            ("1.5", None),
            ("\"01\"", None),
            ("null", None),
        ] {
            let source =
                format!(r#"{{"blockdevices":[{{"name":"huge","type":"disk","size":{size}}}]}}"#);
            let result = parse_lsblk(&source);
            assert_eq!(
                result.devices.first().map(|device| device.size_bytes),
                expected,
                "{size}"
            );
            assert_eq!(
                result.warnings.first().map(|warning| warning.code.as_str()),
                expected.is_none().then_some("lsblk-unreadable-size")
            );
        }
    }

    #[test]
    fn unusable_output_invents_no_topology() {
        for (source, code) in [
            ("not json", "lsblk-invalid-json"),
            ("{}", "lsblk-unexpected-shape"),
            ("[]", "lsblk-unexpected-shape"),
            (r#"{"blockdevices":[{"size":1}]}"#, "lsblk-unnamed-device"),
        ] {
            let result = parse_lsblk(source);
            assert_eq!(result.devices, []);
            assert_eq!(result.warnings[0].code, code);
        }
    }

    #[test]
    fn a_shared_node_is_emitted_once_with_all_its_parents() {
        let child = json!({ "name": "friendly-name", "kname": "dm-0", "type": "crypt", "size": 1 });
        let result = parse_lsblk(
            &json!({ "blockdevices": [
                { "name": "disk-a", "kname": "sda", "type": "disk", "size": 2, "children": [child] },
                { "name": "disk-b", "kname": "sdb", "type": "disk", "size": 2, "children": [child] },
            ] })
            .to_string(),
        );
        let shared: Vec<_> = result
            .devices
            .iter()
            .filter(|device| device.kernel_name == "dm-0")
            .collect();
        assert_eq!(shared.len(), 1);
        assert_eq!(shared[0].parent_names, ["sda", "sdb"]);
    }

    #[test]
    fn memory_backed_devices_are_recognised_by_kernel_name() {
        let mut device = sample().devices.remove(0);
        for (name, expected) in [
            ("zram0", true),
            ("ram12", true),
            ("zram", false),
            ("rama", false),
            ("sda", false),
        ] {
            device.kernel_name = name.into();
            assert_eq!(is_memory_backed_device(&device), expected, "{name}");
        }
    }
}
