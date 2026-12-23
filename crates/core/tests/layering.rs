use std::fs;
use std::path::{Path, PathBuf};

fn crates() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn sources(directory: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(directory).unwrap();
    entries
        .flat_map(|entry| match entry.unwrap().path() {
            path if path.is_dir() => sources(&path),
            path => vec![path],
        })
        .collect()
}

fn shipped(text: &str) -> &str {
    let tests = text.match_indices("#[cfg(test)]\n").find(|(at, marker)| {
        let item = text[at + marker.len()..].lines().next().unwrap_or("");
        item.contains("mod ") && item.ends_with('{')
    });
    &text[..tests.map_or(text.len(), |(at, _)| at)]
}

fn assert_never_names(directory: &str, forbidden: &[&str]) {
    let files = sources(&crates().join(directory));
    assert!(!files.is_empty());
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        let shipped = shipped(&text);
        for name in forbidden {
            assert!(!shipped.contains(name), "{} names {name}", file.display());
        }
    }
}

#[test]
fn a_crate_depends_only_on_the_layers_below_it() {
    for (name, allowed) in [
        ("core", &[][..]),
        ("app", &["core"]),
        ("engine", &["core"]),
        ("providers", &["core"]),
        ("storage", &["core"]),
        ("tui", &["core", "app"]),
        ("platform", &["core", "storage"]),
    ] {
        let manifest = fs::read_to_string(crates().join(name).join("Cargo.toml")).unwrap();
        let (_, dependencies) = manifest.split_once("[dependencies]").unwrap();
        let found: Vec<&str> = dependencies
            .lines()
            .filter_map(|line| line.strip_prefix("disktop-")?.split(['.', ' ']).next())
            .collect();
        assert_eq!(found, allowed, "{name}");
    }
}

#[test]
fn the_inner_layers_never_touch_a_file_a_process_or_the_network() {
    let forbidden = ["fs::", "std::fs", "std::process", "std::net"];
    for directory in ["core/src", "app/src", "providers/src", "tui/src"] {
        assert_never_names(directory, &forbidden);
    }
    assert_never_names("core/src/domain", &["crate::ports"]);
    let adapters = ["disktop_platform", "disktop_storage", "disktop_engine"];
    assert_never_names("cli/src/commands", &[&forbidden[..], &adapters].concat());
}
