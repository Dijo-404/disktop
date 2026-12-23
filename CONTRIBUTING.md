# Contributing to Disktop

Thank you for helping. Disktop deletes files, so changes are checked with care.

**State of the project.** `1.0.0` is published on npm and never changes. `2.0.0`, a native
Rust program, is in development and not released. These instructions do not authorise a
release.

## Start here

1. Read [AGENTS.md](AGENTS.md). It is short and holds the rules.
2. Read [docs/architecture.md](docs/architecture.md) to see where code belongs.
3. Find the row for your change in [PLAN.md](PLAN.md#feature-acceptance-matrix).

You need Linux, the Rust version in `rust-toolchain.toml`, and Node.js 24 or later. Node.js
runs the black-box tests and the release scripts. Disktop itself does not use it. Keep
`Cargo.lock` and `package-lock.json` committed.

```sh
npm ci
npm run build                 # target/debug/disktop
target/debug/disktop --help
```

## Scripts

| Command | What it does |
| --- | --- |
| `npm run build` | Builds the debug executable. |
| `npm run lint` | `cargo fmt --check`, and Clippy with every warning as an error. |
| `npm test` | Rust tests, then the unit and contract tests in JavaScript. |
| `npm run test:integration` | Runs the executable against temporary directories. |
| `npm run test:recovery` | Kills the engine during an action and reads the journal. |
| `npm run test:pty` | Runs the TUI in real terminals. |
| `npm run check` | All of the above. Run it before a pull request. |
| `npm run test:performance` | Memory and speed on a small tree. |
| `npm run bench` | The same with one million files and a release build. |
| `npm run fixtures -- standard` | Builds a tree of awkward files to try things on. |
| `npm run licenses` | Rewrites `THIRD_PARTY_NOTICES`. |
| `npm run build:release` | Builds the four release executables. |
| `npm run test:package` | Packs the npm package, installs it and runs it. |

`npm audit` and `cargo audit --deny warnings` check for known problems in dependencies. CI
runs `cargo-audit` 0.22.2.

The package test needs this machine's release executable:

```sh
node scripts/build-release.mjs --target host
npm run test:package
node scripts/build-release.mjs --clean
```

## Rules for code

- Put code in the right crate. A crate may use only the crates it depends on.
- `core`, `app`, `providers` and `tui` never start a process or change a file.
- Every change to a user's files goes through a reviewed plan, a confirmation, a fresh
  check, and the journal. Do not add another way.
- Never use a recursive delete or a command built from strings.
- Keep a path's exact bytes apart from the text shown for it.
- Say what is missing. An unread directory or a missing tool is never zero.
- **Write no comments.** The exceptions are a one-line `// SAFETY:` on `unsafe`, and one line
  where correct code looks wrong. Use good names and tests.
- A change to the JSON or the engine protocol changes its schema, a valid example, an
  invalid one when a new rule needs it, and the contract tests.
- A bug fix comes with a test that fails without it.
- For a new action, document whether it can be undone, what it needs, how it is cancelled,
  and what an incomplete result looks like.

## Test safety

Create destructive test trees under isolated temporary directories. Never aim cleanup tests at a developer's home, the CI runner home, or a real system cache. Use mount namespaces or VMs for bind mounts, symlink races, and privileged manager behavior. Test odd byte filenames, hardlinks, sparse files, permission failures, interruptions, and journal recovery for affected code. The Ubuntu, Fedora, and Arch CI container jobs are smoke checks of the build, the terminal tests, and the packed package; they are not a substitute for the host and VM checks in the support matrix.

`node tests/support/managers-disposable.mjs apt` runs the real privileged
package-cache gate in a disposable Ubuntu/Fedora/Arch container. It mounts the repository
read-only, uses a static build of Disktop, certifies a fixture-only cache
and grants the ordinary account sudo for the one fixed command. It verifies the reviewed
plan, durable journal, live removal and unchanged package database/sentinel. Docker is
required. Never enable `DISKTOP_TEST_REAL_MANAGER` directly on a host; the integration
test refuses that environment. CI and publication require all three enabled gates;
wrapper interrupt/cleanup tests use a non-mutating Docker fixture.
Run the same command with `dnf` and `pacman` in place of `apt` for the other managers.

Keep read-only fixtures independent of host state too. Swap-provider tests restrict
path facts to their temporary tree so `/swapfile` on a runner cannot become a fixture
finding. The terminal scan-interruption test uses a temporary tree and `--throttle 1`
to keep the real engine running until Ctrl+C arrives, including release builds in
minimal containers where `/usr` can be scanned before the key is sent.
Live inventory tests allow documented warnings about unreadable mounts while still
rejecting broken-pipe errors and stack traces when an output reader exits early.
The distro jobs also run Disktop as root. It then requires an install that root owns, and it
refuses to run from a checkout that another account owns.

Filesystem fault tests create private mount namespaces and disposable tmpfs filesystems.
They test full destinations, full journals, read-only sources and cross-device moves
without touching host mounts. A user namespace that hides the root-owned ancestors of
the journal is unsupported for mutation and explicitly skipped. Dedicated CI and publish
gates keep those identities visible in a disposable container, retain only mount
capability for the ordinary test account, mount the checkout read-only, and require
all fault cases without skips.

For the host's systemd user instance, run
`DISKTOP_TEST_SYSTEMD=1 node --test tests/integration/timer-host.test.mjs` after a build.
This uses throwaway unit files and runtime links, executes a fixture alert command,
then disables and removes its own links. It leaves an existing Disktop timer alone.

`DISKTOP_TEST_SSH=1 node --test tests/pty/ssh.test.mjs` exercises a real loopback SSH
PTY with temporary keys and a private, public-key-only sshd. It requires OpenSSH and
an ordinary user account; it never changes the system's SSH configuration. Quit and
SIGINT must restore every terminal setting at 80×24 with ASCII and `NO_COLOR`.

Tests on your machine must never call the real `sudo`; only the disposable containers above do. Terminal tests set `administrator = "never"` so that a scan
cannot reach it. Check an administrator scan by hand, as the
[tester guide](docs/tester-guide.md#administrator-scan-200) describes.

CI and the publish workflow both run `npm audit` and check `Cargo.lock` with
the pinned Cargo advisory checker. RustSec warnings and vulnerabilities block the
release; advisories are never suppressed just to obtain a passing gate.

## Pull requests

Keep a change focused on an owning module and its contracts. Include the relevant acceptance evidence in the pull request description. Update user documentation, schemas, and the support matrix alongside behavior changes. CI checks formatting, Clippy, every test suite, the performance budget, the four release executables, the packed package on x86-64, ARM64, glibc and musl, and Linux distribution smoke tests. All must pass.

## Releases

Only the release owner releases Disktop. A release needs:

1. every open gate in [PLAN.md](PLAN.md#quality-ci-and-publication-gate) closed, or deferred
   by the release owner in writing;
2. green CI on the exact reviewed commit, and a tag on that commit;
3. the release owner's decision;
4. approval in the protected GitHub environment `npm-publish`.

Four manual checks are deferred to testers since 2026-10-07: SMART health, ZFS, WSL, and
manager actions other than package caches. They stay unvalidated in the
[support matrix](docs/support-matrix.md) until somebody supplies evidence.

After you change a Rust dependency or a release tool, run `npm run licenses` and read the new
notices. The release build checks them, and `npm pack` refuses notices that are out of date.

**How the publish workflow works.** `publish.yml` is started by hand from `main` for the
reviewed tag, with the full commit SHA and a confirmation text.

- `build` checks the tag and versions, runs every gate, builds the four executables, packs
  the tarball once, and records its SHA-256.
- `verify` tests that same file on ARM64 glibc and on x86-64 and ARM64 musl.
- `publish` runs after approval. It builds nothing. It publishes that file with provenance,
  then checks the registry. It never publishes twice; only the check is repeated.

Only the publish job can see the npm token. It is a secret named `NPM_TOKEN`, or `DISKTOP` as
an alias. Use a short expiry and revoke it afterwards. Prefer npm trusted publishing once it
is set up for the package.

`prepublishOnly` refuses `npm publish` anywhere else. It prevents accidents. It is not a
security control, because `--ignore-scripts` skips it.

If the registry check fails after publishing, do not publish again. Check the registry
later. That is what happened with `1.0.0`.

### Publish 1.0.0

**`1.0.0` is already published. Do not create or move its tag, dispatch publication
again, unpublish it or rebuild its artifact.** Tag `v1.0.0` names
`3d6448560d19d75b27fce75765819d89f36be09e`.

[Publish run 37661525351](https://github.com/Dijo-404/disktop/actions/runs/37661525351)
passed its release build/artifact gates and protected approval. `npm publish`
succeeded, but the run's immediate registry check failed with 404 before the
version became available. The workflow remains recorded as failed. Later independent
registry artifact, clean consumer, npm signature and cryptographic provenance checks
passed. The
[read-only verification recovery run](https://github.com/Dijo-404/disktop/actions/runs/37667376793)
also passed against the existing registry release.

The public release can be checked without a publish credential:

```sh
npm view disktop@1.0.0 version dist.attestations --json
npm exec --yes --package=disktop@1.0.0 -- disktop --version
npm exec --yes --package=disktop@1.0.0 -- disktop --help
```

The exact released tarball is
[`disktop-1.0.0.tgz`](https://registry.npmjs.org/disktop/-/disktop-1.0.0.tgz), with
SHA-256 `a2deddd76c137e349370fb839b887baff14b3ec27c649f1ce809616bf8b39acd`.
For a signature audit, install the pinned version into a fresh prefix and run
`npm audit signatures --json --include-attestations` from that prefix. Do not treat
an eventual registry verification failure as a reason to republish an existing version.
Revoke the one-time publication credential after verification; never put it in a
command, issue or pull request.

`verify-release.yml` repeats these checks with read-only rights and no publish credential:

```sh
gh workflow run verify-release.yml --ref main \
  -f version=1.0.0 \
  -f expected_commit=3d6448560d19d75b27fce75765819d89f36be09e \
  -f expected_sha256=a2deddd76c137e349370fb839b887baff14b3ec27c649f1ce809616bf8b39acd
```

Publication records are maintained in repository documentation after release.
They do not modify the tagged source or published package. Keep every deferred
environment unvalidated until a tester supplies the evidence described in the guide.

### Mirror 1.0.0 to GitHub Packages

**`@dijo-404/disktop@1.0.0` is already published and public. Do not dispatch the
mirror again, delete it or republish it.** It is the npm tarball with only its
package name changed. `mirror-github-packages.yml` published it in
[run 42503754817](https://github.com/Dijo-404/disktop/actions/runs/42503754817).
The [release record](docs/release-readiness.md#github-packages-mirror) lists what was
checked and the attestation. Pull requests that touch the workflow or its scripts
still run its read-only `prepare` job. A dispatch would stop at the protected
`npm-publish` approval, and GitHub Packages refuses a version that already exists.

Installing needs a token even for a public package: a personal access token
(classic) with `read:packages`, entered as the password here:

```sh
npm login --scope=@dijo-404 --auth-type=legacy --registry=https://npm.pkg.github.com
npm install -g @dijo-404/disktop@1.0.0
gh attestation verify dijo-404-disktop-1.0.0.tgz --repo Dijo-404/disktop
```

The last command checks a downloaded copy of the mirror tarball. Get the copy
with `npm pack @dijo-404/disktop@1.0.0`.

## Tests that need a second filesystem

`disktop clean plan --operation move` refuses a destination on the source's own
filesystem, so the end-to-end move tests in `tests/integration/actions-publish.test.mjs` need two.
Most development hosts have only one that Disktop is willing to publish into: `/dev/shm`
and `/run/user` are usually the other writable mounts and both sit below a protected
root. Those tests skip out loud rather than passing silently.

Set `DISKTOP_TEST_DESTINATION_FS` to a writable directory on a second filesystem to run
them:

~~~bash
DISKTOP_TEST_DESTINATION_FS=/mnt/scratch npm run test:integration
~~~

The copy, verification, publication, and source-disposal sequence itself is covered
without this by the engine's own tests in `crates/engine/src/`, which run
within one filesystem; what the variable adds is the real cross-device path end to end.
