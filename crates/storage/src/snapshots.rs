use disktop_core::domain::models::{ScanCompleteness, Warning};
use disktop_core::domain::paths::RawPath;
use disktop_core::ports::scan::Accounting;
use disktop_core::ports::snapshots::{
    DirectorySummary, RetentionLimits, SNAPSHOT_VERSION, SnapshotScope, SnapshotStore,
    SnapshotSummary, SnapshotTotals,
};
use disktop_core::{Error, Result};
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::files::{create_private_directory, write_file_atomically};
use crate::records::{
    PRIVATE_FILE_MODE, failed, is_safe_id, list, number, optional, path, read_record, record_file,
    record_ids, remove_record, text,
};

pub struct FileSnapshotStore {
    directory: PathBuf,
}

impl FileSnapshotStore {
    pub fn new(data_directory: &Path) -> Self {
        Self {
            directory: data_directory.join("snapshots"),
        }
    }

    fn read(&self, id: &str) -> Option<SnapshotSummary> {
        decode_snapshot(&read_record(&self.directory, id)?).filter(|snapshot| snapshot.id == id)
    }

    fn file_bytes(&self, id: &str) -> Result<u64> {
        let file = record_file(&self.directory, id);
        match fs::metadata(&file) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
            facts => Ok(facts.map_err(failed(&file))?.len()),
        }
    }
}

impl SnapshotStore for FileSnapshotStore {
    fn save(&self, snapshot: &SnapshotSummary) -> Result<()> {
        if !is_safe_id(&snapshot.id) {
            return Err(Error::Invalid(
                "A snapshot ID names one file in the store and nothing else".into(),
            ));
        }
        create_private_directory(&self.directory).map_err(failed(&self.directory))?;
        let target = record_file(&self.directory, &snapshot.id);
        let encoded = format!("{:#}\n", encode_snapshot(snapshot));
        write_file_atomically(&target, &encoded, PRIVATE_FILE_MODE, true).map_err(failed(&target))
    }

    fn list(&self) -> Result<Vec<SnapshotSummary>> {
        let ids = record_ids(&self.directory)?;
        let mut snapshots: Vec<SnapshotSummary> =
            ids.iter().filter_map(|id| self.read(id)).collect();
        snapshots.sort_by(|left, right| right.scanned_at.cmp(&left.scanned_at));
        Ok(snapshots)
    }

    fn get(&self, id: &str) -> Result<Option<SnapshotSummary>> {
        Ok(self.read(id))
    }

    fn prune(&self, limits: &RetentionLimits) -> Result<usize> {
        let mut kept: Vec<String> = self.list()?.into_iter().map(|kept| kept.id).collect();
        let mut doomed = kept.split_off(kept.len().min(limits.keep_latest.max(1)));

        if let Some(max_bytes) = limits.max_bytes {
            let mut used = 0_u64;
            for id in &kept {
                used = used.saturating_add(self.file_bytes(id)?);
            }
            while used > max_bytes && kept.len() > 1 {
                let Some(oldest) = kept.pop() else { break };
                used = used.saturating_sub(self.file_bytes(&oldest)?);
                doomed.push(oldest);
            }
        }

        for id in &doomed {
            remove_record(&self.directory, id)?;
        }
        Ok(doomed.len())
    }
}

fn encode_paths(paths: &[RawPath]) -> Vec<String> {
    paths.iter().map(RawPath::base64).collect()
}

fn encode_snapshot(snapshot: &SnapshotSummary) -> Value {
    let SnapshotSummary {
        scope,
        totals,
        completeness,
        ..
    } = snapshot;
    let mut stored_scope = json!({
        "roots": encode_paths(&scope.roots),
        "excludes": encode_paths(&scope.excludes),
        "accounting": scope.accounting.as_str(),
        "crossFilesystems": scope.cross_filesystems,
    });
    if let Some(depth) = &scope.max_depth {
        stored_scope["maxDepth"] = depth.clone().into();
    }
    stored_scope["filesystems"] = scope.filesystems.clone().into();
    if let Some(entered) = scope.same_filesystem_mounts {
        stored_scope["sameFilesystemMounts"] = entered.into();
    }
    stored_scope["administrator"] = scope.administrator.into();

    let warnings: Vec<Value> = completeness
        .warnings
        .iter()
        .map(|warning| {
            let mut record = json!({ "code": warning.code, "message": warning.message });
            if let Some(path) = &warning.path {
                record["path"] = path.base64().into();
            }
            record
        })
        .collect();
    let directories: Vec<Value> = snapshot
        .directories
        .iter()
        .map(|entry| {
            json!({
                "path": entry.path.base64(),
                "allocatedBytes": entry.allocated_bytes.to_string(),
                "apparentBytes": entry.apparent_bytes.to_string(),
                "entries": entry.entries.to_string(),
            })
        })
        .collect();
    json!({
        "version": SNAPSHOT_VERSION,
        "id": snapshot.id,
        "scanId": snapshot.scan_id,
        "scannedAt": snapshot.scanned_at,
        "scope": stored_scope,
        "totals": {
            "allocatedBytes": totals.allocated_bytes.to_string(),
            "apparentBytes": totals.apparent_bytes.to_string(),
            "sharedBytes": totals.shared_bytes.to_string(),
        },
        "completeness": {
            "complete": completeness.complete,
            "scannedEntries": completeness.scanned_entries.to_string(),
            "inaccessibleDirectories": completeness.inaccessible_directories.to_string(),
            "excludedMounts": encode_paths(&completeness.excluded_mounts),
            "warnings": warnings,
        },
        "directories": directories,
    })
}

fn decode_snapshot(document: &Value) -> Option<SnapshotSummary> {
    if document.get("version")?.as_u64() != Some(SNAPSHOT_VERSION.into()) {
        return None;
    }
    let scope = document.get("scope")?.as_object()?;
    let totals = document.get("totals")?;
    let completeness = document.get("completeness")?;
    let boolean = |value: Option<&Value>| value?.as_bool();
    Some(SnapshotSummary {
        version: SNAPSHOT_VERSION,
        id: text(document.get("id"))?,
        scan_id: text(document.get("scanId"))?,
        scanned_at: text(document.get("scannedAt"))?,
        scope: SnapshotScope {
            roots: list(scope.get("roots"), path)?,
            excludes: list(scope.get("excludes"), path)?,
            accounting: Accounting::parse(scope.get("accounting")?.as_str()?)?,
            cross_filesystems: boolean(scope.get("crossFilesystems"))?,
            max_depth: optional(scope, "maxDepth", text)?,
            filesystems: list(scope.get("filesystems"), text)?,
            same_filesystem_mounts: optional(scope, "sameFilesystemMounts", boolean)?,
            administrator: optional(scope, "administrator", boolean)?.unwrap_or(false),
        },
        totals: SnapshotTotals {
            allocated_bytes: number(totals.get("allocatedBytes"))?,
            apparent_bytes: number(totals.get("apparentBytes"))?,
            shared_bytes: number(totals.get("sharedBytes"))?,
        },
        completeness: ScanCompleteness {
            complete: boolean(completeness.get("complete"))?,
            scanned_entries: number(completeness.get("scannedEntries"))?,
            inaccessible_directories: number(completeness.get("inaccessibleDirectories"))?,
            excluded_mounts: list(completeness.get("excludedMounts"), path)?,
            warnings: list(completeness.get("warnings"), |value| {
                let warning = value?.as_object()?;
                Some(Warning {
                    code: text(warning.get("code"))?,
                    message: text(warning.get("message"))?,
                    path: optional(warning, "path", path)?,
                })
            })?,
        },
        directories: list(document.get("directories"), |value| {
            let directory = value?;
            Some(DirectorySummary {
                path: path(directory.get("path"))?,
                allocated_bytes: number(directory.get("allocatedBytes"))?,
                apparent_bytes: number(directory.get("apparentBytes"))?,
                entries: number(directory.get("entries"))?,
            })
        })?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::testing::{make_pipe, names};
    use crate::records::MAX_RECORD_BYTES;
    use std::fs::File;
    use std::os::unix::fs::MetadataExt;
    use tempfile::{TempDir, tempdir};

    const RELEASED: &str = include_str!("../fixtures/snap-1-0-0.json");

    fn store() -> (TempDir, FileSnapshotStore) {
        let root = tempdir().unwrap();
        let store = FileSnapshotStore::new(root.path());
        (root, store)
    }

    fn snapshot(id: &str, day: u32) -> SnapshotSummary {
        SnapshotSummary {
            id: id.into(),
            scanned_at: format!("2026-09-{day:02}T00:00:00.000Z"),
            ..decode_snapshot(&serde_json::from_str(RELEASED).unwrap()).unwrap()
        }
    }

    fn ids(store: &FileSnapshotStore) -> Vec<String> {
        let snapshots = store.list().unwrap();
        snapshots.into_iter().map(|snapshot| snapshot.id).collect()
    }

    #[test]
    fn a_snapshot_written_by_1_0_0_is_read_as_an_ordinary_users_scan() {
        let (_root, store) = store();
        create_private_directory(&store.directory).unwrap();
        fs::write(record_file(&store.directory, "snap-1-0-0"), RELEASED).unwrap();
        let read = store.get("snap-1-0-0").unwrap().unwrap();
        assert!(!read.scope.administrator);
        assert_eq!(read.scope.same_filesystem_mounts, Some(true));
        assert_eq!(read.scope.max_depth.as_deref(), Some("6"));
        assert_eq!(read.totals.allocated_bytes, u64::MAX);
        assert_eq!(read.directories[0].path.bytes(), b"/b\xff\xfe");

        let mut expected: Value = serde_json::from_str(RELEASED).unwrap();
        expected["scope"]["administrator"] = false.into();
        assert_eq!(
            format!("{:#}", encode_snapshot(&read)),
            format!("{expected:#}")
        );
    }

    #[test]
    fn a_saved_snapshot_comes_back_exactly_and_privately() {
        let (root, store) = store();
        let mut saved = snapshot("snap-a", 1);
        saved.scope.administrator = true;
        saved.scope.max_depth = None;
        saved.scope.same_filesystem_mounts = None;
        store.save(&saved).unwrap();
        assert_eq!(store.get("snap-a").unwrap(), Some(saved));
        let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
        assert_eq!(mode(&root.path().join("snapshots")), 0o700);
        assert_eq!(mode(&record_file(&store.directory, "snap-a")), 0o600);

        store.save(&snapshot("snap-a", 2)).unwrap();
        assert_eq!(names(&store.directory), ["snap-a.json"]);
        assert_eq!(store.get("snap-a").unwrap(), Some(snapshot("snap-a", 2)));
    }

    #[test]
    fn a_missing_directory_is_empty_but_a_broken_one_is_an_error() {
        let (root, store) = store();
        let limits = RetentionLimits {
            keep_latest: 1,
            max_bytes: None,
        };
        assert_eq!(store.list().unwrap(), []);
        assert_eq!(store.prune(&limits).unwrap(), 0);
        fs::write(root.path().join("snapshots"), "not a directory").unwrap();
        assert!(store.list().is_err());
        assert!(store.prune(&limits).is_err());
    }

    #[test]
    fn an_id_that_tries_to_escape_reaches_nothing() {
        let (root, store) = store();
        for id in ["../../etc/passwd", "snap/../../x", "..", ""] {
            assert_eq!(store.get(id).unwrap(), None);
            assert!(store.save(&snapshot(id, 1)).is_err());
        }
        assert!(names(root.path()).is_empty());
    }

    #[test]
    fn retention_drops_the_oldest_and_never_the_newest() {
        let (_root, store) = store();
        let prune = |keep_latest, max_bytes| {
            let limits = RetentionLimits {
                keep_latest,
                max_bytes,
            };
            store.prune(&limits).unwrap()
        };
        let fill = || {
            for day in 1..=4 {
                store.save(&snapshot(&format!("snap-{day}"), day)).unwrap();
            }
        };
        fill();
        assert_eq!(prune(2, None), 2);
        assert_eq!(ids(&store), ["snap-4", "snap-3"]);
        assert_eq!(prune(0, None), 1);
        assert_eq!(ids(&store), ["snap-4"]);

        fill();
        let each = store.file_bytes("snap-1").unwrap();
        assert_eq!(prune(10, Some(each * 4)), 0);
        assert_eq!(prune(3, Some(each * 2)), 2);
        assert_eq!(ids(&store), ["snap-4", "snap-3"]);
        assert_eq!(prune(10, Some(1)), 1);
        assert_eq!(ids(&store), ["snap-4"]);
    }

    #[test]
    fn a_file_that_is_not_a_snapshot_is_skipped_and_never_directs_a_removal() {
        let (root, store) = store();
        store.save(&snapshot("snap-good", 3)).unwrap();
        let file = |id: &str| record_file(&store.directory, id);
        let write = |id: &str, pointer: &str, value: Value| {
            let mut document = encode_snapshot(&snapshot(id, 1));
            *document.pointer_mut(pointer).unwrap() = value;
            fs::write(file(id), document.to_string()).unwrap();
        };
        write("snap-future", "/version", json!(99));
        write("snap-forged", "/id", json!("../precious"));
        write("snap-mode", "/scope/accounting", json!("guessed"));
        write("snap-access", "/scope/administrator", json!("yes"));
        write("snap-total", "/totals/sharedBytes", json!("-1"));
        write("snap-list", "/directories", json!({}));
        fs::write(file("snap-broken"), "{ not json").unwrap();
        make_pipe(&file("snap-pipe"));
        File::create(file("snap-huge"))
            .unwrap()
            .set_len(MAX_RECORD_BYTES + 1)
            .unwrap();
        let victim = root.path().join("precious.json");
        fs::write(&victim, "{}").unwrap();

        assert_eq!(ids(&store), ["snap-good"]);
        let limits = RetentionLimits {
            keep_latest: 1,
            max_bytes: None,
        };
        assert_eq!(store.prune(&limits).unwrap(), 0);
        assert_eq!(fs::read_to_string(&victim).unwrap(), "{}");
    }
}
