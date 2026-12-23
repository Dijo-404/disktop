use disktop_core::Result;
use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::{
    Finding, FindingCategory, FindingConfidence, FindingSize, SizeBasis,
};
use disktop_core::domain::models::{Capability, CapabilityStatus, EntryKind, Warning};
use disktop_core::domain::paths::{RawPath, sanitize_text};
use disktop_core::ports::providers::{DiscoveryEnvironment, IndexSearch, PathFacts};

pub const UNMEASURED: &str =
    "Not measured yet; footprints are measured in one pass after discovery.";

pub fn unmeasured() -> FindingSize {
    FindingSize {
        bytes: None,
        basis: SizeBasis::Unknown,
        explanation: UNMEASURED.into(),
    }
}

pub fn available(explanation: impl Into<String>) -> Capability {
    Capability {
        status: CapabilityStatus::Available,
        explanation: explanation.into(),
    }
}

pub fn missing_tool(explanation: impl Into<String>) -> Capability {
    Capability {
        status: CapabilityStatus::MissingTool,
        explanation: explanation.into(),
    }
}

pub fn under_home(environment: &DiscoveryEnvironment, segments: &[&str]) -> RawPath {
    join_path(&environment.home, segments)
}

pub fn join_path(base: &RawPath, segments: &[&str]) -> RawPath {
    let mut bytes = base.bytes().to_vec();
    for segment in segments.iter().filter(|segment| !segment.is_empty()) {
        if bytes.last().is_some_and(|byte| *byte != b'/') {
            bytes.push(b'/');
        }
        bytes.extend_from_slice(segment.as_bytes());
    }
    RawPath::from_bytes(bytes)
}

pub fn basename(path: &RawPath) -> String {
    let text = path.display();
    text[text.rfind('/').map_or(0, |slash| slash + 1)..].to_string()
}

pub fn safe_text(value: &str, maximum_length: usize) -> String {
    sanitize_text(value).chars().take(maximum_length).collect()
}

pub fn safe_slug(value: &str, maximum_length: usize) -> String {
    let allowed =
        |character: char| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-');
    let mut cleaned = String::new();
    let mut in_gap = false;
    for character in value.chars() {
        if allowed(character) {
            cleaned.push(character);
        } else if !in_gap {
            cleaned.push('-');
        }
        in_gap = !allowed(character);
    }
    let slug: String = cleaned
        .trim_matches('-')
        .chars()
        .take(maximum_length)
        .collect();
    if slug.is_empty() {
        "unnamed".into()
    } else {
        slug
    }
}

pub fn parent_of(path: &RawPath) -> RawPath {
    let bytes = path.bytes();
    let end = bytes
        .iter()
        .rposition(|byte| *byte == b'/')
        .unwrap_or(1)
        .max(1);
    RawPath::from_bytes(&bytes[..end.min(bytes.len())])
}

pub fn slug_for_path(path: &RawPath) -> String {
    let readable = path.utf8().map_or("path".into(), |text| {
        let segments: Vec<&str> = text
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect();
        safe_slug(&segments[segments.len().saturating_sub(2)..].join("-"), 48)
    });
    let readable = if readable == "unnamed" {
        "path"
    } else {
        &readable
    };
    format!("{readable}-{}", hash(path.bytes()))
}

fn hash(bytes: &[u8]) -> String {
    let mut value = bytes.iter().fold(0x811c_9dc5_u32, |value, byte| {
        (value ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
    });
    let mut digits = [b'0'; 7];
    for digit in digits.iter_mut().rev() {
        *digit = b"0123456789abcdefghijklmnopqrstuvwxyz"[(value % 36) as usize];
        value /= 36;
    }
    digits.iter().copied().map(char::from).collect()
}

pub struct FindingInput {
    pub provider_id: &'static str,
    pub provider_version: u32,
    pub category: FindingCategory,
    pub slug: String,
    pub title: String,
    pub evidence: Vec<String>,
    pub paths: Vec<RawPath>,
    pub manager_scope: Option<String>,
    pub size: FindingSize,
    pub confidence: FindingConfidence,
    pub capability: Capability,
    pub actions: Vec<ActionOperation>,
    pub regeneration_cost: Option<String>,
    pub active: bool,
}

impl FindingInput {
    pub fn new(
        provider_id: &'static str,
        provider_version: u32,
        category: FindingCategory,
    ) -> Self {
        Self {
            provider_id,
            provider_version,
            category,
            slug: String::new(),
            title: String::new(),
            evidence: Vec::new(),
            paths: Vec::new(),
            manager_scope: None,
            size: unmeasured(),
            confidence: FindingConfidence::Observed,
            capability: available("The path was read."),
            actions: Vec::new(),
            regeneration_cost: None,
            active: false,
        }
    }
}

pub fn build_finding(input: FindingInput) -> Finding {
    let mut actions = input.actions;
    if input.active || input.paths.is_empty() {
        actions.retain(|action| *action == ActionOperation::Manager);
    }
    Finding {
        id: format!("{}:{}", input.provider_id, input.slug),
        provider_id: input.provider_id.into(),
        provider_version: input.provider_version,
        category: input.category,
        title: input.title,
        evidence: input.evidence,
        paths: input.paths,
        part_of: None,
        manager_scope: input.manager_scope,
        manager_action: None,
        size: input.size,
        confidence: input.confidence,
        capability: input.capability,
        available_action_ids: actions,
        regeneration_cost: input.regeneration_cost,
        active: input.active,
    }
}

pub fn facts_of(environment: &DiscoveryEnvironment, path: &RawPath) -> Result<Option<PathFacts>> {
    environment.paths.facts(path)
}

pub fn is_directory(environment: &DiscoveryEnvironment, path: &RawPath) -> Result<bool> {
    Ok(facts_of(environment, path)?.is_some_and(|facts| facts.kind == EntryKind::Directory))
}

pub fn exists(environment: &DiscoveryEnvironment, path: &RawPath) -> Result<bool> {
    Ok(facts_of(environment, path)?.is_some())
}

pub fn child_directories(
    environment: &DiscoveryEnvironment,
    path: &RawPath,
) -> Result<Vec<RawPath>> {
    let mut directories = Vec::new();
    for child in environment.paths.list(path)? {
        if is_directory(environment, &child)? {
            directories.push(child);
        }
    }
    Ok(directories)
}

pub fn existing_paths(
    environment: &DiscoveryEnvironment,
    candidates: Vec<RawPath>,
) -> Result<Vec<RawPath>> {
    let mut found = Vec::new();
    for candidate in candidates {
        if exists(environment, &candidate)? {
            found.push(candidate);
        }
    }
    Ok(found)
}

pub fn roots_capability(found: usize, what: &str) -> Capability {
    if found > 0 {
        available(format!("{found} {what} exist."))
    } else {
        missing_tool(format!("No {what} exist under this home directory."))
    }
}

pub fn stored_scan_gap(search: &IndexSearch, what: &str) -> Option<Warning> {
    let (code, message) = if !search.searched {
        (
            "no-stored-scan",
            format!(
                "No stored scan covers the home directory, so {what} were not looked for. Scan your home directory first."
            ),
        )
    } else if !search.complete {
        (
            "partial-scan",
            format!(
                "The last scan of the home directory was partial, so {what} may be missing here. Scan your home directory again to see everything."
            ),
        )
    } else {
        return None;
    };
    Some(Warning::new(code, message))
}

pub fn absolute_path(value: Option<&str>) -> Option<RawPath> {
    value
        .filter(|value| value.starts_with('/'))
        .map(RawPath::from_utf8)
}

#[cfg(test)]
pub(crate) mod testing {
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use disktop_core::CancelToken;
    use disktop_core::domain::time::Timestamp;
    use disktop_core::ports::providers::{
        DiscoveryResult, FindingProvider, IndexEntries, IndexSearch, IndexSearchPort,
        OwnerUsageReading, PathProbe, ToolOutput, ToolPort,
    };
    use disktop_core::ports::scan::{EntryFilter, EntrySort};

    use super::*;

    pub struct Home(PathBuf);

    impl Home {
        pub fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "disktop-providers-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        pub fn raw(&self, relative: &str) -> RawPath {
            RawPath::from_bytes(self.0.join(relative).as_os_str().as_bytes())
        }

        pub fn directory(&self, relative: impl AsRef<Path>) -> &Self {
            fs::create_dir_all(self.0.join(relative)).unwrap();
            self
        }

        pub fn file(&self, relative: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> &Self {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
            self
        }

        pub fn environment(&self) -> DiscoveryEnvironment {
            DiscoveryEnvironment {
                home: self.raw(""),
                user_id: u64::from(fs::metadata(&self.0).unwrap().uid()),
                ..environment()
            }
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub fn environment() -> DiscoveryEnvironment {
        DiscoveryEnvironment {
            home: RawPath::from_utf8("/home/nobody-at-all"),
            variables: BTreeMap::new(),
            user_id: 1000,
            now: Timestamp::parse_iso("2026-10-01T00:00:00.000Z").unwrap(),
            stale_after_days: 183,
            app_image_roots: vec![],
            artifact_directories: [
                "node_modules",
                "target",
                "__pycache__",
                ".next",
                ".nuxt",
                "build",
                "dist",
            ]
            .map(String::from)
            .to_vec(),
            large_log_bytes: 134_217_728,
            max_findings_per_provider: 50,
            rules: vec![],
            paths: Arc::new(RealPaths),
            tools: Arc::new(NoTools),
            index: Arc::new(NoScan),
        }
    }

    struct RealPaths;

    impl PathProbe for RealPaths {
        fn facts(&self, path: &RawPath) -> Result<Option<PathFacts>> {
            Ok(fs::symlink_metadata(path.as_path())
                .ok()
                .map(|metadata| PathFacts {
                    kind: if metadata.is_dir() {
                        EntryKind::Directory
                    } else if metadata.is_file() {
                        EntryKind::File
                    } else if metadata.is_symlink() {
                        EntryKind::Symlink
                    } else {
                        EntryKind::Other
                    },
                    apparent_bytes: metadata.len(),
                    allocated_bytes: metadata.blocks() * 512,
                    owner_id: u64::from(metadata.uid()),
                    modified_nanoseconds: i128::from(metadata.mtime()) * 1_000_000_000
                        + i128::from(metadata.mtime_nsec()),
                    device: metadata.dev(),
                    inode: metadata.ino(),
                    mount_id: metadata.dev().to_string(),
                }))
        }

        fn list(&self, path: &RawPath) -> Result<Vec<RawPath>> {
            let Ok(entries) = fs::read_dir(path.as_path()) else {
                return Ok(vec![]);
            };
            let mut paths: Vec<RawPath> = entries
                .map(|entry| RawPath::from_bytes(entry.unwrap().path().into_os_string().into_vec()))
                .collect();
            paths.sort();
            Ok(paths)
        }

        fn read_text(&self, path: &RawPath, max_bytes: usize) -> Result<Option<String>> {
            Ok(fs::read(path.as_path()).ok().map(|mut bytes| {
                bytes.truncate(max_bytes);
                String::from_utf8_lossy(&bytes).into_owned()
            }))
        }
    }

    struct NoTools;

    impl ToolPort for NoTools {
        fn run(&self, name: &str, _arguments: &[&str], _cancel: &CancelToken) -> ToolOutput {
            ToolOutput {
                capability: missing_tool(format!("{name} is not installed.")),
                stdout: String::new(),
                stderr: String::new(),
                exit_code: None,
            }
        }
    }

    struct NoScan;

    impl IndexSearchPort for NoScan {
        fn directories_named(
            &self,
            _names: &[String],
            _limit: usize,
            _cancel: &CancelToken,
        ) -> Result<IndexSearch> {
            Ok(IndexSearch::default())
        }

        fn owner_totals(&self, _limit: usize, _cancel: &CancelToken) -> Result<OwnerUsageReading> {
            Ok(OwnerUsageReading::default())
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

    pub fn discover(
        provider: &dyn FindingProvider,
        environment: &DiscoveryEnvironment,
    ) -> (Capability, DiscoveryResult) {
        let cancel = CancelToken::new();
        let capability = provider.probe(environment, &cancel).unwrap();
        let result = if capability.status == CapabilityStatus::Available {
            provider.discover(environment, &cancel).unwrap()
        } else {
            DiscoveryResult {
                findings: vec![],
                warnings: vec![],
                complete: true,
            }
        };
        (capability, result)
    }

    pub fn displays(findings: &[Finding]) -> Vec<String> {
        findings
            .iter()
            .flat_map(|finding| finding.paths.iter().map(RawPath::display))
            .collect()
    }

    pub fn is_identifier(id: &str) -> bool {
        id.len() <= 256
            && id.starts_with(|first: char| first.is_ascii_alphanumeric())
            && id
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "._:-".contains(character))
    }
}

#[cfg(test)]
mod tests {
    use super::testing::is_identifier;
    use super::*;

    const HOSTILE: &str = "/home/example/.config/App\u{1b}[31mRED\u{1b}[0m\nFAKE ROW";

    #[test]
    fn a_basename_is_one_printable_segment() {
        for (path, expected) in [
            (&b"/home/example/.cargo/registry"[..], "registry"),
            (
                "/home/example/report \u{1F4C4}.txt".as_bytes(),
                "report \u{1F4C4}.txt",
            ),
            (b"/home/example/bad\xff\xfe", "bad\u{fffd}\u{fffd}"),
            (b"plain", "plain"),
        ] {
            assert_eq!(basename(&RawPath::from_bytes(path)), expected);
        }
        assert!(!basename(&RawPath::from_utf8(HOSTILE)).contains(char::is_control));
    }

    #[test]
    fn a_finding_built_from_a_hostile_name_has_a_valid_id_and_a_safe_title() {
        let path = RawPath::from_utf8(HOSTILE);
        let finding = build_finding(FindingInput {
            slug: slug_for_path(&path),
            title: format!("{} Cache", basename(&path)),
            paths: vec![path],
            ..FindingInput::new("cache.electron", 1, FindingCategory::AppCache)
        });
        assert!(is_identifier(&finding.id), "{}", finding.id);
        assert!(!finding.title.contains(char::is_control));
    }

    #[test]
    fn slugs_match_the_ones_already_stored_in_plans() {
        for (path, expected) in [
            (
                &b"/home/example/.config/Slack/Cache"[..],
                "Slack-Cache-1lsl73h",
            ),
            (b"/", "path-0bo0mse"),
            (b"/home/a\xff", "path-048j522"),
        ] {
            assert_eq!(slug_for_path(&RawPath::from_bytes(path)), expected);
        }
        for (value, expected) in [
            ("--a  b!!c--", "a-b-c"),
            ("\u{1b}", "unnamed"),
            ("a--b", "a--b"),
        ] {
            assert_eq!(safe_slug(value, 64), expected);
        }
        assert_eq!(safe_slug("abcdef", 3), "abc");
    }

    #[test]
    fn paths_join_and_split_on_bytes() {
        let text = |path: &str| RawPath::from_utf8(path);
        assert_eq!(join_path(&text("/"), &["a", "", "b"]), text("/a/b"));
        assert_eq!(join_path(&text("/h"), &["a"]), text("/h/a"));
        for (path, parent) in [("/a/b", "/a"), ("/a", "/"), ("/", "/")] {
            assert_eq!(parent_of(&text(path)), text(parent));
        }
        assert_eq!(absolute_path(Some("/a")), Some(text("/a")));
        assert_eq!(absolute_path(Some("a")), None);
        assert_eq!(absolute_path(None), None);
    }

    #[test]
    fn generic_actions_need_a_path_that_is_not_in_use() {
        for (paths, active, kept) in [(1, false, 2), (1, true, 1), (0, false, 1)] {
            let finding = build_finding(FindingInput {
                paths: vec![RawPath::from_utf8("/h/a"); paths],
                actions: vec![ActionOperation::Trash, ActionOperation::Manager],
                active,
                ..FindingInput::new("a", 1, FindingCategory::Log)
            });
            assert_eq!(finding.available_action_ids.len(), kept);
        }
    }
}
