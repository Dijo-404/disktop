use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::{
    Finding, FindingCategory, FindingConfidence, SizeBasis, finding_size,
};
use disktop_core::domain::models::{Bytes, Capability, EntryKind, Warning};
use disktop_core::domain::paths::{RawPath, is_absolute_normalized};
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use super::is_whole_number;
use crate::support::{
    FindingInput, absolute_path, available, basename, build_finding, child_directories, join_path,
    missing_tool, parent_of, safe_slug, safe_text, under_home,
};

const ID: &str = "storage.steam";
const VERSION: u32 = 1;
const MANIFEST_BYTES: usize = 64 * 1024;

const LIBRARY_ROOTS: [&[&str]; 4] = [
    &[".local", "share", "Steam", "steamapps"],
    &[".steam", "steam", "steamapps"],
    &[".steam", "root", "steamapps"],
    &[
        ".var",
        "app",
        "com.valvesoftware.Steam",
        ".local",
        "share",
        "Steam",
        "steamapps",
    ],
];

#[derive(Clone, Copy, Debug, Default)]
pub struct SteamProvider;

impl SteamProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for SteamProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::GameData]
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<Capability> {
        let libraries = library_roots(environment)?.len();
        Ok(if libraries > 0 {
            available(format!("{libraries} Steam library directories exist."))
        } else {
            missing_tool("No Steam library exists under this home directory.")
        })
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        _cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let mut findings = Vec::new();
        let mut warnings = Vec::new();

        for library in library_roots(environment)? {
            for entry in environment.paths.list(&library)? {
                let name = basename(&entry);
                if !name.starts_with("appmanifest_") || !name.ends_with(".acf") {
                    continue;
                }
                let text = environment.paths.read_text(&entry, MANIFEST_BYTES)?;
                let Some(manifest) = text.as_deref().and_then(parse_manifest) else {
                    warnings.push(unreadable(&entry, "could not be read as a Steam manifest."));
                    continue;
                };
                if manifest.size_on_disk.is_none() {
                    warnings.push(unreadable(
                        &entry,
                        &format!(
                            "does not state a usable SizeOnDisk, so {} has no size from Steam.",
                            safe_text(manifest.name, 120)
                        ),
                    ));
                }
                let directory = join_path(&library, &["common", manifest.install_directory]);
                findings.push(game_finding(directory, &manifest)?);
            }

            for prefix in child_directories(environment, &join_path(&library, &["compatdata"]))? {
                findings.push(prefix_finding(prefix));
            }
        }

        Ok(DiscoveryResult {
            findings,
            warnings,
            complete: true,
        })
    }
}

fn unreadable(entry: &RawPath, problem: &str) -> Warning {
    Warning {
        path: Some(entry.clone()),
        ..Warning::new(
            "unreadable-manifest",
            format!("{} {problem}", entry.display()),
        )
    }
}

struct Manifest<'a> {
    app_id: &'a str,
    name: &'a str,
    install_directory: &'a str,
    size_on_disk: Option<Bytes>,
}

fn game_finding(path: RawPath, manifest: &Manifest) -> Result<Finding> {
    let app_id = manifest.app_id;
    Ok(build_finding(FindingInput {
        slug: format!("app-{app_id}"),
        title: format!("Steam game {}", safe_text(manifest.name, 120)),
        evidence: vec![
            format!(
                "appmanifest_{app_id}.acf names {} as its install directory.",
                safe_text(manifest.install_directory, 120)
            ),
            "Reinstalling means downloading the whole game again; saved games usually live elsewhere."
                .into(),
        ],
        paths: vec![path],
        size: match manifest.size_on_disk {
            None => finding_size(
                None,
                SizeBasis::Unknown,
                "Steam's manifest does not state a usable size for this game.",
            ),
            bytes => finding_size(
                bytes,
                SizeBasis::ManagerReported,
                "Steam's own SizeOnDisk figure: what it downloaded, not what the filesystem allocated.",
            ),
        }?,
        actions: vec![ActionOperation::Manager],
        regeneration_cost: Some("Re-downloaded through Steam, at the size above.".into()),
        ..FindingInput::new(ID, VERSION, FindingCategory::GameData)
    }))
}

fn prefix_finding(path: RawPath) -> Finding {
    let name = basename(&path);
    build_finding(FindingInput {
        slug: format!("compatdata-{}", safe_slug(&name, 48)),
        title: format!("Proton prefix for app {name}"),
        evidence: vec![
            "A Windows environment Proton built for one game, with whatever that game wrote into it."
                .into(),
            "Some games keep their saves here rather than in the Steam cloud.".into(),
        ],
        paths: vec![path],
        confidence: FindingConfidence::Uncertain,
        actions: vec![ActionOperation::Trash],
        regeneration_cost: Some(
            "Rebuilt on the next launch, losing anything the game stored inside it.".into(),
        ),
        ..FindingInput::new(ID, VERSION, FindingCategory::GameData)
    })
}

fn quoted_pairs(text: &str) -> Vec<(&str, &str)> {
    let mut pairs = Vec::new();
    for line in text.lines() {
        let mut parts = line.split('"').skip(1);
        while let (Some(key), Some(gap), Some(value), Some(_)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        {
            if !key.is_empty() && gap.trim().is_empty() {
                pairs.push((key, value));
            }
        }
    }
    pairs
}

fn parse_manifest(text: &str) -> Option<Manifest<'_>> {
    let pairs = quoted_pairs(text);
    let field = |wanted: &str| {
        pairs
            .iter()
            .rfind(|(key, _)| key.eq_ignore_ascii_case(wanted))
            .map(|(_, value)| *value)
    };
    let manifest = Manifest {
        app_id: field("appid").filter(|id| is_whole_number(id))?,
        name: field("name")?,
        install_directory: field("installdir")?,
        size_on_disk: field("sizeondisk")
            .filter(|size| is_whole_number(size))
            .and_then(|size| size.parse().ok()),
    };
    let escapes = matches!(manifest.install_directory, "" | "." | "..")
        || manifest.install_directory.contains(['/', '\\']);
    (!escapes).then_some(manifest)
}

struct Library {
    path: RawPath,
    identity: (u64, u64),
    links: usize,
}

fn library_roots(environment: &DiscoveryEnvironment) -> Result<Vec<RawPath>> {
    let mut libraries: Vec<Library> = Vec::new();
    for segments in LIBRARY_ROOTS {
        add_library(
            environment,
            &mut libraries,
            under_home(environment, segments),
        )?;
    }

    let known: Vec<RawPath> = libraries
        .iter()
        .map(|library| library.path.clone())
        .collect();
    for library in known {
        let folders = environment
            .paths
            .read_text(
                &join_path(&library, &["libraryfolders.vdf"]),
                MANIFEST_BYTES,
            )?
            .unwrap_or_default();
        for (key, value) in quoted_pairs(&folders) {
            if key != "path" {
                continue;
            }
            if let Some(declared) = absolute_path(Some(&value.replace("\\\\", "/")))
                && is_absolute_normalized(declared.bytes())
            {
                add_library(
                    environment,
                    &mut libraries,
                    join_path(&declared, &["steamapps"]),
                )?;
            }
        }
    }
    Ok(libraries.into_iter().map(|library| library.path).collect())
}

fn add_library(
    environment: &DiscoveryEnvironment,
    libraries: &mut Vec<Library>,
    path: RawPath,
) -> Result<()> {
    let Some(facts) = environment.paths.facts(&path)? else {
        return Ok(());
    };
    let library = Library {
        links: symlink_components(environment, &path)?,
        identity: (facts.device, facts.inode),
        path,
    };
    match libraries
        .iter_mut()
        .find(|known| known.identity == library.identity)
    {
        Some(known) if library.links < known.links => *known = library,
        Some(_) => {}
        None => libraries.push(library),
    }
    Ok(())
}

fn symlink_components(environment: &DiscoveryEnvironment, path: &RawPath) -> Result<usize> {
    let mut links = 0;
    let mut current = path.clone();
    while current.bytes().len() > 1 {
        let facts = environment.paths.facts(&current)?;
        links += usize::from(facts.is_some_and(|facts| facts.kind == EntryKind::Symlink));
        current = parent_of(&current);
    }
    Ok(links)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{
        Tree, assert_printable, at, codes, discover, displays, environment, status,
    };
    use disktop_core::domain::models::CapabilityStatus;

    const APPS: &str = "/h/.local/share/Steam/steamapps";

    fn manifest(id: &str, name: &str, directory: &str, size: &str) -> String {
        format!(
            "\"AppState\"\n{{\n\t\"appid\"\t\t\"{id}\"\n\t\"name\"\t\t\"{name}\"\n\t\"installdir\"\t\t\"{directory}\"\n\t\"SizeOnDisk\"\t\t\"{size}\"\n}}\n"
        )
    }

    fn installed() -> Tree {
        Tree::default()
            .file(
                &format!("{APPS}/appmanifest_70.acf"),
                &manifest("70", "Half-Life", "Half-Life", "4294967296"),
            )
            .dir(&format!("{APPS}/compatdata/70/pfx"))
    }

    #[test]
    fn a_game_carries_steams_own_size_and_its_prefix_is_separate() {
        let result = discover(&SteamProvider, &environment(installed()));
        assert_eq!(result.findings.len(), 2);
        assert!(result.warnings.is_empty());
        let game = at(&result.findings, &format!("{APPS}/common/Half-Life"));
        assert_eq!(game.size.bytes, Some(4_294_967_296));
        assert_eq!(game.size.basis, SizeBasis::ManagerReported);
        assert!(game.size.explanation.contains("Steam"));
        let prefix = at(&result.findings, &format!("{APPS}/compatdata/70"));
        assert_eq!(prefix.category, FindingCategory::GameData);
        assert_eq!(prefix.available_action_ids, [ActionOperation::Trash]);
    }

    #[test]
    fn unusable_manifests_warn_and_never_escape_the_library() {
        for (text, findings) in [
            (manifest("9", "Broken Game", "Broken", "not a number"), 1),
            (manifest("9", "Escaping", "../../../../etc", "1024"), 0),
            (manifest("9", "Escaping", "..", "1024"), 0),
            (manifest("9", "Escaping", "a\\b", "1024"), 0),
            (manifest("x", "No id", "Game", "1024"), 0),
            ("garbage".into(), 0),
        ] {
            let tree = Tree::default().file(&format!("{APPS}/appmanifest_9.acf"), &text);
            let result = discover(&SteamProvider, &environment(tree));
            assert_eq!(result.findings.len(), findings, "{text}");
            assert_eq!(codes(&result), ["unreadable-manifest"], "{text}");
            for finding in result.findings {
                assert_eq!(finding.size.bytes, None);
                assert_eq!(finding.size.basis, SizeBasis::Unknown);
            }
        }
    }

    #[test]
    fn a_manifest_cannot_command_the_terminal() {
        let tree = Tree::default().file(
            &format!("{APPS}/appmanifest_4242.acf"),
            &manifest("4242", "Game\u{1b}[31mRED", "My Game", "?"),
        );
        let result = discover(&SteamProvider, &environment(tree));
        assert_printable(&result.findings);
        assert!(!result.warnings[0].message.contains('\u{1b}'));
    }

    #[test]
    fn a_library_reached_through_symlinks_is_listed_once_under_its_real_path() {
        let linked = installed()
            .link("/h/.steam/steam", "/h/.local/share/Steam")
            .link("/h/.steam/root", "/h/.local/share/Steam");
        let result = discover(&SteamProvider, &environment(linked));
        assert_eq!(
            displays(&result.findings),
            [
                format!("{APPS}/common/Half-Life"),
                format!("{APPS}/compatdata/70")
            ]
        );

        let real = "/h/.steam/debian-installation";
        let declared = Tree::default()
            .dir(&format!("{real}/steamapps/compatdata/570"))
            .file(
                &format!("{real}/steamapps/libraryfolders.vdf"),
                &format!("\"0\"\n{{\n\t\"path\"\t\t\"{real}\"\n}}\n"),
            )
            .link("/h/.steam/steam", real)
            .link("/h/.steam/root", real);
        let result = discover(&SteamProvider, &environment(declared));
        assert_eq!(
            displays(&result.findings),
            [format!("{real}/steamapps/compatdata/570")]
        );
    }

    #[test]
    fn declared_libraries_on_other_disks_are_read_and_relative_ones_are_not() {
        let tree = installed()
            .file(
                &format!("{APPS}/libraryfolders.vdf"),
                "\"path\" \"/disk\"\n\"path\" \"/disk/../etc\"\n\"path\" \"games\"\n\"path\" \"/gone\"\n",
            )
            .dir("/disk/steamapps/compatdata/8")
            .dir("/etc/steamapps/compatdata/9");
        let environment = environment(tree);
        let roots: Vec<String> = library_roots(&environment)
            .unwrap()
            .iter()
            .map(RawPath::display)
            .collect();
        assert_eq!(roots, [APPS, "/disk/steamapps"]);
    }

    #[test]
    fn no_library_is_a_missing_tool() {
        assert_eq!(
            status(&SteamProvider, &environment(Tree::default())),
            CapabilityStatus::MissingTool
        );
    }
}
