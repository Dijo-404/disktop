use disktop_core::domain::actions::{
    ActionOperation, ActionPermission, ActionPlan, EntryFingerprint, PlannedEntry,
    SourceDisposition, SubtreeManifest, is_expired, publishes_output, reversibility_of,
};
use disktop_core::domain::managers::{
    ManagerActionId, ManagerCount, ManagerItem, ManagerPreview, ManagerPrivilege, ManagerScope,
    ManagerScopeInput, manager_scope,
};
use disktop_core::domain::models::EntryKind;
use disktop_core::domain::paths::RawPath;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::PlanStore;
use disktop_core::{Error, Result};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

use crate::files::{create_private_directory, write_file_atomically};
use crate::records::{
    MAX_RECORD_BYTES, PRIVATE_FILE_MODE, failed, is_safe_id, list, number, optional, path,
    read_record, record_file, record_ids, remove_record, text,
};

pub const PLAN_VERSION: u64 = 2;
const MAX_EXPIRY_MILLISECONDS: i64 = 1440 * 60_000;

pub struct FilePlanStore {
    directory: PathBuf,
}

impl FilePlanStore {
    pub fn new(state_directory: &Path) -> Self {
        Self {
            directory: state_directory.join("plans"),
        }
    }

    fn read(&self, id: &str) -> Option<ActionPlan> {
        decode_plan(&read_record(&self.directory, id)?).filter(|plan| plan.id == id)
    }
}

impl PlanStore for FilePlanStore {
    fn save(&self, plan: &ActionPlan) -> Result<()> {
        if !is_safe_id(&plan.id) {
            return Err(Error::Invalid(
                "A plan ID names one file in the store and nothing else".into(),
            ));
        }
        let encoded = format!("{:#}\n", encode_plan(plan));
        if encoded.len() as u64 > MAX_RECORD_BYTES {
            return Err(Error::Invalid(format!(
                "A plan cannot exceed {MAX_RECORD_BYTES} bytes"
            )));
        }
        create_private_directory(&self.directory).map_err(failed(&self.directory))?;
        let target = record_file(&self.directory, &plan.id);
        write_file_atomically(&target, &encoded, PRIVATE_FILE_MODE, false)
            .map_err(failed(&target))?;
        Ok(())
    }

    fn get(&self, id: &str) -> Result<Option<ActionPlan>> {
        Ok(self.read(id))
    }

    fn list(&self) -> Result<Vec<ActionPlan>> {
        let ids = record_ids(&self.directory)?;
        let mut plans: Vec<ActionPlan> = ids.iter().filter_map(|id| self.read(id)).collect();
        plans.sort_by(|left, right| right.created_at.cmp(&left.created_at));
        Ok(plans)
    }

    fn prune(&self, now: Timestamp) -> Result<usize> {
        let mut removed = 0;
        for id in record_ids(&self.directory)? {
            if self.read(&id).is_some_and(|plan| is_expired(&plan, now)) {
                remove_record(&self.directory, &id)?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

fn encode_plan(plan: &ActionPlan) -> Value {
    let mut record = Map::new();
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            record.insert(key.into(), value);
        }
    };
    let decimal = |value: Option<u64>| value.map(|value| value.to_string().into());
    let bytes = |path: &Option<RawPath>| path.as_ref().map(|path| path.base64().into());
    let text = |value: &Option<String>| value.clone().map(Value::from);

    put("version", Some(PLAN_VERSION.into()));
    put("id", Some(plan.id.clone().into()));
    put("operation", Some(plan.operation.as_str().into()));
    put("createdAt", Some(plan.created_at.clone().into()));
    put("expiresAt", Some(plan.expires_at.clone().into()));
    put("providerId", Some(plan.provider_id.clone().into()));
    put("findingId", text(&plan.finding_id));
    put("scopeSummary", Some(plan.scope_summary.clone().into()));
    put("reversibility", Some(plan.reversibility.as_str().into()));
    put("permission", Some(plan.permission.as_str().into()));
    put("exactItemCount", decimal(plan.exact_item_count));
    put("selectedBytes", decimal(plan.selected_bytes));
    put(
        "entries",
        plan.entries
            .as_ref()
            .map(|entries| entries.iter().map(encode_entry).collect()),
    );
    put("manager", plan.manager.as_ref().map(encode_manager));
    put("regenerationCost", text(&plan.regeneration_cost));
    put("destination", bytes(&plan.destination));
    put(
        "sourceDisposition",
        plan.source_disposition.map(|kept| kept.as_str().into()),
    );
    put("keepPath", bytes(&plan.keep_path));
    put("ruleHash", text(&plan.rule_hash));
    put("warnings", Some(plan.warnings.clone().into()));
    record.into()
}

fn encode_entry(entry: &PlannedEntry) -> Value {
    let expected = &entry.expected;
    let mut record = json!({
        "path": entry.path.base64(),
        "expected": {
            "device": expected.device.to_string(),
            "inode": expected.inode.to_string(),
            "mountId": expected.mount_id,
            "kind": expected.kind.as_str(),
            "apparentBytes": expected.apparent_bytes.to_string(),
            "modifiedNanoseconds": expected.modified_nanoseconds.to_string(),
        },
        "reviewedBytes": entry.reviewed_bytes.to_string(),
    });
    if let Some(subtree) = &entry.subtree {
        record["subtree"] =
            json!({ "entries": subtree.entries.to_string(), "digest": subtree.digest });
    }
    record
}

fn encode_manager(scope: &ManagerScope) -> Value {
    let items: Vec<Value> = scope
        .items
        .iter()
        .map(|item| {
            let mut record = json!({ "id": item.id });
            if let Some(bytes) = item.bytes {
                record["bytes"] = bytes.to_string().into();
            }
            record
        })
        .collect();
    let mut record = json!({
        "action": scope.action.as_str(),
        "parameters": scope.parameters,
        "items": items,
        "count": match scope.count {
            ManagerCount::Exact(count) => json!({ "kind": "exact", "value": count.to_string() }),
            ManagerCount::Estimated(count) => {
                json!({ "kind": "estimated", "value": count.to_string() })
            }
            ManagerCount::Unknown => json!({ "kind": "unknown" }),
        },
    });
    if let Some(bytes) = scope.estimated_bytes {
        record["estimatedBytes"] = bytes.to_string().into();
    }
    record["preview"] = scope.preview.as_str().into();
    record
}

fn decode_plan(document: &Value) -> Option<ActionPlan> {
    let record = document.as_object()?;
    let field = |key: &str| text(record.get(key));
    let has = |key: &str| record.contains_key(key);
    if record.get("version")?.as_u64() != Some(PLAN_VERSION) {
        return None;
    }
    let operation = ActionOperation::parse(&field("operation")?)?;
    let source_disposition = optional(record, "sourceDisposition", |value| {
        SourceDisposition::parse(value?.as_str()?)
    })?;
    if publishes_output(operation) != source_disposition.is_some()
        || publishes_output(operation) != has("destination")
        || (operation == ActionOperation::DedupHardlink) != has("keepPath")
        || (operation == ActionOperation::Manager) != has("manager")
        || (operation == ActionOperation::Manager) == has("entries")
    {
        return None;
    }

    let created_at = instant(record.get("createdAt"))?;
    let expires_at = instant(record.get("expiresAt"))?;
    let window = expires_at.1.millis() - created_at.1.millis();
    if !(1..=MAX_EXPIRY_MILLISECONDS).contains(&window) {
        return None;
    }

    let exact_item_count = optional(record, "exactItemCount", number)?;
    let selected_bytes = optional(record, "selectedBytes", number)?;
    let manager = optional(record, "manager", decode_manager)?;
    let entries = optional(record, "entries", |value| list(value, decode_entry))?;
    if let Some(scope) = &manager {
        let exact = match scope.count {
            ManagerCount::Exact(count) => Some(count),
            _ => None,
        };
        if selected_bytes != scope.estimated_bytes || exact_item_count != exact {
            return None;
        }
    }
    if let Some(entries) = &entries {
        let total = entries.iter().fold(0_u64, |total, entry| {
            total.saturating_add(entry.reviewed_bytes)
        });
        if entries.is_empty()
            || selected_bytes != Some(total)
            || exact_item_count.is_some_and(|count| count != entries.len() as u64)
        {
            return None;
        }
    }

    Some(ActionPlan {
        id: field("id")?,
        operation,
        created_at: created_at.0,
        expires_at: expires_at.0,
        provider_id: field("providerId")?,
        finding_id: optional(record, "findingId", text)?,
        scope_summary: field("scopeSummary")?,
        reversibility: reversibility_of(operation, source_disposition),
        permission: match &manager {
            Some(scope) if scope.privilege == ManagerPrivilege::Root => {
                ActionPermission::ManagerPrivilege
            }
            _ => ActionPermission::User,
        },
        exact_item_count,
        selected_bytes,
        entries,
        manager_scope: manager.as_ref().map(ManagerScope::describe),
        manager,
        regeneration_cost: optional(record, "regenerationCost", text)?,
        destination: optional(record, "destination", path)?,
        source_disposition,
        keep_path: optional(record, "keepPath", path)?,
        rule_hash: optional(record, "ruleHash", digest)?,
        warnings: optional(record, "warnings", |value| list(value, text))?.unwrap_or_default(),
    })
}

fn decode_entry(value: Option<&Value>) -> Option<PlannedEntry> {
    let record = value?.as_object()?;
    let expected = record.get("expected")?.as_object()?;
    Some(PlannedEntry {
        path: path(record.get("path"))?,
        expected: EntryFingerprint {
            device: number(expected.get("device"))?,
            inode: number(expected.get("inode"))?,
            mount_id: text(expected.get("mountId"))?,
            kind: EntryKind::parse(expected.get("kind")?.as_str()?)
                .filter(|kind| *kind != EntryKind::Other)?,
            apparent_bytes: number(expected.get("apparentBytes"))?,
            modified_nanoseconds: nanoseconds(expected.get("modifiedNanoseconds"))?,
        },
        reviewed_bytes: number(record.get("reviewedBytes"))?,
        subtree: optional(record, "subtree", |value| {
            let subtree = value?.as_object()?;
            Some(SubtreeManifest {
                entries: number(subtree.get("entries"))?,
                digest: digest(subtree.get("digest"))?,
            })
        })?,
    })
}

fn decode_manager(value: Option<&Value>) -> Option<ManagerScope> {
    const KEYS: [&str; 6] = [
        "action",
        "parameters",
        "items",
        "count",
        "estimatedBytes",
        "preview",
    ];
    let record = value?.as_object()?;
    if !has_only(record, &KEYS) {
        return None;
    }
    let count = record.get("count")?.as_object()?;
    let counted = || number(count.get("value"));
    manager_scope(ManagerScopeInput {
        action: ManagerActionId::parse(record.get("action")?.as_str()?)?,
        parameters: record
            .get("parameters")?
            .as_object()?
            .iter()
            .map(|(key, value)| Some((key.clone(), text(Some(value))?)))
            .collect::<Option<_>>()?,
        items: list(record.get("items"), |value| {
            let item = value?.as_object()?;
            has_only(item, &["id", "bytes"]).then_some(())?;
            Some(ManagerItem {
                id: text(item.get("id"))?,
                bytes: optional(item, "bytes", number)?,
            })
        })?,
        count: match count.get("kind")?.as_str()? {
            "exact" => ManagerCount::Exact(counted()?),
            "estimated" => ManagerCount::Estimated(counted()?),
            "unknown" => ManagerCount::Unknown,
            _ => return None,
        },
        estimated_bytes: optional(record, "estimatedBytes", number)?,
        preview: ManagerPreview::parse(record.get("preview")?.as_str()?)?,
    })
    .ok()
}

fn has_only(record: &Map<String, Value>, keys: &[&str]) -> bool {
    record.keys().all(|key| keys.contains(&key.as_str()))
}

fn instant(value: Option<&Value>) -> Option<(String, Timestamp)> {
    let stored = text(value)?;
    let at = Timestamp::parse_iso(&stored)
        .filter(|_| stored.ends_with('Z') && stored.len() <= "2026-10-01T09:00:00.000Z".len())?;
    Some((stored, at))
}

fn nanoseconds(value: Option<&Value>) -> Option<i128> {
    let stored = value?.as_str()?;
    let nanoseconds: i128 = stored.parse().ok()?;
    (nanoseconds.to_string() == stored).then_some(nanoseconds)
}

fn digest(value: Option<&Value>) -> Option<String> {
    text(value).filter(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::testing::{make_pipe, names};
    use disktop_core::domain::actions::{PlanInput, Reversibility, build_plan};
    use std::fs::{self, File};
    use std::os::unix::fs::{MetadataExt, symlink};
    use tempfile::{TempDir, tempdir};

    const RELEASED: [(&str, &str); 4] = [
        ("plan-move", include_str!("../fixtures/plan-move.json")),
        (
            "plan-hardlink",
            include_str!("../fixtures/plan-hardlink.json"),
        ),
        (
            "plan-manager",
            include_str!("../fixtures/plan-manager.json"),
        ),
        (
            "plan-journal",
            include_str!("../fixtures/plan-journal.json"),
        ),
    ];

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_iso(text).unwrap()
    }

    fn plan() -> ActionPlan {
        build_plan(PlanInput {
            operation: ActionOperation::Trash,
            provider_id: "cache.language".into(),
            finding_id: Some("cache.language:pip".into()),
            scope_summary: "1 directory under ~/.cache".into(),
            created_at: at("2026-10-01T09:00:00.000Z"),
            expiry_minutes: 60,
            entries: vec![PlannedEntry {
                path: RawPath::from_bytes(b"/home/example/\xff\xfe.b"),
                expected: EntryFingerprint {
                    device: 66306,
                    inode: 1_179_651,
                    mount_id: "29".into(),
                    kind: EntryKind::Directory,
                    apparent_bytes: 4096,
                    modified_nanoseconds: -1_000_000_001,
                },
                subtree: None,
                reviewed_bytes: 41_943_040,
            }],
            manager: None,
            regeneration_cost: None,
            destination: None,
            source_disposition: None,
            keep_path: None,
            rule_hash: None,
            warnings: vec![],
            id: None,
        })
        .unwrap()
    }

    fn store() -> (TempDir, FilePlanStore) {
        let root = tempdir().unwrap();
        let store = FilePlanStore::new(root.path());
        (root, store)
    }

    fn edited(source: &str, edit: impl Fn(&mut Value)) -> Option<ActionPlan> {
        let mut document: Value = serde_json::from_str(source).unwrap();
        edit(&mut document);
        decode_plan(&document)
    }

    #[test]
    fn plans_written_by_1_0_0_are_read_and_written_byte_for_byte() {
        let (root, store) = store();
        fs::create_dir(root.path().join("plans")).unwrap();
        for (id, source) in RELEASED {
            let file = record_file(&store.directory, id);
            fs::write(&file, source).unwrap();
            let plan = store.get(id).unwrap().unwrap();
            fs::remove_file(&file).unwrap();
            store.save(&plan).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), source);
        }
        let plan = store.get("plan-move").unwrap().unwrap();
        assert_eq!(plan.destination.unwrap().bytes(), b"/m\xff\xfe");
        assert_eq!(
            plan.entries.unwrap()[0].subtree.as_ref().unwrap().entries,
            12
        );
        let plan = store.get("plan-manager").unwrap().unwrap();
        assert_eq!(
            plan.manager_scope,
            Some(format!("docker container rm -- {}", "c".repeat(64)))
        );
    }

    #[test]
    fn a_stored_plan_comes_back_exactly_and_privately() {
        let (root, store) = store();
        let saved = plan();
        store.save(&saved).unwrap();
        assert_eq!(store.get(&saved.id).unwrap(), Some(saved.clone()));
        let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
        assert_eq!(mode(&root.path().join("plans")), 0o700);
        assert_eq!(mode(&record_file(&store.directory, &saved.id)), 0o600);
    }

    #[test]
    fn a_missing_directory_is_empty_but_a_broken_one_is_an_error() {
        let (root, store) = store();
        let now = at("2026-10-01T09:00:00.000Z");
        assert_eq!(store.list().unwrap(), []);
        assert_eq!(store.prune(now).unwrap(), 0);
        assert_eq!(store.get("plan-does-not-exist").unwrap(), None);
        fs::write(root.path().join("plans"), "not a directory").unwrap();
        assert!(store.list().is_err());
        assert!(store.prune(now).is_err());
    }

    #[test]
    fn an_id_names_one_file_in_the_store_and_nothing_else() {
        let (root, store) = store();
        for id in ["../escape", "plans/../../etc/passwd", "", ".", "..", "a/b"] {
            assert_eq!(store.get(id).unwrap(), None, "{id}");
            let refused = store.save(&ActionPlan {
                id: id.into(),
                ..plan()
            });
            assert!(refused.unwrap_err().to_string().contains("plan ID"));
        }
        assert!(names(root.path()).is_empty());
    }

    #[test]
    fn a_reviewed_plan_is_never_replaced() {
        let (_root, store) = store();
        let saved = plan();
        store.save(&saved).unwrap();
        let changed = ActionPlan {
            scope_summary: "a different selection".into(),
            ..saved.clone()
        };
        assert!(store.save(&changed).is_err());
        assert_eq!(names(&store.directory), [format!("{}.json", saved.id)]);
        assert_eq!(store.get(&saved.id).unwrap(), Some(saved));
    }

    #[test]
    fn pruning_removes_only_expired_plans_of_its_own() {
        let (root, store) = store();
        let current = plan();
        let old = |id: &str| ActionPlan {
            id: id.into(),
            created_at: "2026-09-01T09:00:00.000Z".into(),
            expires_at: "2026-09-01T10:00:00.000Z".into(),
            ..plan()
        };
        store.save(&current).unwrap();
        store.save(&old("plan-old")).unwrap();
        store.save(&old("plan-forged")).unwrap();
        let forged = record_file(&store.directory, "plan-forged");
        let mut document: Value =
            serde_json::from_str(&fs::read_to_string(&forged).unwrap()).unwrap();
        document["id"] = "../outside".into();
        fs::write(&forged, document.to_string()).unwrap();
        fs::write(root.path().join("outside.json"), "keep this").unwrap();

        assert_eq!(store.get("plan-forged").unwrap(), None);
        let ids: Vec<String> = store.list().unwrap().into_iter().map(|p| p.id).collect();
        assert_eq!(ids, [current.id.as_str(), "plan-old"]);
        assert_eq!(store.prune(at("2026-10-01T09:30:00.000Z")).unwrap(), 1);
        assert_eq!(store.list().unwrap(), [current]);
        assert_eq!(
            fs::read_to_string(root.path().join("outside.json")).unwrap(),
            "keep this"
        );
    }

    #[test]
    fn pipes_links_and_oversized_files_are_skipped() {
        let (_root, store) = store();
        let saved = plan();
        store.save(&saved).unwrap();
        let file = |id: &str| record_file(&store.directory, id);
        make_pipe(&file("pipe"));
        symlink(file(&saved.id), file("link")).unwrap();
        fs::write(file("future"), "{\"version\":99}\n").unwrap();
        File::create(file("large"))
            .unwrap()
            .set_len(MAX_RECORD_BYTES + 1)
            .unwrap();
        for id in ["pipe", "link", "future", "large"] {
            assert_eq!(store.get(id).unwrap(), None, "{id}");
        }
        assert_eq!(store.list().unwrap(), [saved]);
    }

    #[test]
    fn reversibility_and_permission_are_derived_never_believed() {
        let source = encode_plan(&ActionPlan {
            operation: ActionOperation::Permanent,
            ..plan()
        })
        .to_string();
        let read = edited(&source, |document| {
            document["reversibility"] = "undo-from-trash".into();
        });
        assert_eq!(read.unwrap().reversibility, Reversibility::Irreversible);
        let read = edited(RELEASED[0].1, |document| {
            document["sourceDisposition"] = "permanent".into();
        });
        assert_eq!(read.unwrap().reversibility, Reversibility::Irreversible);
        let read = edited(RELEASED[3].1, |document| {
            document["permission"] = "user".into();
        });
        assert_eq!(read.unwrap().permission, ActionPermission::ManagerPrivilege);
    }

    #[test]
    fn a_plan_that_cannot_vouch_for_itself_is_not_read() {
        let trash = encode_plan(&plan()).to_string();
        let [moved, hardlink, manager, _] = RELEASED.map(|(_, source)| source);
        for (source, pointer, value) in [
            (trash.as_str(), "/version", json!(1)),
            (&trash, "/operation", json!("obliterate")),
            (&trash, "/operation", json!("manager")),
            (&trash, "/operation", json!("move")),
            (&trash, "/createdAt", json!("yesterday")),
            (&trash, "/expiresAt", json!("never")),
            (&trash, "/expiresAt", json!("2026-10-01T12:00:00+02:00")),
            (&trash, "/expiresAt", json!("2026-10-01T08:00:00.000Z")),
            (&trash, "/expiresAt", json!("2026-10-03T09:00:00.000Z")),
            (&trash, "/entries", json!(null)),
            (&trash, "/entries", json!([])),
            (&trash, "/entries/0/path", json!("not base64")),
            (&trash, "/entries/0/expected/kind", json!("socket")),
            (&trash, "/entries/0/expected/kind", json!("other")),
            (&trash, "/entries/0/expected/inode", json!(7)),
            (&trash, "/selectedBytes", json!("999999999999")),
            (&trash, "/exactItemCount", json!("7")),
            (&trash, "/warnings", json!([1])),
            (moved, "/sourceDisposition", json!("shred")),
            (moved, "/operation", json!("trash")),
            (moved, "/ruleHash", json!("not-a-hash")),
            (
                moved,
                "/entries/0/subtree",
                json!({ "entries": "1", "digest": "not-hex" }),
            ),
            (hardlink, "/operation", json!("trash")),
            (manager, "/manager/items/0/id", json!("--all")),
            (manager, "/manager/action", json!("docker.system-prune")),
            (manager, "/manager/parameters", json!({ "keepBytes": "1" })),
            (manager, "/manager/count/kind", json!("many")),
            (manager, "/manager/preview", json!("guessed")),
            (manager, "/selectedBytes", json!("999")),
            (manager, "/exactItemCount", json!("9")),
        ] {
            assert!(edited(source, |_| ()).is_some());
            let read = edited(source, |document| {
                *document.pointer_mut(pointer).unwrap() = value.clone();
            });
            assert_eq!(read, None, "{pointer} = {value}");
        }
        for (source, key) in [
            (trash.as_str(), "entries"),
            (&trash, "selectedBytes"),
            (moved, "destination"),
            (moved, "sourceDisposition"),
            (hardlink, "keepPath"),
            (manager, "manager"),
        ] {
            let read = edited(source, |document| {
                document.as_object_mut().unwrap().remove(key);
            });
            assert_eq!(read, None, "without {key}");
        }
        for (parent, key) in [
            ("", "entries"),
            ("/manager", "commands"),
            ("/manager/items/0", "name"),
        ] {
            let read = edited(manager, |document| {
                document.pointer_mut(parent).unwrap()[key] = json!([]);
            });
            assert_eq!(read, None, "manager with {key}");
        }
    }
}
