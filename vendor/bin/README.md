# Bundled executables

A release packages four `disktop` executables here. Only this file is committed;
`npm run build:release` writes the rest and the package ships them.

| File | Target | Built as |
| --- | --- | --- |
| `disktop-linux-x64-gnu` | x86-64, glibc | `x86_64-unknown-linux-gnu`, linked against glibc 2.28 symbols at most |
| `disktop-linux-x64-musl` | x86-64, musl | `x86_64-unknown-linux-musl`, static |
| `disktop-linux-arm64-gnu` | ARM64, glibc | `aarch64-unknown-linux-gnu`, linked against glibc 2.28 symbols at most |
| `disktop-linux-arm64-musl` | ARM64, musl | `aarch64-unknown-linux-musl`, static |
| `SHA256SUMS` | | one `sha256sum` line per executable above |

Check an installation from this directory:

~~~sh
sha256sum --check --strict SHA256SUMS
~~~

`bin/disktop` runs one of them: the glibc build when the machine has that loader and
glibc 2.28 or later, otherwise the static musl build. It does not check checksums; the
release build, both workflows, and `tests/package/` do.

## Building them

~~~sh
node scripts/build-release.mjs                  # all four; needs zig and cargo-zigbuild
node scripts/build-release.mjs --target host    # this machine's executable only
node scripts/build-release.mjs --clean          # remove what the script wrote
~~~

Every target is built `--release --locked` with `cargo zigbuild`, at the versions pinned in
`.github/actions/release-toolchain/action.yml`. `--target host` falls back to plain
`cargo build` when zig is absent; that executable's glibc floor is then this machine's own.

Before recording an executable the script checks its ELF machine, program interpreter,
stripping, and glibc floor against its name. It then writes `SHA256SUMS`, confirms that
`sha256sum` accepts it, and asks every executable this machine can run for `hello`, which
must report the package version and the build checksum.

The build checksum is the SHA-256 of the sources: `Cargo.toml`, `Cargo.lock`,
`rust-toolchain.toml`, every file under `crates/`, and the target. Recompute it from a
tagged tree with
`node scripts/build-release.mjs --print-build-checksum --target <target>`. A development
build reports `null`.
