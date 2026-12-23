use disktop_core::domain::paths::is_absolute_normalized;
use disktop_core::domain::protected_paths::is_refused_as_allowed_root;
use disktop_core::domain::rules::{CleanupRule, validate_rules};
use disktop_core::domain::sizes::Units;
use disktop_core::ports::scan::Accounting;
use disktop_core::{Error, Result};
use serde_json::Value;
use std::io;
use std::path::Path;

use crate::files::read_own_file;
use crate::toml::{TomlTable, is_table_array, parse_toml};

const MIB: u64 = 1024 * 1024;
const TIB: u64 = MIB * MIB;
const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;
const KNOWN_TABLES: [&str; 7] = [
    "alerts",
    "scan",
    "find",
    "snapshots",
    "cleanup",
    "managers",
    "providers",
];

#[derive(Clone, Debug, PartialEq)]
pub struct DisktopConfig {
    pub units: Units,
    pub alerts: AlertsConfig,
    pub scan: ScanConfig,
    pub find: FindConfig,
    pub snapshots: SnapshotsConfig,
    pub cleanup: CleanupConfig,
    pub rules: Vec<CleanupRule>,
    pub managers: ManagersConfig,
    pub providers: ProvidersConfig,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlertsConfig {
    pub space_threshold_percent: f64,
    pub inode_threshold_percent: f64,
    pub notify: bool,
}

disktop_core::string_enum!(AdministratorAccess {
    Ask => "ask",
    Never => "never",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanConfig {
    pub cross_filesystems: bool,
    pub accounting: Accounting,
    pub administrator: AdministratorAccess,
    pub exclude_windows_mounts: bool,
    pub excludes: Vec<String>,
    pub max_index_bytes: u64,
    pub keep_scans: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindConfig {
    pub stale_after_days: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotsConfig {
    pub keep_latest: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanupConfig {
    pub plan_expiry_minutes: u32,
    pub additional_allowed_roots: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagersConfig {
    pub journal_keep_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProvidersConfig {
    pub app_image_roots: Vec<String>,
    pub artifact_directories: Vec<String>,
    pub large_log_bytes: u64,
    pub max_findings_per_provider: usize,
}

impl Default for DisktopConfig {
    fn default() -> Self {
        let strings = |values: &[&str]| values.iter().map(|value| (*value).into()).collect();
        Self {
            units: Units::Iec,
            alerts: AlertsConfig {
                space_threshold_percent: 90.0,
                inode_threshold_percent: 90.0,
                notify: false,
            },
            scan: ScanConfig {
                cross_filesystems: false,
                accounting: Accounting::Allocated,
                administrator: AdministratorAccess::Ask,
                exclude_windows_mounts: true,
                excludes: strings(&["/proc", "/sys", "/dev", "/run"]),
                max_index_bytes: 2048 * MIB,
                keep_scans: 3,
            },
            find: FindConfig {
                stale_after_days: 183,
            },
            snapshots: SnapshotsConfig { keep_latest: 20 },
            cleanup: CleanupConfig {
                plan_expiry_minutes: 60,
                additional_allowed_roots: Vec::new(),
            },
            rules: Vec::new(),
            managers: ManagersConfig {
                journal_keep_bytes: 512 * MIB,
            },
            providers: ProvidersConfig {
                app_image_roots: Vec::new(),
                artifact_directories: strings(&[
                    "node_modules",
                    "target",
                    "__pycache__",
                    ".next",
                    ".nuxt",
                    "build",
                    "dist",
                ]),
                large_log_bytes: 128 * MIB,
                max_findings_per_provider: 50,
            },
        }
    }
}

pub fn parse_config_document(source: &str) -> Result<DisktopConfig> {
    let mut reader = Reader(parse_toml(source)?);
    let mut config = DisktopConfig::default();

    let units = [("iec", Units::Iec), ("si", Units::Si)];
    reader.choice("", "units", &units, &mut config.units)?;

    let alerts = &mut config.alerts;
    for (key, percent) in [
        (
            "space_threshold_percent",
            &mut alerts.space_threshold_percent,
        ),
        (
            "inode_threshold_percent",
            &mut alerts.inode_threshold_percent,
        ),
    ] {
        if let Some(value) = reader.integer("alerts", key, 0, 100)? {
            *percent = value as f64;
        }
    }
    reader.boolean("alerts", "notify", &mut alerts.notify)?;

    let scan = &mut config.scan;
    reader.boolean("scan", "cross_filesystems", &mut scan.cross_filesystems)?;
    let accountings = [
        ("allocated", Accounting::Allocated),
        ("apparent", Accounting::Apparent),
    ];
    reader.choice("scan", "accounting", &accountings, &mut scan.accounting)?;
    let administrators = [
        ("ask", AdministratorAccess::Ask),
        ("never", AdministratorAccess::Never),
    ];
    reader.choice(
        "scan",
        "administrator",
        &administrators,
        &mut scan.administrator,
    )?;
    reader.boolean(
        "scan",
        "exclude_windows_mounts",
        &mut scan.exclude_windows_mounts,
    )?;
    reader.absolute_paths("scan", "excludes", false, &mut scan.excludes)?;
    reader.set(
        "scan",
        "max_index_bytes",
        16 * MIB,
        TIB,
        &mut scan.max_index_bytes,
    )?;
    reader.set("scan", "keep_scans", 1, 100, &mut scan.keep_scans)?;

    let stale = &mut config.find.stale_after_days;
    reader.set("find", "stale_after_days", 1, 3650, stale)?;
    let keep_latest = &mut config.snapshots.keep_latest;
    reader.set("snapshots", "keep_latest", 1, 1000, keep_latest)?;

    let cleanup = &mut config.cleanup;
    reader.set(
        "cleanup",
        "plan_expiry_minutes",
        1,
        1440,
        &mut cleanup.plan_expiry_minutes,
    )?;
    reader.absolute_paths(
        "cleanup",
        "additional_allowed_roots",
        true,
        &mut cleanup.additional_allowed_roots,
    )?;

    config.rules = reader.rules()?;

    let journal = &mut config.managers.journal_keep_bytes;
    reader.set("managers", "journal_keep_bytes", 16 * MIB, TIB, journal)?;

    let providers = &mut config.providers;
    reader.absolute_paths(
        "providers",
        "app_image_roots",
        false,
        &mut providers.app_image_roots,
    )?;
    reader.names(
        "providers",
        "artifact_directories",
        &mut providers.artifact_directories,
    )?;
    reader.set(
        "providers",
        "large_log_bytes",
        1024,
        TIB,
        &mut providers.large_log_bytes,
    )?;
    reader.set(
        "providers",
        "max_findings_per_provider",
        1,
        1000,
        &mut providers.max_findings_per_provider,
    )?;

    reader.reject_unread()?;
    Ok(config)
}

struct Reader(TomlTable);

impl Reader {
    fn take(&mut self, table: &str, key: &str) -> Result<Option<Value>> {
        if table.is_empty() {
            let is_section = |value: &Value| value.is_object() || is_table_array(value);
            return Ok(match self.0.get(key) {
                Some(value) if !is_section(value) => self.0.shift_remove(key),
                _ => None,
            });
        }
        match self.0.get_mut(table) {
            None => Ok(None),
            Some(Value::Object(section)) => Ok(section.shift_remove(key)),
            Some(_) => Err(refused(format!("'{table}' must be a table"))),
        }
    }

    fn boolean(&mut self, table: &str, key: &str, slot: &mut bool) -> Result<()> {
        if let Some(value) = self.take(table, key)? {
            *slot = value
                .as_bool()
                .ok_or_else(|| invalid(table, key, "expected true or false"))?;
        }
        Ok(())
    }

    fn integer(&mut self, table: &str, key: &str, min: u64, max: u64) -> Result<Option<u64>> {
        let Some(value) = self.take(table, key)? else {
            return Ok(None);
        };
        let value = value
            .as_i64()
            .filter(|value| (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(value))
            .ok_or_else(|| invalid(table, key, "expected an integer"))?;
        u64::try_from(value)
            .ok()
            .filter(|value| (min..=max).contains(value))
            .map(Some)
            .ok_or_else(|| {
                let expected = format!("expected an integer between {min} and {max}");
                invalid(table, key, &expected)
            })
    }

    fn set<T: TryFrom<u64>>(
        &mut self,
        table: &str,
        key: &str,
        min: u64,
        max: u64,
        slot: &mut T,
    ) -> Result<()> {
        if let Some(value) = self.integer(table, key, min, max)? {
            *slot =
                T::try_from(value).map_err(|_| invalid(table, key, "is too large to be used"))?;
        }
        Ok(())
    }

    fn choice<T: Copy>(
        &mut self,
        table: &str,
        key: &str,
        allowed: &[(&str, T)],
        slot: &mut T,
    ) -> Result<()> {
        if let Some(value) = self.take(table, key)? {
            let found = allowed
                .iter()
                .find(|(name, _)| value.as_str() == Some(name));
            let (_, chosen) = found.ok_or_else(|| {
                let names: Vec<&str> = allowed.iter().map(|(name, _)| *name).collect();
                invalid(table, key, &format!("expected one of {}", names.join(", ")))
            })?;
            *slot = *chosen;
        }
        Ok(())
    }

    fn strings(&mut self, table: &str, key: &str, expected: &str) -> Result<Option<Vec<String>>> {
        let Some(value) = self.take(table, key)? else {
            return Ok(None);
        };
        value
            .as_array()
            .and_then(|values| {
                values
                    .iter()
                    .map(|value| value.as_str().map(String::from))
                    .collect()
            })
            .map(Some)
            .ok_or_else(|| invalid(table, key, expected))
    }

    fn absolute_paths(
        &mut self,
        table: &str,
        key: &str,
        refuse_protected: bool,
        slot: &mut Vec<String>,
    ) -> Result<()> {
        let Some(paths) = self.strings(table, key, "expected an array of quoted paths")? else {
            return Ok(());
        };
        for path in &paths {
            let reason = if !is_absolute_normalized(path.as_bytes()) {
                "must be an absolute, normalized path"
            } else if refuse_protected && is_refused_as_allowed_root(path) {
                "is a protected system root or a shared container root and cannot be allowed for cleanup"
            } else {
                continue;
            };
            return Err(invalid(table, key, &format!("'{path}' {reason}")));
        }
        *slot = paths;
        Ok(())
    }

    fn names(&mut self, table: &str, key: &str, slot: &mut Vec<String>) -> Result<()> {
        let expected = "expected an array of quoted directory names";
        let Some(names) = self.strings(table, key, expected)? else {
            return Ok(());
        };
        if let Some(name) = names
            .iter()
            .find(|name| matches!(name.as_str(), "" | "." | "..") || name.contains('/'))
        {
            let reason = format!("'{name}' must be a plain directory name, not a path");
            return Err(invalid(table, key, &reason));
        }
        *slot = names;
        Ok(())
    }

    fn rules(&mut self) -> Result<Vec<CleanupRule>> {
        match self.0.shift_remove("rules") {
            None => Ok(Vec::new()),
            Some(Value::Array(blocks)) if blocks.iter().all(Value::is_object) => {
                validate_rules(&blocks).map_err(|error| refused(error.to_string()))
            }
            Some(_) => Err(refused(
                "'rules' must be written as [[rules]] blocks".into(),
            )),
        }
    }

    fn reject_unread(&self) -> Result<()> {
        for (name, value) in &self.0 {
            let problem = match value {
                Value::Object(section) if KNOWN_TABLES.contains(&name.as_str()) => {
                    match section.keys().next() {
                        Some(key) => format!("unknown setting '{name}.{key}'"),
                        None => continue,
                    }
                }
                Value::Object(_) => format!("unknown section '{name}'"),
                value if is_table_array(value) => format!("unknown section '[[{name}]]'"),
                _ => format!("unknown setting '{name}'"),
            };
            return Err(refused(problem));
        }
        Ok(())
    }
}

fn refused(message: String) -> Error {
    Error::Invalid(format!("config.toml: {message}"))
}

fn invalid(table: &str, key: &str, message: &str) -> Error {
    let separator = if table.is_empty() { "" } else { "." };
    refused(format!("'{table}{separator}{key}' {message}"))
}

disktop_core::string_enum!(ConfigSource {
    File => "file",
    Defaults => "defaults",
});

#[derive(Clone, Debug, PartialEq)]
pub struct LoadedConfig {
    pub config: DisktopConfig,
    pub source: ConfigSource,
    pub problem: Option<String>,
}

pub fn load_config_file(config_file: &Path) -> LoadedConfig {
    let defaults = |problem| LoadedConfig {
        config: DisktopConfig::default(),
        source: ConfigSource::Defaults,
        problem,
    };
    let shown = config_file.display();
    let source = match read_own_file(config_file, MIB, true) {
        Ok(source) => source,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return defaults(None),
        Err(error) => return defaults(Some(format!("{shown} could not be read: {error}"))),
    };
    match parse_config_document(&source) {
        Ok(config) => LoadedConfig {
            config,
            source: ConfigSource::File,
            problem: None,
        },
        Err(error) => defaults(Some(format!("{shown} was not applied: {error}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::testing::make_pipe;
    use disktop_core::domain::models::EntryKind;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn parsed(source: &str) -> DisktopConfig {
        parse_config_document(source).unwrap()
    }

    fn rule(name: &str, setting: &str) -> String {
        format!(
            "[[rules]]\nname = \"{name}\"\n{setting}\nglobs = [\"*.iso\"]\nminimum_age_days = 30\nminimum_bytes = 0\nmaximum_count = 50\nmaximum_bytes = 10737418240\n"
        )
    }

    const DOWNLOADS: &str = "roots = [\"/home/example/Downloads\"]";

    #[test]
    fn the_shipped_example_documents_the_defaults() {
        let example = include_str!("../../../docs/config.example.toml");
        assert_eq!(parsed(example), DisktopConfig::default());
        assert!(example.contains("\nadministrator = \"ask\""));
        for source in ["", "# nothing set\n", "[alerts]\n"] {
            assert_eq!(parsed(source), DisktopConfig::default());
        }
        let defaults = DisktopConfig::default();
        assert_eq!(defaults.alerts.space_threshold_percent, 90.0);
        assert_eq!(defaults.find.stale_after_days, 183);
        assert_eq!(defaults.scan.max_index_bytes, 2_147_483_648);
        assert_eq!(defaults.managers.journal_keep_bytes, 536_870_912);
        assert_eq!(defaults.providers.large_log_bytes, 134_217_728);
    }

    #[test]
    fn a_document_overrides_only_what_it_names() {
        let mut expected = DisktopConfig {
            units: Units::Si,
            ..DisktopConfig::default()
        };
        expected.alerts.space_threshold_percent = 80.0;
        expected.scan.accounting = Accounting::Apparent;
        expected.scan.administrator = AdministratorAccess::Never;
        expected.cleanup.plan_expiry_minutes = 1440;
        expected.cleanup.additional_allowed_roots = vec!["/media/work".into()];
        expected.managers.journal_keep_bytes = 1_073_741_824;
        expected.providers.app_image_roots = vec!["/opt/appimages".into()];
        expected.providers.artifact_directories = vec!["node_modules".into(), ".turbo".into()];
        expected.providers.large_log_bytes = 1_048_576;
        let source = r#"
            units = "si"
            [alerts]
            space_threshold_percent = 80
            [scan]
            accounting = "apparent"
            administrator = "never"
            [cleanup]
            plan_expiry_minutes = 1440
            additional_allowed_roots = ["/media/work"]
            [managers]
            journal_keep_bytes = 1073741824
            [providers]
            app_image_roots = ["/opt/appimages"]
            artifact_directories = ["node_modules", ".turbo"]
            large_log_bytes = 1048576
        "#;
        assert_eq!(parsed(source), expected);
    }

    #[test]
    fn an_empty_array_is_a_choice_not_an_omission() {
        let config =
            parsed("rules = []\n[scan]\nexcludes = []\n[providers]\nartifact_directories = []\n");
        assert!(config.scan.excludes.is_empty());
        assert!(config.providers.artifact_directories.is_empty());
        assert!(config.rules.is_empty());
        let error = parse_config_document("units = []").unwrap_err().to_string();
        assert_eq!(error, "config.toml: 'units' expected one of iec, si");
    }

    #[test]
    fn a_setting_that_cannot_be_honoured_is_refused_by_name() {
        for (source, reason) in [
            (
                "[alerts]\nspace_treshold_percent = 80",
                "unknown setting 'alerts.space_treshold_percent'",
            ),
            (
                "[providers]\nmax_finding = 1",
                "unknown setting 'providers.max_finding'",
            ),
            ("bogus = 1", "unknown setting 'bogus'"),
            ("[danger]\nforce = true", "unknown section 'danger'"),
            ("[bogus]", "unknown section 'bogus'"),
            ("[units]", "unknown section 'units'"),
            ("[[units]]\nx = 1", "unknown section '[[units]]'"),
            (
                "[[policies]]\nname = \"x\"",
                "unknown section '[[policies]]'",
            ),
            ("[__proto__]\nunits = \"si\"", "__proto__"),
            ("[alerts]\n__proto__ = 1", "__proto__"),
            ("scan = 1", "'scan' must be a table"),
            ("[[scan]]\nkeep_scans = 1", "'scan' must be a table"),
            ("[rules]", "'rules' must be written as [[rules]] blocks"),
            ("rules = [1]", "'rules' must be written as [[rules]] blocks"),
            (
                "[alerts]\nspace_threshold_percent = 101",
                "'alerts.space_threshold_percent' expected an integer between 0 and 100",
            ),
            (
                "[alerts]\nspace_threshold_percent = -1",
                "between 0 and 100",
            ),
            (
                "[alerts]\nspace_threshold_percent = true",
                "expected an integer",
            ),
            ("[alerts]\nnotify = 1", "expected true or false"),
            (
                "[scan]\naccounting = \"guessed\"",
                "expected one of allocated, apparent",
            ),
            (
                "[scan]\nadministrator = \"always\"",
                "expected one of ask, never",
            ),
            (
                "[scan]\nexcludes = \"/x\"",
                "expected an array of quoted paths",
            ),
            ("[find]\nstale_after_days = 0", "between 1 and 3650"),
            ("[find]\nstale_after_days = 100000", "between 1 and 3650"),
            ("[snapshots]\nkeep_latest = 100000", "between 1 and 1000"),
            (
                "[cleanup]\nplan_expiry_minutes = 99999999999999999999",
                "'cleanup.plan_expiry_minutes' expected an integer",
            ),
            (
                "[managers]\njournal_keep_bytes = 1024",
                "between 16777216 and 1099511627776",
            ),
            ("[providers]\nlarge_log_bytes = 0", "between 1024"),
            (
                "[providers]\nmax_findings_per_provider = 0",
                "between 1 and 1000",
            ),
            (
                "[providers]\nmax_findings_per_provider = 100000",
                "between 1 and 1000",
            ),
            (
                "[providers]\napp_image_roots = [\"Applications\"]",
                "absolute",
            ),
            (
                "[providers]\napp_image_roots = [\"/opt/../etc\"]",
                "normalized",
            ),
            (
                "[providers]\nartifact_directories = [\"/etc\"]",
                "plain directory name",
            ),
            (
                "[providers]\nartifact_directories = [\"..\"]",
                "plain directory name",
            ),
            (
                "[providers]\nartifact_directories = [1]",
                "quoted directory names",
            ),
            (
                "[cleanup]\nadditional_allowed_roots = [\"relative/path\"]",
                "absolute",
            ),
        ] {
            let message = parse_config_document(source).unwrap_err().to_string();
            assert!(message.starts_with("config.toml: "), "{message}");
            assert!(message.contains(reason), "{source}: {message}");
        }
        for root in [
            "/",
            "/etc",
            "/usr/share",
            "/var",
            "/home",
            "/tmp",
            "/media",
            "/mnt",
        ] {
            let source = format!("[cleanup]\nadditional_allowed_roots = [\"{root}\"]");
            let message = parse_config_document(&source).unwrap_err().to_string();
            assert!(message.contains("protected"), "{message}");
        }
    }

    #[test]
    fn rules_are_read_in_order_with_their_limits() {
        let source = rule("old downloads", DOWNLOADS)
            + &rule(
                "build output",
                &format!("{DOWNLOADS}\nkinds = [\"directory\"]"),
            );
        let rules = parsed(&source).rules;
        assert_eq!(rules.len(), 2);
        assert_eq!(
            (rules[0].name.as_str(), rules[0].maximum_count),
            ("old downloads", 50)
        );
        assert_eq!(rules[1].kinds, [EntryKind::Directory]);
    }

    #[test]
    fn an_unsafe_rule_is_reported_rather_than_dropped() {
        for (source, reason) in [
            (rule("bad", "roots = [\"/etc\"]"), "'/etc'"),
            (
                rule("sneaky", &format!("{DOWNLOADS}\ncommand = \"rm -rf /\"")),
                "'command'",
            ),
            (
                rule("My rule", DOWNLOADS) + &rule("my-rule", DOWNLOADS),
                "cannot be told apart",
            ),
        ] {
            let message = parse_config_document(&source).unwrap_err().to_string();
            assert!(message.starts_with("config.toml: [[rules]] block "));
            assert!(message.contains(reason), "{message}");
        }
    }

    #[test]
    fn a_file_that_cannot_be_used_is_reported_never_ignored() {
        let root = tempfile::tempdir().unwrap();
        let at = |name: &str| root.path().join(name);
        make_pipe(&at("pipe.toml"));
        symlink("/dev/zero", at("endless.toml")).unwrap();
        fs::write(at("broken.toml"), "nonsense").unwrap();
        fs::write(at("real.toml"), "units = \"si\"\n").unwrap();
        symlink(at("real.toml"), at("linked.toml")).unwrap();

        for (name, reason) in [
            ("pipe.toml", "could not be read: "),
            ("endless.toml", "not a regular file"),
            ("broken.toml", "was not applied: config.toml line 1: "),
        ] {
            let loaded = load_config_file(&at(name));
            assert_eq!(loaded.source, ConfigSource::Defaults);
            assert_eq!(loaded.config, DisktopConfig::default());
            assert!(loaded.problem.unwrap().contains(reason), "{name}");
        }
        let missing = load_config_file(&at("missing.toml"));
        assert_eq!(
            (missing.source, missing.problem),
            (ConfigSource::Defaults, None)
        );
        let linked = load_config_file(&at("linked.toml"));
        assert_eq!((linked.source, linked.problem), (ConfigSource::File, None));
        assert_eq!(linked.config.units, Units::Si);
    }
}
