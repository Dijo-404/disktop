use serde_json::{Map, Value, json};

use super::errors::{Error, Result};
use super::models::{Bytes, EntryKind, IndexedEntry, RawPath};
use super::paths::{is_absolute_normalized, is_within};
use super::protected_paths::is_refused_as_allowed_root;
use super::time::Timestamp;

const MAX_RULE_COUNT: u64 = 100_000;
const MAX_RULE_BYTES: u64 = 1024_u64.pow(5);
const MAX_AGE_DAYS: u64 = 3650;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
const MAX_CROSSINGS: usize = 8;
const NANOSECONDS_PER_DAY: i128 = 86_400_000_000_000;

const KNOWN_KEYS: [&str; 9] = [
    "name",
    "roots",
    "globs",
    "excludes",
    "kinds",
    "minimum_age_days",
    "minimum_bytes",
    "maximum_count",
    "maximum_bytes",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanupRule {
    pub name: String,
    pub roots: Vec<RawPath>,
    pub globs: Vec<String>,
    pub excludes: Vec<String>,
    pub kinds: Vec<EntryKind>,
    pub minimum_age_days: u32,
    pub minimum_bytes: Bytes,
    pub maximum_count: usize,
    pub maximum_bytes: Bytes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleMatch {
    Rejected,
    Selected,
    DependsOnContents,
}

type Checked<T> = std::result::Result<T, String>;

pub fn validate_rules(blocks: &[Value]) -> Result<Vec<CleanupRule>> {
    let mut rules: Vec<CleanupRule> = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        let refuse =
            |reason: String| Error::Invalid(format!("[[rules]] block {}: {reason}", index + 1));
        let rule = read_rule(block).map_err(refuse)?;
        let slug = rule_slug(&rule.name);
        if let Some(existing) = rules.iter().find(|other| rule_slug(&other.name) == slug) {
            return Err(refuse(format!(
                "the name '{}' cannot be told apart from '{}'. Two rules need names that differ by more than punctuation or capitals.",
                rule.name, existing.name
            )));
        }
        rules.push(rule);
    }
    Ok(rules)
}

fn read_rule(input: &Value) -> Checked<CleanupRule> {
    let Value::Object(block) = input else {
        return Err("A [[rules]] block must be a table of settings".into());
    };
    if let Some(key) = block.keys().find(|key| !KNOWN_KEYS.contains(&key.as_str())) {
        return Err(format!(
            "A [[rules]] block has no '{key}' setting. Disktop rules name paths and sizes; they never name a command to run."
        ));
    }

    let name = match block.get("name") {
        Some(Value::String(name)) if !name.trim().is_empty() && name.chars().count() <= 200 => name,
        _ => {
            return Err("Every [[rules]] block needs a short 'name' so it can be reported".into());
        }
    };
    if name.contains(is_control) {
        return Err(format!(
            "Rule '{}': a rule's name may not hold control or direction-changing characters",
            name.replace(is_control, "?")
        ));
    }

    let roots = text_list(block, "roots", name)?;
    if roots.is_empty() {
        return Err(format!(
            "Rule '{name}' needs at least one root; it will never search every root"
        ));
    }
    for root in &roots {
        if !is_absolute_normalized(root.as_bytes()) || (root != "/" && root.ends_with('/')) {
            return Err(format!(
                "Rule '{name}': '{root}' must be an absolute, normalized path"
            ));
        }
        if is_refused_as_allowed_root(root) {
            return Err(format!(
                "Rule '{name}': '{root}' is a protected system root or a shared container root, and no rule may act inside one"
            ));
        }
    }

    let globs = text_list(block, "globs", name)?;
    if globs.is_empty() {
        return Err(format!(
            "Rule '{name}' needs at least one glob; without one it would select everything under its roots"
        ));
    }
    let excludes = if block.contains_key("excludes") {
        text_list(block, "excludes", name)?
    } else {
        Vec::new()
    };
    for pattern in globs.iter().chain(&excludes) {
        check_pattern(name, pattern)?;
    }

    let kinds = read_kinds(block, name)?;
    let minimum_age_days = bounded(block, "minimum_age_days", name, 1, MAX_AGE_DAYS)? as u32;
    let minimum_bytes = bounded(block, "minimum_bytes", name, 0, MAX_SAFE_INTEGER)?;
    let maximum_count = bounded(block, "maximum_count", name, 1, MAX_RULE_COUNT)? as usize;
    let maximum_bytes = bounded(block, "maximum_bytes", name, 1, MAX_SAFE_INTEGER)?;
    if maximum_bytes > MAX_RULE_BYTES {
        return Err(format!(
            "Rule '{name}': 'maximum_bytes' is larger than any filesystem"
        ));
    }

    Ok(CleanupRule {
        name: name.clone(),
        roots: roots.iter().map(|root| RawPath::from_utf8(root)).collect(),
        globs,
        excludes,
        kinds,
        minimum_age_days,
        minimum_bytes,
        maximum_count,
        maximum_bytes,
    })
}

fn is_control(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

fn check_pattern(rule: &str, pattern: &str) -> Checked<()> {
    if pattern.is_empty() || pattern.chars().count() > 512 {
        return Err(format!(
            "Rule '{rule}': a pattern must be between 1 and 512 characters"
        ));
    }
    if pattern.starts_with('/') {
        return Err(format!(
            "Rule '{rule}': '{pattern}' is absolute. A pattern is relative to the rule's roots."
        ));
    }
    if pattern.split('/').any(|segment| segment == "..") {
        return Err(format!(
            "Rule '{rule}': '{pattern}' can leave its root, and a rule may not reach outside the roots it declares."
        ));
    }
    if pattern.contains(is_control) {
        return Err(format!(
            "Rule '{rule}': a pattern may not hold control or direction-changing characters"
        ));
    }
    let crossings = pattern.split('/').filter(|part| *part == "**").count();
    if crossings > MAX_CROSSINGS {
        return Err(format!(
            "Rule '{rule}': '{pattern}' crosses directory levels {crossings} times; at most 8 '**' segments are allowed in one pattern"
        ));
    }
    if pattern
        .split('/')
        .any(|segment| segment.contains("**") && segment != "**")
    {
        return Err(format!(
            "Rule '{rule}': '{pattern}' writes '**' beside other characters. '**' is a whole path segment on its own; use '*' to match within a name."
        ));
    }
    Ok(())
}

fn read_kinds(block: &Map<String, Value>, rule: &str) -> Checked<Vec<EntryKind>> {
    if !block.contains_key("kinds") {
        return Ok(vec![EntryKind::File]);
    }
    let mut kinds = Vec::new();
    for text in text_list(block, "kinds", rule)? {
        match EntryKind::parse(&text) {
            Some(kind @ (EntryKind::File | EntryKind::Directory)) => {
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
            _ => {
                kinds.clear();
                break;
            }
        }
    }
    if kinds.is_empty() {
        return Err(format!(
            "Rule '{rule}': 'kinds' takes 'file', 'directory', or both"
        ));
    }
    Ok(kinds)
}

fn text_list(block: &Map<String, Value>, key: &str, rule: &str) -> Checked<Vec<String>> {
    block
        .get(key)
        .and_then(Value::as_array)
        .and_then(|values| {
            values
                .iter()
                .map(|value| value.as_str().map(String::from))
                .collect()
        })
        .ok_or_else(|| format!("rule '{rule}': '{key}' must be an array of quoted strings"))
}

fn bounded(
    block: &Map<String, Value>,
    key: &str,
    rule: &str,
    minimum: u64,
    maximum: u64,
) -> Checked<u64> {
    let value = block
        .get(key)
        .and_then(Value::as_i64)
        .filter(|value| value.unsigned_abs() <= MAX_SAFE_INTEGER)
        .ok_or_else(|| format!("Rule '{rule}': '{key}' must be a whole number"))?;
    u64::try_from(value)
        .ok()
        .filter(|value| (minimum..=maximum).contains(value))
        .ok_or_else(|| format!("Rule '{rule}': '{key}' must be between {minimum} and {maximum}"))
}

pub fn rule_slug(name: &str) -> String {
    let lower = name.to_lowercase();
    let words: Vec<&str> = lower
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let mut slug = words.join("-");
    slug.truncate(64);
    if slug.is_empty() {
        "unnamed".into()
    } else {
        slug
    }
}

pub fn canonical_rule(rule: &CleanupRule) -> String {
    let roots: Vec<String> = rule.roots.iter().map(RawPath::base64).collect();
    let kinds: Vec<&str> = rule.kinds.iter().map(|kind| kind.as_str()).collect();
    json!([
        rule.name,
        roots,
        rule.globs,
        rule.excludes,
        kinds,
        rule.minimum_age_days,
        rule.minimum_bytes.to_string(),
        rule.maximum_count,
        rule.maximum_bytes.to_string(),
    ])
    .to_string()
}

pub fn matches_rule(rule: &CleanupRule, entry: &IndexedEntry, now: Timestamp) -> RuleMatch {
    let eligible = !entry.shared
        && rule.kinds.contains(&entry.kind)
        && entry.allocated_bytes >= rule.minimum_bytes
        && is_old_enough(rule, entry, now)
        && is_fully_known(entry);
    let Some(relatives) = relative_paths(rule, &entry.path).filter(|_| eligible) else {
        return RuleMatch::Rejected;
    };
    if relatives.contains(&"")
        || any_glob(&rule.excludes, &relatives, glob_matches)
        || !any_glob(&rule.globs, &relatives, glob_matches)
    {
        RuleMatch::Rejected
    } else if entry.kind == EntryKind::Directory {
        RuleMatch::DependsOnContents
    } else {
        RuleMatch::Selected
    }
}

pub fn contents_allow_rule(rule: &CleanupRule, contents: &[IndexedEntry], now: Timestamp) -> bool {
    contents.iter().all(|entry| {
        is_old_enough(rule, entry, now)
            && is_fully_known(entry)
            && (rule.excludes.is_empty()
                || relative_paths(rule, &entry.path)
                    .is_some_and(|relatives| !any_glob(&rule.excludes, &relatives, glob_matches)))
    })
}

pub fn excludes_may_reach_below(rule: &CleanupRule, directory: &RawPath) -> bool {
    !rule.excludes.is_empty()
        && relative_paths(rule, directory)
            .is_none_or(|relatives| any_glob(&rule.excludes, &relatives, glob_may_match_below))
}

fn any_glob(globs: &[String], relatives: &[&str], test: fn(&str, &str) -> bool) -> bool {
    relatives
        .iter()
        .any(|relative| globs.iter().any(|glob| test(glob, relative)))
}

fn is_fully_known(entry: &IndexedEntry) -> bool {
    entry.kind != EntryKind::Directory || entry.child_entries.is_some()
}

fn is_old_enough(rule: &CleanupRule, entry: &IndexedEntry, now: Timestamp) -> bool {
    let cutoff = i128::from(now.millis()) * 1_000_000
        - i128::from(rule.minimum_age_days) * NANOSECONDS_PER_DAY;
    entry.modified_nanoseconds < cutoff
}

fn relative_paths<'a>(rule: &CleanupRule, path: &'a RawPath) -> Option<Vec<&'a str>> {
    let whole = path.utf8()?;
    let relatives: Vec<&str> = rule
        .roots
        .iter()
        .filter(|root| is_within(root.bytes(), path.bytes()))
        .map(|root| whole[root.bytes().len()..].trim_start_matches('/'))
        .collect();
    (!relatives.is_empty()).then_some(relatives)
}

fn glob_matches(pattern: &str, candidate: &str) -> bool {
    wildcard_matches(
        pattern.split('/'),
        candidate.split('/'),
        |segment| *segment == "**",
        |segment, name| {
            wildcard_matches(
                segment.chars(),
                name.chars(),
                |wanted| *wanted == '*',
                |wanted, actual| *wanted == '?' || wanted == actual,
            )
        },
    )
}

fn wildcard_matches<P, T>(
    mut pattern: P,
    mut text: T,
    is_star: fn(&P::Item) -> bool,
    matches: fn(&P::Item, &T::Item) -> bool,
) -> bool
where
    P: Iterator + Clone,
    T: Iterator + Clone,
{
    let mut retry: Option<(P, T)> = None;
    loop {
        let mut next_pattern = pattern.clone();
        let mut next_text = text.clone();
        match (next_pattern.next(), next_text.next()) {
            (None, None) => return true,
            (Some(wanted), _) if is_star(&wanted) => {
                retry = Some((next_pattern.clone(), text.clone()));
                pattern = next_pattern;
            }
            (Some(wanted), Some(actual)) if matches(&wanted, &actual) => {
                pattern = next_pattern;
                text = next_text;
            }
            _ => {
                let Some((after_star, resume)) = &mut retry else {
                    return false;
                };
                if resume.next().is_none() {
                    return false;
                }
                pattern = after_star.clone();
                text = resume.clone();
            }
        }
    }
}

fn glob_may_match_below(pattern: &str, directory: &str) -> bool {
    let segments: Vec<&str> = pattern.split('/').collect();
    (1..=segments.len()).any(|length| {
        let prefix = segments[..length].join("/");
        let continues = length < segments.len() || segments[length - 1] == "**";
        continues && glob_matches(&prefix, directory)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/home/example/Downloads";

    fn now() -> Timestamp {
        Timestamp::parse_iso("2026-10-02T00:00:00.000Z").unwrap()
    }

    fn days_ago(days: i128) -> i128 {
        i128::from(now().millis()) * 1_000_000 - days * NANOSECONDS_PER_DAY
    }

    fn source(changes: Value) -> Value {
        let mut block = json!({
            "name": "old downloads",
            "roots": [ROOT],
            "globs": ["*.iso"],
            "minimum_age_days": 30,
            "minimum_bytes": 1048576,
            "maximum_count": 100,
            "maximum_bytes": 10737418240_u64,
        });
        for (key, value) in changes.as_object().unwrap() {
            block[key] = value.clone();
        }
        block
    }

    fn validate_rule(input: &Value) -> Result<CleanupRule> {
        read_rule(input).map_err(Error::Invalid)
    }

    fn rule(changes: Value) -> CleanupRule {
        validate_rule(&source(changes)).unwrap()
    }

    fn refusal(changes: Value) -> String {
        match validate_rule(&source(changes.clone())) {
            Err(Error::Invalid(message)) => message,
            other => panic!("{changes}: {other:?}"),
        }
    }

    fn entry(path: &str, kind: EntryKind) -> IndexedEntry {
        IndexedEntry {
            id: "1".into(),
            parent_id: None,
            path: RawPath::from_utf8(path),
            kind,
            device: 66306,
            inode: 1,
            mount_id: "66306".into(),
            link_count: 1,
            apparent_bytes: 4_000_000,
            allocated_bytes: 4_000_000,
            owner_id: 1000,
            modified_nanoseconds: days_ago(60),
            shared: false,
            child_entries: (kind == EntryKind::Directory).then_some(1),
            not_entered: None,
            broken: None,
        }
    }

    fn below(relative: &str, kind: EntryKind) -> IndexedEntry {
        entry(&format!("{ROOT}/{relative}"), kind)
    }

    fn selects(rule: &CleanupRule, entry: &IndexedEntry) -> bool {
        matches_rule(rule, entry, now()) == RuleMatch::Selected
    }

    #[test]
    fn a_rule_is_read_with_its_roots_and_limits() {
        let rule = rule(json!({}));
        assert_eq!(rule.name, "old downloads");
        assert_eq!(rule.roots, [RawPath::from_utf8(ROOT)]);
        assert_eq!(rule.minimum_bytes, 1_048_576);
        assert_eq!(rule.maximum_bytes, 10_737_418_240);
        assert_eq!((rule.minimum_age_days, rule.maximum_count), (30, 100));
        assert_eq!(rule.kinds, [EntryKind::File]);
        assert!(rule.excludes.is_empty());
    }

    #[test]
    fn an_unsafe_or_unbounded_rule_is_refused() {
        for (changes, reason) in [
            (json!({"name": " "}), "short 'name'"),
            (json!({"name": "n".repeat(201)}), "short 'name'"),
            (json!({"name": "a\u{1b}[2Jb\u{202e}"}), "'a?[2Jb?'"),
            (json!({"command": "rm -rf /"}), "no 'command' setting"),
            (json!({"roots": []}), "at least one root"),
            (json!({"roots": "x"}), "array of quoted strings"),
            (json!({"roots": ["relative"]}), "absolute, normalized"),
            (json!({"roots": ["/home/example/"]}), "absolute, normalized"),
            (json!({"roots": ["/home/../etc"]}), "absolute, normalized"),
            (json!({"roots": ["/"]}), "protected"),
            (json!({"roots": ["/etc"]}), "protected"),
            (json!({"roots": ["/usr/local"]}), "protected"),
            (json!({"roots": ["/home"]}), "protected"),
            (json!({"roots": ["/mnt"]}), "protected"),
            (json!({"globs": []}), "at least one glob"),
            (json!({"globs": [1]}), "array of quoted strings"),
            (json!({"globs": [""]}), "between 1 and 512"),
            (json!({"globs": ["../*.iso"]}), "leave its root"),
            (json!({"globs": ["a/../../b"]}), "leave its root"),
            (json!({"globs": ["**/../*"]}), "leave its root"),
            (json!({"globs": ["/etc/*"]}), "is absolute"),
            (json!({"globs": ["a\n"]}), "direction-changing"),
            (json!({"globs": ["**/".repeat(40) + "x"]}), "40 times"),
            (json!({"globs": ["a**"]}), "beside other characters"),
            (json!({"globs": ["**a"]}), "beside other characters"),
            (json!({"globs": ["a**/b"]}), "beside other characters"),
            (json!({"excludes": ["x**y"]}), "beside other characters"),
            (json!({"kinds": []}), "'kinds' takes"),
            (json!({"kinds": ["file", "symlink"]}), "'kinds' takes"),
            (json!({"minimum_age_days": 0}), "between 1 and 3650"),
            (json!({"minimum_age_days": "30"}), "whole number"),
            (json!({"minimum_bytes": -1}), "between 0"),
            (json!({"maximum_count": 0}), "between 1 and 100000"),
            (json!({"maximum_bytes": 0}), "between 1"),
            (json!({"maximum_bytes": 1_u64 << 51}), "any filesystem"),
            (json!({"maximum_bytes": 1_u64 << 53}), "whole number"),
        ] {
            let message = refusal(changes.clone());
            assert!(message.contains(reason), "{changes}: {message}");
        }
        assert!(validate_rule(&json!([])).is_err());
    }

    #[test]
    fn rules_whose_names_reduce_to_one_identifier_are_refused() {
        for (name, slug) in [
            ("Old Downloads!", "old-downloads"),
            ("--a  b--", "a-b"),
            ("日本", "unnamed"),
        ] {
            assert_eq!(rule_slug(name), slug);
        }
        assert_eq!(rule_slug(&"a".repeat(80)).len(), 64);

        let blocks = [source(json!({})), source(json!({"name": "Old-Downloads"}))];
        let message = validate_rules(&blocks).unwrap_err().to_string();
        assert!(message.starts_with("[[rules]] block 2: the name 'Old-Downloads'"));
        let blocks = [source(json!({})), source(json!({"name": "other"}))];
        assert_eq!(validate_rules(&blocks).unwrap().len(), 2);
        let message = validate_rules(&[json!(1)]).unwrap_err().to_string();
        assert!(message.starts_with("[[rules]] block 1: A [[rules]] block must"));
    }

    #[test]
    fn the_canonical_form_ignores_key_order_and_reflects_every_change() {
        let base = canonical_rule(&rule(json!({})));
        assert_eq!(
            base,
            r#"["old downloads",["L2hvbWUvZXhhbXBsZS9Eb3dubG9hZHM="],["*.iso"],[],["file"],30,"1048576",100,"10737418240"]"#
        );
        let mut reversed = Map::new();
        for (key, value) in source(json!({})).as_object().unwrap().iter().rev() {
            reversed.insert(key.clone(), value.clone());
        }
        assert_eq!(
            canonical_rule(&validate_rule(&Value::Object(reversed)).unwrap()),
            base
        );
        for change in [
            json!({"globs": ["*.img"]}),
            json!({"roots": ["/home/example/Videos"]}),
            json!({"minimum_age_days": 31}),
            json!({"minimum_bytes": 2}),
            json!({"maximum_count": 99}),
            json!({"maximum_bytes": 99}),
            json!({"excludes": ["keep/*"]}),
            json!({"kinds": ["directory"]}),
        ] {
            assert_ne!(canonical_rule(&rule(change.clone())), base, "{change}");
        }
    }

    #[test]
    fn a_file_is_selected_only_when_everything_about_it_fits() {
        let rule = rule(json!({"excludes": ["keep-*"]}));
        let file = |relative: &str| below(relative, EntryKind::File);
        assert!(selects(&rule, &file("big.iso")));

        let mut fresh = file("big.iso");
        fresh.modified_nanoseconds = days_ago(30);
        let mut small = file("big.iso");
        small.allocated_bytes = 10;
        let mut shared = file("big.iso");
        shared.shared = true;
        for rejected in [
            fresh,
            small,
            shared,
            file("notes.txt"),
            file("keep-me.iso"),
            below("big.iso", EntryKind::Directory),
            below("big.iso", EntryKind::Symlink),
            entry("/home/example/Videos/big.iso", EntryKind::File),
        ] {
            assert_eq!(
                matches_rule(&rule, &rejected, now()),
                RuleMatch::Rejected,
                "{rejected:?}"
            );
        }
    }

    #[test]
    fn a_root_itself_and_an_undecodable_name_never_match() {
        let rule = rule(json!({"globs": ["**"], "roots": [ROOT, format!("{ROOT}/inner")]}));
        assert!(!selects(&rule, &entry(ROOT, EntryKind::File)));
        assert!(!selects(&rule, &below("inner", EntryKind::File)));
        assert!(selects(&rule, &below("inner/x", EntryKind::File)));
        let mut undecodable = below("x", EntryKind::File);
        undecodable.path = RawPath::from_bytes([ROOT.as_bytes(), b"/\xff.iso"].concat());
        assert!(!selects(&rule, &undecodable));
    }

    #[test]
    fn globs_match_what_the_syntax_promises() {
        for (pattern, relative, expected) in [
            ("**", "a.log", true),
            ("**", "deep/deeper/a.log", true),
            ("build/**", "build/out.o", true),
            ("build/**", "build/deep/out.o", true),
            ("build/**", "build", true),
            ("build/**", "other/out.o", false),
            ("build/**/*.o", "build/out.o", true),
            ("build/**/*.o", "build/deep/deeper/out.o", true),
            ("build/**/*.o", "elsewhere/out.o", false),
            ("**/*.log", "a.log", true),
            ("**/*.log", "deep/a.log", true),
            ("*.log", "deep/a.log", false),
            ("*.log", "a.log", true),
            ("*a*b", "xaxbxb", true),
            ("*a*b", "xaxbx", false),
            ("a?.log", "ab.log", true),
            ("a?.log", "abc.log", false),
            ("a?.log", "a.log", false),
            ("a?b", "a/b", false),
            ("?.log", "é.log", true),
            ("a+b.log", "a+b.log", true),
            ("a+b.log", "aab.log", false),
            ("a.log", "axlog", false),
        ] {
            assert_eq!(
                glob_matches(pattern, relative),
                expected,
                "{pattern} {relative}"
            );
        }
    }

    #[test]
    fn the_most_awkward_allowed_pattern_still_answers_promptly() {
        let started = std::time::Instant::now();
        assert!(!glob_matches(
            &("**/a/".repeat(8) + "zzz"),
            &("a/".repeat(400) + "b")
        ));
        assert!(started.elapsed().as_secs() < 1);
    }

    #[test]
    fn a_trailing_exclude_protects_the_tree_it_names() {
        let rule = rule(json!({"globs": ["**/*.log"], "excludes": ["private/**"]}));
        assert!(!selects(&rule, &below("private/app.log", EntryKind::File)));
        assert!(selects(&rule, &below("public/app.log", EntryKind::File)));
    }

    #[test]
    fn a_root_that_renders_differently_from_its_bytes_still_matches() {
        let root = "/home/example/pro\u{202e}jects";
        let rule = rule(json!({"roots": [root]}));
        assert!(selects(
            &rule,
            &entry(&format!("{root}/big.iso"), EntryKind::File)
        ));
        assert!(!selects(
            &rule,
            &entry(&format!("{root}/deep/big.iso"), EntryKind::File)
        ));
    }

    #[test]
    fn a_directory_is_never_selected_on_its_own_facts_alone() {
        let rule = rule(json!({"globs": ["*"], "kinds": ["directory"]}));
        let directory = below("thing", EntryKind::Directory);
        assert_eq!(
            matches_rule(&rule, &directory, now()),
            RuleMatch::DependsOnContents
        );
        assert!(!selects(&rule, &below("thing", EntryKind::File)));
    }

    #[test]
    fn a_directory_holding_excluded_content_is_not_allowed() {
        for (exclude, reaches, excluded) in [
            ("app/build/keep/**", true, true),
            ("app/*/keep", true, true),
            ("**/keep", true, true),
            ("**/other", true, false),
            ("app/**/x", true, false),
            ("app/other/**", false, false),
            ("app/build2/**", false, false),
            ("app", false, false),
            ("*.log", false, false),
        ] {
            let rule = rule(json!({
                "globs": ["**/build"], "kinds": ["directory"], "excludes": [exclude],
            }));
            let directory = below("app/build", EntryKind::Directory);
            assert_eq!(
                matches_rule(&rule, &directory, now()),
                RuleMatch::DependsOnContents
            );
            assert_eq!(
                excludes_may_reach_below(&rule, &directory.path),
                reaches,
                "{exclude}"
            );
            let contents = [
                below("app/build/out.o", EntryKind::File),
                below("app/build/keep", EntryKind::Directory),
            ];
            assert_eq!(
                contents_allow_rule(&rule, &contents, now()),
                !excluded,
                "{exclude}"
            );
        }
    }

    #[test]
    fn a_directory_with_recent_or_unreadable_content_is_not_allowed() {
        let plain = rule(json!({"globs": ["**/target"], "kinds": ["directory"]}));
        let old = below("app/target/debug", EntryKind::Directory);
        let mut recent = below("app/target/debug/app", EntryKind::File);
        recent.modified_nanoseconds = days_ago(0);
        assert!(contents_allow_rule(
            &plain,
            std::slice::from_ref(&old),
            now()
        ));
        assert!(contents_allow_rule(&plain, &[], now()));
        assert!(!contents_allow_rule(&plain, &[old, recent], now()));

        let mut unentered = below("app/target/debug", EntryKind::Directory);
        unentered.child_entries = None;
        assert!(!contents_allow_rule(
            &plain,
            std::slice::from_ref(&unentered),
            now()
        ));
        unentered.path = RawPath::from_utf8(&format!("{ROOT}/app/target"));
        assert_eq!(matches_rule(&plain, &unentered, now()), RuleMatch::Rejected);

        let mut undecodable = below("x", EntryKind::File);
        undecodable.path = RawPath::from_bytes([ROOT.as_bytes(), b"/app/target/\xff"].concat());
        let contents = [undecodable];
        assert!(contents_allow_rule(&plain, &contents, now()));
        let excluding = rule(json!({
            "globs": ["**/target"], "kinds": ["directory"], "excludes": ["**/keep"],
        }));
        assert!(!contents_allow_rule(&excluding, &contents, now()));
    }
}
