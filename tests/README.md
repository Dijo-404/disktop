# Black-box tests

Most of this drives the native executable: commands as a person runs them, and
`disktop __engine` over protocol v1. `unit/` tests the scripts and the launcher, the two
schema tests in `contract/` only check examples, and `package/` runs an installed package.
`support/binary.mjs` finds the executable at `DISKTOP_BIN`, or at `target/debug/disktop`
(`target/release/disktop` for a release benchmark). Each case runs with its own `HOME` and `XDG_*` under the system
temporary directory, and none of them reaches `sudo`.

    cargo build --bin disktop
    node --test tests/integration/*.test.mjs

Files share nothing, so any split of them can run at once, and none should take more than
about 30 seconds. Node already runs one file per core; use `--test-concurrency=N` to bound
that, or `--test-shard=1/3`, `2/3`, `3/3` to spread the files over machines or terminals:

    node --test --test-shard=1/3 tests/integration/*.test.mjs tests/pty/*.test.mjs tests/recovery/*.test.mjs

Run `performance/` alone; a busy machine changes what it measures.

| Variable | What it turns on |
| --- | --- |
| `DISKTOP_TEST_SSH=1` | the loopback SSH session |
| `DISKTOP_TEST_SYSTEMD=1` | installing the alert timer in this user's systemd instance |
| `DISKTOP_TEST_DESTINATION_FS=DIR` | moves to a second filesystem at `DIR` |
| `DISKTOP_TEST_REQUIRE_FILESYSTEM_FAULTS=1` | fails instead of skipping when mounts cannot be faked |

`node tests/support/managers-disposable.mjs apt|dnf|pacman` runs a real package manager in a
throwaway container. It mounts `DISKTOP_BIN`, or `target/debug/disktop`, which must run in
the Ubuntu, Fedora and Arch images. CI uses the release glibc build. A local build may need
a newer glibc than an image has, and then a static (musl) build works.
