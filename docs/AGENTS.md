# Agent guide for Disktop

Disktop shows what fills Linux disks and frees space safely. It is one native Rust
executable, `disktop`, with a TUI, a CLI and JSON output.

Read [PLAN.md](PLAN.md) for scope and open gates,
[docs/architecture.md](architecture.md) for where code belongs, and
[docs/safety.md](safety.md) before touching anything that changes files.

## Release state

- **`1.0.0` is published and immutable.** npm published it on 2026-10-07 and it was
  verified independently. The [release record](release-readiness.md) names its tag,
  commit and tarball. It also records that the original workflow's registry check failed
  and that later verification succeeded. Never move `v1.0.0`, rebuild its artifact, or
  publish that version again. It was TypeScript with a Rust helper; that source is only at
  the tag.
- **The GitHub Packages mirror `@dijo-404/disktop@1.0.0` is not a rebuild.** It is the
  published npm tarball with only its package name changed. It was published once, and the
  workflow and script that did it are removed. The
  [release record](release-readiness.md#github-packages-mirror) links them. Do not
  publish it again.
- **`2.0.0` is published and immutable.** npm published it on 2026-12-24 and it was
  verified. It is the `latest` version. Never move `v2.0.0`, rebuild its artifact, or publish
  it again. A change after it needs a new version. The [release record](release-readiness.md)
  has the evidence. Do not claim a test, platform or publication result that you have not
  seen. Evidence from one version does not carry over to another.
- **Release rule.** A release needs the open gates in PLAN.md, a reviewed commit with green
  CI, the release owner's decision, and approval of the protected publish workflow. After
  publishing, a registry install and the provenance are verified. `prepublishOnly` refuses
  anywhere else.
- **Deferred manual checks.** On **2026-10-07** the release owner deferred four checks to
  testers: real SMART health, ZFS, WSL, and manager actions other than package caches. They
  are still **unvalidated**. Keep them so in
  [docs/support-matrix.md](support-matrix.md) until a tester supplies evidence
  ([guide](tester-guide.md)). The deferral does not mark any of them passed. It waives
  no automated safety, CI, advisory, performance or package gate.

## Layout

| Crate | Holds | Depends on |
| --- | --- | --- |
| `crates/core` | Domain types, policy, and the ports. No I/O. | nothing of ours |
| `crates/app` | Use cases and report renderers. | core |
| `crates/storage` | Config, XDG paths, plans, snapshots, report files. | core |
| `crates/platform` | Linux adapters: inventory, managers, `sudo`, the engine client. | core, storage |
| `crates/providers` | Detectors that return findings. | core |
| `crates/engine` | Tree walk, index, hashing, file changes, the journal. | core |
| `crates/tui` | The full-screen interface. | core, app |
| `crates/cli` | The executable, the commands, the composition root. | all |

- The crate graph is the layering. Never add a dependency to get around it. What Cargo
  cannot see, `crates/core/tests/layering.rs` and review enforce: `core`, `app`,
  `providers` and `tui` start no process and change no file.
- `crates/cli/src/composition.rs` is the only place that builds an adapter. Everything else
  receives its services as arguments.
- The engine is the same executable started as `disktop __engine`. It speaks JSON Lines
  over pipes. See [docs/native-protocol.md](native-protocol.md).
- Tests under `tests/` are JavaScript and drive the executable. Rust unit tests sit beside
  the code. Node.js is a development tool, not a runtime requirement.

## Safety rules

These have no exceptions.

- Every change follows one path: plan, review, confirm, check again, journal the intent,
  act, journal the outcome. Do not add a path around it. A new mutation belongs in
  `crates/engine/src/actions/`.
- A plan fixes the operation, targets, destination and expiry. Nothing is chosen at apply
  time. `--permanent` only acknowledges a plan that is already irreversible.
- Trash is the default. Permanent deletion is separate.
- Protected roots, mount roots, nested mounts, symlinks and unsafe shared-writable parents
  are refused. There is no `--force`. The lists live once, in
  `crates/core/src/domain/protected_paths.rs`; the engine checks them again from its own
  side.
- Never call a recursive delete, never build a shell command, and never change files from a
  provider, a view or a command handler.
- A digest groups candidates. Only a byte-for-byte compare allows releasing one copy
  because another exists ([ADR 0006](adr/0006-content-identity-and-archive-dependencies.md)).
- Publish an output without replacing anything, verify it, and only then touch the source.
- An item with an intent and no outcome is `uncertain`. Never report it as done.
- A result keeps selected bytes, bytes moved to Trash, and observed free-space change
  apart. Never add them up.
- Manager commands come from fixed templates in `crates/core/src/domain/managers.rs`. A
  plan file never stores a command. The tool allowlist in `crates/platform/src/tools.rs`
  matches whole argument lists. A named container volume is never offered
  ([ADR 0007](adr/0007-manager-adapters-and-scoped-privilege.md)).
- If a kernel feature, tool or permission is missing, say why and refuse. Never fall back
  to something less safe.

## Administrator rights

[ADR 0008](adr/0008-native-rust-and-administrator-scans.md) has the reasons.

- Disktop runs as the ordinary user. Two things use `sudo`: an administrator scan, and one
  reviewed manager command at a time.
- An administrator scan starts `disktop __engine --reader UID:GID:GROUPS`. Before it reads
  any input it becomes that user again, keeps only `CAP_DAC_READ_SEARCH`, checks that this
  worked, and accepts only `hello`, `scan` and `cancel`. Do not add an operation to it.
- `sudo` never starts the engine and reads the password in one step. Write a password only
  to a `sudo -S … -v` process.
- A password goes only through `sudo`'s stdin, held in `core::ports::admin::Secret`. Never
  put it in an argument, the environment, a log, the journal, an error, or TUI state.
- Every change from the TUI asks for the password again, even seconds later. It confirms
  intent; it does not make Disktop root. Files owned by root stay refused.
- `--sudo` fails when access is refused. The default falls back to an ordinary scan with
  `scan-not-administrator`. A run without a terminal never escalates on its own.
- Under EUID 0, Disktop runs only from an install that root owns, and changes no file
  itself.

## Contracts

- **Paths are bytes.** `bytesBase64` is the only value an operation may use. `display` is
  sanitised text for people.
- **Numbers** in JSON for bytes, inodes, counts and nanoseconds are decimal strings.
- **Unknown is never zero.** A size names its basis. A missing tool is a capability state.
- **Incomplete is said.** `complete: false` always has a warning. A directory that was not
  entered carries its reason in `notEntered`.
- **Scans.** One filesystem unless asked. A hardlinked file counts once; the other names
  are `shared`. A directory row is its whole subtree. `scan_reaches` in
  `crates/core/src/domain/paths.rs` is the only answer to "which scan covers this path".
  Btrfs snapshots are listed and not counted in an administrator scan.
- **Snapshots** compare only when roots, filesystem, excludes, accounting, mount policy and
  `administrator` match.
- **Providers** return findings and never measure, run a command or delete. Commands go
  through the tool port. Register a detector in one place, `crates/providers/src/lib.rs`.
- **Rules** in `config.toml` are data. No field can become a command.
- **TUI.** Views are pure functions of state. Every string from the disk is sanitised
  before it is drawn. Each task has its own cancel token and a generation check. A running
  change is never abandoned. No single key changes anything.
- **Reports** neutralise CSV formulas, escape HTML, carry no script, and never replace a
  file.
- **Schemas** in `schemas/` are normative. Change a contract, its schema, examples, tests
  and documents in the same commit.
- **Packaging.** `vendor/bin/disktop-linux-{x64,arm64}-{gnu,musl}`, `SHA256SUMS` and the
  launcher `bin/disktop`. `package.json` `files` is an allowlist.
  `tests/unit/release-contract.test.mjs` fails when names differ. Checksums are checked at
  build, in CI and in the package tests, not at startup.
- **Performance.** `npm run bench` measures the budget in
  [ADR 0002](adr/0002-native-helper-and-index.md). Investigate a regression; do not
  restate it as the new budget.

## Working here

- **No comments.** No doc comments, module headers or explanations. Two exceptions: a
  one-line `// SAFETY:` on `unsafe`, and one line where correct code looks wrong. Names and
  tests carry the meaning.
- Write the smallest code that does the job. Add no dependency without a strong reason.
- Fix a bug with a test that fails without the fix.
- For a new feature, state what happens without its tool or permission, whether it can be
  undone, what an incomplete result looks like, and what changes in the JSON.
- Destructive tests run only in temporary directories. Mount tests use a namespace, a
  container or a virtual machine. Never run `sudo` or empty the real Trash in a test.
- Run `npm run check` before you call work complete. [CONTRIBUTING.md](../CONTRIBUTING.md)
  lists every script.
- macOS is out of scope. `crates/platform` is where another system would go.
