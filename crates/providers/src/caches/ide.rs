use disktop_core::domain::findings::FindingCategory;

use super::roots::{CACHE, CacheRoot, RootsProvider};

const ROOTS: &[CacheRoot] = &[
    CacheRoot {
        slug: "jetbrains-cache",
        path: ".cache/JetBrains",
        title: "JetBrains IDE caches",
        evidence: "Project indexes and compiler caches an IDE rebuilds on the next open.",
        regeneration_cost: "Re-indexed when the project is next opened, which takes minutes on a large project.",
        ..CACHE
    },
    CacheRoot {
        slug: "jetbrains-data",
        path: ".local/share/JetBrains",
        title: "JetBrains plugins and local history",
        evidence: "Installed plugins and local file history, not cache: local history is the only copy of changes never committed.",
        regeneration_cost: "Plugins reinstall; local history does not come back.",
        active: true,
        ..CACHE
    },
    CacheRoot {
        slug: "vscode-cache",
        path: ".config/Code/Cache",
        title: "VS Code network cache",
        evidence: "Responses VS Code caches between launches.",
        regeneration_cost: "Refetched on the next launch.",
        ..CACHE
    },
    CacheRoot {
        slug: "vscode-cached-data",
        path: ".config/Code/CachedData",
        title: "VS Code compiled script cache",
        evidence: "Compiled script data for the installed version; rebuilt on the next launch.",
        regeneration_cost: "Rebuilt on the next launch, which is slower once.",
        ..CACHE
    },
    CacheRoot {
        slug: "vscode-extensions",
        path: ".vscode/extensions",
        title: "VS Code extensions",
        evidence: "Installed extensions, with whatever state each one keeps. Not cache.",
        regeneration_cost: "Reinstalled one by one, losing any extension state that was not synced.",
        active: true,
        ..CACHE
    },
    CacheRoot {
        slug: "android-sdk",
        path: "Android/Sdk",
        title: "Android SDK",
        evidence: "Platforms, build tools, and system images a project builds against. Not cache.",
        regeneration_cost: "Re-downloaded through the SDK manager, which is gigabytes.",
        active: true,
        ..CACHE
    },
    CacheRoot {
        slug: "android-avd",
        path: ".android/avd",
        title: "Android virtual devices",
        evidence: "Emulator images with their installed applications and data. Not cache.",
        regeneration_cost: "Recreated empty: anything installed inside an emulator is gone.",
        active: true,
        ..CACHE
    },
    CacheRoot {
        slug: "android-caches",
        path: ".android/cache",
        title: "Android tooling cache",
        evidence: "Downloaded tooling metadata the SDK manager refetches.",
        regeneration_cost: "Refetched on the next SDK operation.",
        ..CACHE
    },
];

pub fn create_ide_cache_provider() -> RootsProvider {
    RootsProvider {
        id: "cache.ide",
        version: 1,
        categories: &[FindingCategory::IdeCache],
        what: "IDE and SDK directories",
        roots: ROOTS,
    }
}
