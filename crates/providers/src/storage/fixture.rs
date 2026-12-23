use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use disktop_core::domain::findings::Finding;
use disktop_core::domain::models::{Capability, CapabilityStatus, EntryKind};
use disktop_core::domain::paths::RawPath;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::providers::{
    DiscoveryEnvironment, DiscoveryResult, FindingProvider, IndexEntries, IndexSearch,
    IndexSearchPort, OwnerUsageReading, PathFacts, PathProbe, ToolOutput, ToolPort,
};
use disktop_core::ports::scan::{EntryFilter, EntrySort};
use disktop_core::{CancelToken, Error, Result};

pub const USER: u64 = 1000;

struct Node {
    facts: PathFacts,
    text: String,
    link: Option<String>,
}

#[derive(Default)]
pub struct Tree {
    nodes: BTreeMap<String, Node>,
    denied: BTreeSet<String>,
}

impl Tree {
    fn insert(mut self, path: &str, kind: EntryKind, text: &str, link: Option<&str>) -> Self {
        if let Some((parent, _)) = path.rsplit_once('/')
            && !parent.is_empty()
            && !self.nodes.contains_key(parent)
        {
            self = self.dir(parent);
        }
        let facts = PathFacts {
            kind,
            apparent_bytes: text.len() as u64,
            allocated_bytes: text.len() as u64,
            owner_id: USER,
            modified_nanoseconds: 0,
            device: 1,
            inode: self.nodes.len() as u64 + 1,
            mount_id: "1".into(),
        };
        let node = Node {
            facts,
            text: text.into(),
            link: link.map(Into::into),
        };
        self.nodes.insert(path.into(), node);
        self
    }

    pub fn dir(self, path: &str) -> Self {
        self.insert(path, EntryKind::Directory, "", None)
    }

    pub fn file(self, path: &str, text: &str) -> Self {
        self.insert(path, EntryKind::File, text, None)
    }

    pub fn link(self, path: &str, target: &str) -> Self {
        self.insert(path, EntryKind::Symlink, "", Some(target))
    }

    pub fn edit(mut self, path: &str, change: impl FnOnce(&mut PathFacts)) -> Self {
        change(&mut self.nodes.get_mut(path).unwrap().facts);
        self
    }

    pub fn deny(mut self, path: &str) -> Self {
        self.denied.insert(path.into());
        self
    }

    fn resolve(&self, path: &str) -> Result<String> {
        let mut resolved = String::new();
        for segment in path.split('/').filter(|segment| !segment.is_empty()) {
            if let Some(target) = self.nodes.get(&resolved).and_then(|node| node.link.clone()) {
                resolved = target;
            }
            if self.denied.contains(&resolved) {
                return Err(refused(&resolved));
            }
            resolved = format!("{resolved}/{segment}");
        }
        Ok(resolved)
    }
}

fn refused(path: &str) -> Error {
    Error::Internal(format!("EACCES: permission denied, '{path}'"))
}

impl PathProbe for Tree {
    fn facts(&self, path: &RawPath) -> Result<Option<PathFacts>> {
        let path = self.resolve(path.utf8().unwrap())?;
        Ok(self.nodes.get(&path).map(|node| node.facts.clone()))
    }

    fn list(&self, path: &RawPath) -> Result<Vec<RawPath>> {
        let asked = path.utf8().unwrap();
        let real = self.resolve(&format!("{asked}/."))?;
        let prefix = real.strip_suffix('.').unwrap();
        Ok(self
            .nodes
            .keys()
            .filter_map(|key| key.strip_prefix(prefix))
            .filter(|name| !name.contains('/'))
            .map(|name| RawPath::from_utf8(&format!("{asked}/{name}")))
            .collect())
    }

    fn read_text(&self, path: &RawPath, max_bytes: usize) -> Result<Option<String>> {
        let path = self.resolve(path.utf8().unwrap())?;
        if self.denied.contains(&path) {
            return Err(refused(&path));
        }
        Ok(self
            .nodes
            .get(&path)
            .filter(|node| node.facts.kind == EntryKind::File)
            .map(|node| node.text.chars().take(max_bytes).collect()))
    }
}

type Reply = dyn Fn(&str, &[&str]) -> ToolOutput + Send + Sync;

pub struct Tools {
    reply: Box<Reply>,
    pub calls: Mutex<Vec<String>>,
}

impl ToolPort for Tools {
    fn run(&self, name: &str, arguments: &[&str], _cancel: &CancelToken) -> ToolOutput {
        self.calls
            .lock()
            .unwrap()
            .push(format!("{name} {}", arguments.join(" ")));
        (self.reply)(name, arguments)
    }
}

pub fn tools(reply: impl Fn(&str, &[&str]) -> ToolOutput + Send + Sync + 'static) -> Arc<Tools> {
    Arc::new(Tools {
        reply: Box::new(reply),
        calls: Mutex::default(),
    })
}

pub fn output(
    status: CapabilityStatus,
    explanation: &str,
    stdout: &str,
    exit_code: Option<i32>,
) -> ToolOutput {
    ToolOutput {
        capability: Capability {
            status,
            explanation: explanation.into(),
        },
        stdout: stdout.into(),
        stderr: String::new(),
        exit_code,
    }
}

pub fn answered(stdout: &str) -> ToolOutput {
    output(CapabilityStatus::Available, "It ran.", stdout, Some(0))
}

pub fn absent() -> ToolOutput {
    output(
        CapabilityStatus::MissingTool,
        "It is not installed.",
        "",
        None,
    )
}

#[derive(Default)]
pub struct Index {
    pub search: IndexSearch,
    pub owners: OwnerUsageReading,
}

impl IndexSearchPort for Index {
    fn directories_named(
        &self,
        names: &[String],
        limit: usize,
        _cancel: &CancelToken,
    ) -> Result<IndexSearch> {
        let mut search = self.search.clone();
        search.paths.retain(|path| {
            let path = path.utf8().unwrap();
            names.iter().any(|name| path.ends_with(&format!("/{name}")))
        });
        search.paths.truncate(limit);
        Ok(search)
    }

    fn owner_totals(&self, _limit: usize, _cancel: &CancelToken) -> Result<OwnerUsageReading> {
        Ok(self.owners.clone())
    }

    fn entries_under(
        &self,
        _root: &RawPath,
        _filter: &EntryFilter,
        _sort: EntrySort,
        _limit: usize,
        _cancel: &CancelToken,
    ) -> Result<IndexEntries> {
        Ok(IndexEntries::default())
    }
}

pub fn stored_scan(paths: &[&str], truncated: bool) -> Arc<Index> {
    Arc::new(Index {
        search: IndexSearch {
            paths: paths.iter().map(|path| RawPath::from_utf8(path)).collect(),
            searched: true,
            truncated,
            complete: true,
        },
        owners: OwnerUsageReading::default(),
    })
}

pub fn unfinished_scan(paths: &[&str]) -> Arc<Index> {
    Arc::new(Index {
        search: IndexSearch {
            complete: false,
            ..stored_scan(paths, false).search.clone()
        },
        owners: OwnerUsageReading::default(),
    })
}

pub fn environment(tree: Tree) -> DiscoveryEnvironment {
    DiscoveryEnvironment {
        home: RawPath::from_utf8("/h"),
        variables: BTreeMap::new(),
        user_id: USER,
        now: Timestamp::from_millis(0),
        stale_after_days: 183,
        app_image_roots: vec![],
        artifact_directories: ["node_modules", "target", "__pycache__", "build"]
            .map(Into::into)
            .into(),
        large_log_bytes: 100,
        max_findings_per_provider: 50,
        rules: vec![],
        paths: Arc::new(tree),
        tools: tools(|_, _| absent()),
        index: Arc::new(Index::default()),
    }
}

pub fn discover(
    provider: &dyn FindingProvider,
    environment: &DiscoveryEnvironment,
) -> DiscoveryResult {
    provider.discover(environment, &CancelToken::new()).unwrap()
}

pub fn status(
    provider: &dyn FindingProvider,
    environment: &DiscoveryEnvironment,
) -> CapabilityStatus {
    provider
        .probe(environment, &CancelToken::new())
        .unwrap()
        .status
}

pub fn displays(findings: &[Finding]) -> Vec<String> {
    findings
        .iter()
        .flat_map(|finding| finding.paths.iter().map(RawPath::display))
        .collect()
}

pub fn at<'a>(findings: &'a [Finding], path: &str) -> &'a Finding {
    findings
        .iter()
        .find(|finding| finding.paths.iter().any(|owned| owned.display() == path))
        .unwrap_or_else(|| panic!("{path} missing from {:?}", displays(findings)))
}

pub fn codes(result: &DiscoveryResult) -> Vec<&str> {
    result
        .warnings
        .iter()
        .map(|warning| warning.code.as_str())
        .collect()
}

pub fn assert_printable(findings: &[Finding]) {
    for finding in findings {
        assert!(finding.id.len() <= 256, "{}", finding.id);
        assert!(
            finding
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte)),
            "{}",
            finding.id
        );
        for text in finding.evidence.iter().chain([&finding.title]) {
            assert!(!text.contains('\u{1b}'), "{text:?}");
        }
    }
}
