use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::FindingCategory;

use super::roots::{CACHE, CacheRoot, RootsProvider};

const ROOTS: &[CacheRoot] = &[
    CacheRoot {
        slug: "npm",
        path: ".npm/_cacache",
        title: "npm cache",
        evidence: "Package tarballs and metadata npm keeps so a reinstall skips the registry.",
        regeneration_cost: "Re-downloaded on the next install that needs a package.",
        ..CACHE
    },
    CacheRoot {
        slug: "yarn-classic",
        path: ".cache/yarn",
        title: "Yarn 1 cache",
        evidence: "Unpacked packages Yarn 1 reuses across projects.",
        regeneration_cost: "Re-downloaded on the next install.",
        ..CACHE
    },
    CacheRoot {
        slug: "yarn-berry",
        path: ".yarn/berry/cache",
        title: "Yarn Berry cache",
        evidence: "Zipped packages Yarn Berry shares between projects.",
        regeneration_cost: "Re-downloaded on the next install.",
        ..CACHE
    },
    CacheRoot {
        slug: "pnpm-store",
        path: ".local/share/pnpm/store",
        title: "pnpm content store",
        evidence: "pnpm hardlinks project dependencies out of this store, so removing it forces every project to reinstall.",
        regeneration_cost: "Re-downloaded, and every existing node_modules has to be rebuilt from it.",
        ..CACHE
    },
    CacheRoot {
        slug: "pnpm-store-legacy",
        path: ".pnpm-store",
        title: "pnpm content store (older location)",
        evidence: "The store location older pnpm versions used.",
        regeneration_cost: "Re-downloaded, and every existing node_modules has to be rebuilt from it.",
        ..CACHE
    },
    CacheRoot {
        slug: "pip",
        path: ".cache/pip",
        title: "pip cache",
        evidence: "Wheels and HTTP responses pip keeps so a reinstall skips the index.",
        regeneration_cost: "Re-downloaded, and any wheel that had to be built is built again.",
        ..CACHE
    },
    CacheRoot {
        slug: "uv",
        path: ".cache/uv",
        title: "uv cache",
        evidence: "Packages and build artifacts uv keeps between resolutions.",
        regeneration_cost: "Re-downloaded on the next resolution.",
        ..CACHE
    },
    CacheRoot {
        slug: "cargo-registry",
        path: ".cargo/registry",
        title: "Cargo registry cache",
        evidence: "Downloaded crate sources and the registry index.",
        regeneration_cost: "Re-downloaded on the next build that needs a crate.",
        ..CACHE
    },
    CacheRoot {
        slug: "cargo-git",
        path: ".cargo/git",
        title: "Cargo git dependency checkouts",
        evidence: "Cloned repositories for dependencies that come from git rather than the registry.",
        regeneration_cost: "Re-cloned on the next build that needs them.",
        ..CACHE
    },
    CacheRoot {
        slug: "go-mod",
        path: "go/pkg/mod",
        title: "Go module cache",
        evidence: "Go writes this cache read-only, so ordinary removal fails; `go clean -modcache` is how it is meant to go.",
        regeneration_cost: "Re-downloaded on the next build.",
        actions: &[ActionOperation::Manager],
        ..CACHE
    },
    CacheRoot {
        slug: "go-build",
        path: ".cache/go-build",
        title: "Go build cache",
        evidence: "Compiled package objects Go reuses between builds.",
        regeneration_cost: "Rebuilt on the next build, which will be slower once.",
        ..CACHE
    },
    CacheRoot {
        slug: "maven",
        path: ".m2/repository",
        title: "Maven local repository",
        evidence: "Downloaded dependencies, and anything installed locally by `mvn install`, which has no other copy.",
        regeneration_cost: "Re-downloaded, except for artifacts that were only ever installed locally.",
        ..CACHE
    },
    CacheRoot {
        slug: "gradle",
        path: ".gradle/caches",
        title: "Gradle cache",
        evidence: "Downloaded dependencies and compiled build scripts.",
        regeneration_cost: "Re-downloaded, and the next build runs without its incremental state.",
        ..CACHE
    },
    CacheRoot {
        slug: "composer",
        path: ".cache/composer",
        title: "Composer cache",
        evidence: "Package archives and metadata Composer reuses between projects.",
        regeneration_cost: "Re-downloaded on the next install.",
        ..CACHE
    },
    CacheRoot {
        slug: "nuget",
        path: ".nuget/packages",
        title: "NuGet package cache",
        evidence: "Extracted packages shared between .NET projects.",
        regeneration_cost: "Re-downloaded on the next restore.",
        ..CACHE
    },
];

pub fn create_language_cache_provider() -> RootsProvider {
    RootsProvider {
        id: "cache.language",
        version: 1,
        categories: &[FindingCategory::LanguageCache],
        what: "language package caches",
        roots: ROOTS,
    }
}
