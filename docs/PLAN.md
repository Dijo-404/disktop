# Disktop: product plan

This plan says what Disktop is, where code belongs, and what must be proven before a
release. Read [AGENTS.md](AGENTS.md) for the working rules and
[docs/architecture.md](architecture.md) for how the parts fit together.

## Status

| Version | State |
| --- | --- |
| `1.0.0` | Published on npm on 2026-10-07 and verified independently. TypeScript with a Rust helper. |
| `2.0.0` | One native Rust program. The release owner decided on 2026-12-24 to release it from the tag `v2.0.0`. The [release record](release-readiness.md) says whether it was published and verified. |

`1.0.0` completed the original Phases 0 to 8, under the release owner's dated deferral
below. Its tag, source and npm artifact never change. The
[release record](release-readiness.md) holds the evidence, and
[CHANGELOG.md](../CHANGELOG.md) holds what each phase built. That evidence is about `1.0.0`.
It proves nothing about `2.0.0`.

This plan does not authorise a release. Publishing a version needs the release owner's
decision, the gates below, and the protected workflow approval.

### Deferred manual checks

On **2026-10-07 the release owner deferred** four real-environment checks to testers:
SMART hardware health, ZFS, WSL, and manager actions other than package-cache cleanup.
They are **still unvalidated**. The [support matrix](support-matrix.md) records their
status and the [tester guide](tester-guide.md) says how to run them. The deferral
changed only when those checks happen. It did not mark any of them as passed.

## Product

Disktop shows what fills a Linux machine's disks and helps free space safely. The path
through it is:

1. see every disk and which one is full;
2. find the largest directories, files, apps and caches;
3. review one action, with its exact scope and what it will do;
4. confirm it;
5. see what really happened, and undo it when that is possible.

Rules for the whole product:

- It runs on Linux only. The platform crate is where another system could be added later.
- It makes no network request and collects no telemetry.
- A missing tool, permission or kernel feature is shown with its reason. It is never a
  crash, and never a zero.
- An estimate is marked as one. A size nobody measured is `unknown`.
- Nothing changes without a reviewed plan and a confirmation.

## Platform and packaging

- Disktop is **one executable**, `disktop`. The same file also runs as its own engine,
  through the hidden mode `disktop __engine`. The engine walks trees, keeps the index and
  the journal, and changes user files. See
  [docs/native-protocol.md](native-protocol.md).
- Node.js is not needed at runtime. It is used to install from npm, to run the release
  scripts, and to run the black-box tests.
- The npm package holds a POSIX shell launcher, `bin/disktop`, four executables, and
  `SHA256SUMS`: `vendor/bin/disktop-linux-{x64,arm64}-{gnu,musl}`. The launcher runs the
  glibc build when the machine has glibc 2.28 or later, and the static musl build
  otherwise. On another architecture it exits with status 2.
- Checksums are checked at build time, in CI and in the package tests. They are not
  checked at startup.
- No script runs when the package is installed.
- Scanning and changing files need Linux 5.6 or later, for `openat2`. There is no weaker
  fallback. Listing disks works without it.
- Settings, data, cache and state follow the XDG directories: `config.toml`, snapshots,
  the scan index, and plans with the journal.

## Repository layout

~~~text
disktop/
├── Cargo.toml, Cargo.lock      the Rust workspace
├── package.json                npm metadata and every script
├── bin/disktop                 shell launcher that picks an executable
├── vendor/bin/                 release executables; only its README is committed
├── crates/
│   ├── core/                   domain types and policy, and the ports
│   ├── app/                    use cases and report renderers
│   ├── storage/                config, XDG paths, plans, snapshots, report files
│   ├── platform/               Linux adapters: disks, managers, sudo, engine client
│   ├── providers/              detectors that suggest findings
│   ├── engine/                 tree walk, index, hashing, file changes, journal
│   ├── tui/                    full-screen interface
│   └── cli/                    the `disktop` executable, commands, composition
├── schemas/
│   ├── cli/v1/                 public JSON output
│   └── native/v1/              engine protocol
├── tests/                      black-box suites in JavaScript that drive the executable
├── scripts/                    release build, notices, fixtures, publish guard
├── docs/                       contracts, guides and decision records
└── .github/workflows/          CI, publish, registry verification
~~~

### Dependency rule

The crate graph is the layering. Cargo refuses a dependency that is not listed, so a crate
cannot use a layer it does not depend on.
Cargo cannot see a call to the standard library. `crates/core/tests/layering.rs` checks
`core`, `app`, `providers` and `tui` for one; the rest of the "must not" column is a review
rule.

| Crate | Depends on | Must not |
| --- | --- | --- |
| `core` | nothing of ours | do I/O |
| `app` | `core` | start a process or change a file; it goes through ports |
| `storage` | `core` | write anything but Disktop's own files and a report somebody asked for |
| `platform` | `core`, `storage` | decide policy |
| `providers` | `core` | start a process or change a file |
| `engine` | `core` | run a manager command |
| `tui` | `core`, `app` | start a process or change a file |
| `cli` | all of them | — |

`crates/cli/src/composition.rs` is the only place that builds an adapter. Everything else
receives its services as arguments.

~~~text
cli ──builds──> platform, storage, providers ──implement──> ports in core
 │                  │
 ├──runs──> tui     └──starts──> disktop __engine
 └──────────> app ──uses──> ports in core
~~~

`app` turns a reviewed plan into an action in one place, `apply_action`. Only the engine
changes a user's files. The engine never runs a manager command: `platform` runs it, and
the engine journals it.

## Interfaces

- **`RawPath`** keeps a path's exact bytes. Its display text is only for people. A target
  is never rebuilt from display text.
- **Numbers.** Byte counts, inode numbers, counts and nanosecond times are decimal strings
  in JSON.
- **`Device`, `Partition`, `Filesystem` and `Mount`** are separate things. `lsblk`,
  `/proc/self/mountinfo` and `statfs` answer different questions.
- **`Finding`** says what was found, why, how large, how sure Disktop is, and what can be
  done. Its size always names its basis. A provider finds; it never deletes.
- **`ActionPlan`** fixes the operation, the entries with their identity, the destination,
  what happens to the source, warnings, and an expiry. An apply can only run what the plan
  says.
- **Manager plans** store an action, its items and its parameters. The command is derived
  from them by a fixed template every time.
- **`ActionResult`** keeps selected bytes, bytes moved to Trash, and observed free-space
  change apart.
- **`Capability`** is available, or says why not.
- **`AdminPort`** is the only way to `sudo` authentication. A password goes to `sudo`
  through its stdin and nowhere else: not into arguments, the environment, a log, the
  journal or an error. `Secret` holds it in a fixed buffer and clears it.

The schemas in `schemas/` are the normative form of the JSON. A change to one changes its
examples, tests and documentation in the same commit.

## Reading disks

1. **Inventory.** Join `lsblk`, mountinfo and `statfs`. Count a physical disk once. List
   every partition, including locked, unmounted and unknown ones.
2. **Scan.** Walk with `openat2`, never follow a symlink, and stay on one filesystem unless
   asked. Count a hardlinked file once. Say what could not be read and why.
3. **Administrator scan.** Read directories only root can open. See below.
4. **Index.** Keep a scan in SQLite on disk, so memory does not grow with the tree.
5. **Snapshots.** Keep a small summary of each scan for growth. Compare two only when
   their roots, filesystems, excludes, accounting, mount policy and administrator access
   match.

### Administrator scan

The user runs Disktop as themselves. When a scan needs more, Disktop starts its own
executable through `sudo`. That process drops back to the user before it reads anything
and keeps only `CAP_DAC_READ_SEARCH`, the right to read. It cannot write or delete
anything the user could not, and it accepts only `hello`, `scan` and `cancel`.

- `disktop scan --sudo` requires it and fails with `permission-denied` when it is refused.
- `disktop scan --no-sudo` never asks.
- With neither, an interactive terminal asks when `[scan] administrator` is `"ask"`, the
  default. `"never"` turns that off. A script never escalates on its own.
- When the default case is refused, an ordinary scan runs and says so with
  `scan-not-administrator`.
- Btrfs snapshots are listed but not counted, because their space is shared.

This replaces the separate `du` measurement of `1.0.0`. Its results were never part of a
scan's totals.

The decision, and the risk of a user-writable install, are in
[ADR 0008](adr/0008-native-rust-and-administrator-scans.md).

## Action and safety architecture

### Common action pipeline

1. **Find.** A provider or an explicit path names a target.
2. **Plan.** Build a plan that fixes everything and expires. Protected system paths, the
   home directory itself, mount roots, Trash and Disktop's own state are refused. No flag
   overrides that.
3. **Confirm.** The CLI needs `clean apply PLAN_ID --yes`, and `--permanent` for a plan
   that is already irreversible. The TUI shows the review, then asks for the `sudo`
   password again, every time. When the account needs no password, or there is no `sudo`,
   the TUI asks for a typed `yes` instead.
4. **Check again.** Before each item, the engine compares the live file with the plan and
   skips anything that changed.
5. **Journal and act.** Write the intent, act, write the outcome. A crash leaves a record
   that can be judged. An item nobody can judge is `uncertain`.
6. **Verify and report.** Check the result, and read free space again. Other programs
   write too, so the free-space change is an observation, not a claim.

**Privilege contract.** Disktop runs as the ordinary user. Confirming with a password does
not make it root: files owned by root stay refused. Only two things use `sudo`: an
administrator scan, which can only read, and one reviewed manager command at a time, with
fixed arguments. Under EUID 0 Disktop changes no file itself. A refused password is a
refusal, never a reason to try another way.

One race remains. Someone who can write in the same parent directory can swap the last
part of a path between the check and the action. The window is small and tested, and it is
documented in [docs/safety.md](safety.md). It cannot be closed.

### Operation-specific rules

| Action | Rule |
| --- | --- |
| Trash and undo | Follow the [freedesktop Trash specification](https://specifications.freedesktop.org/trash/latest/). Reserve the metadata first and never replace a file. Undo checks that the file in Trash is the one that was moved, and never overwrites. Trash usually frees no space until it is emptied. |
| Permanent erase and empty Trash | Irreversible, planned as such, confirmed separately. No symlink is followed and no mount is crossed. |
| Duplicate removal | Compare size, then the two ends, then the whole file, then byte for byte before any change. The keep rule is explicit. Trash is the default. |
| Replace with hardlink | Same filesystem, content, owner, permissions, ACLs and extended attributes. Later writes are shared, and the plan says so. Irreversible. |
| Move to another disk | Copy, sync, read back, publish without replacing, then deal with the source. Keep the source on any failure. Undo restores the source and leaves the copy. |
| Compress | Write `.zst` or `.tar.zst`, decompress it to check it, publish, then deal with the source. Undo restores the source and leaves the archive. |
| Declarative rules | Data in `config.toml`. No field can become a command. Limits apply while selecting. A plan is refused when its rule has changed. |
| Manager cleanup | Fixed commands, a live check first, and the manager is asked again afterwards. Never remove a manager's files directly. Irreversible. |

## Provider inventory for the one release

These detectors shipped in `1.0.0`, and `2.0.0` keeps them.

| Area | What is found |
| --- | --- |
| Developer environments | Conda environments and packages, virtual environments, pyenv, nvm and fnm, rustup toolchains. |
| Project artifacts | `node_modules`, `target`, `__pycache__`, `.next`, `.nuxt`, `build`, `dist`, and names from the configuration. |
| Language caches | npm, yarn, pnpm, pip, Cargo, Go, Maven, Gradle. |
| AI and development tools | Hugging Face, Ollama, PyTorch hub, Android SDK and emulators, JetBrains, VS Code. |
| Browsers and Electron | Chrome, Chromium and Firefox caches and profiles, and Electron caches. A profile is never offered as a cache. |
| Games, VMs, snapshots | Steam, Wine and Proton, VirtualBox, libvirt and GNOME Boxes images, Timeshift, Btrfs and ZFS snapshots. |
| System and containers | Temporary files, thumbnails, Trash, package caches, archived journals, old kernels, crash files, Snap revisions, Flatpak runtimes, Docker and Podman. |
| Logs and hidden use | Large logs, deleted files still open, swap, SMART health. An active log is never truncated. |
| Installed apps | Sizes from dpkg, rpm, pacman, Snap, Flatpak, global npm and pip, and AppImages. These are the managers' estimates. |
| Shared machines | Usage per owner in a stored scan. |

[docs/providers.md](providers.md) has the contract each one follows.

## User-facing surfaces

### TUI

Six pages: **Disks**, **Explore**, **Clean**, **Developer**, **Apps** and **History**.
Somebody who has never seen Disktop should know what to press.

- The line under the page names shows how full the disk in view is.
- The footer shows the few keys that matter now. `?` shows all of them.
- An empty page offers the next step, such as scanning the whole computer.
- Technical details stay in the detail pane.
- The password popup is one component with two uses: an administrator scan, and a change.
  It shows only how many characters were typed. `Esc` on a scan continues without
  administrator access. `Esc` on a change cancels it.
- No single key changes anything.
- It works from 40×10 up, with colour, 256 or 16 colours, `NO_COLOR`, ASCII, a mouse, and
  over SSH and tmux. The terminal is restored on exit, on a signal and on a crash.

The TUI uses the same services as the CLI and can do nothing a command cannot.

### CLI and outputs

`crates/cli/src/parser.rs` defines every command once. Help and shell completions come from
it.

~~~text
disktop                              the TUI, or the dashboard as JSON with --json
disktop devices
disktop alerts check [--threshold N] [--notify]
disktop scan [PATH] [--sudo | --no-sudo]
disktop explore [PATH]
disktop find duplicates|stale|empty|broken [--path PATH]
disktop snapshots list|diff
disktop clean
disktop clean plan FINDING_ID | --path PATH [--operation OPERATION]
disktop clean apply PLAN_ID --yes [--permanent]
disktop history
disktop undo ACTION_ID --yes
disktop report --format json|csv|html [--output FILE]
disktop timer install|uninstall
disktop completion bash|zsh|fish
~~~

Results go to stdout; progress and diagnostics go to stderr. Exit status is `0` complete,
`1` alert threshold reached, `2` input or operational error, `3` incomplete, `130`
interrupted. CSV cannot start a formula, HTML has no script, and a report never replaces a
file. The timer runs only `alerts check` and never cleans. [docs/cli.md](cli.md) is
the full contract.

## Feature acceptance matrix

This is the checklist for `2.0.0`. **Every row is open.** A row closes when its evidence
has been run against the `2.0.0` executable and recorded. Evidence from `1.0.0` does not
close one.

| Capability | Evidence needed |
| --- | --- |
| Count disks; show free space, filesystems and mounts | Fixtures with several disks, network and loop devices, RAID and LVM count each disk once and list every partition. |
| Low-space and inode alerts | Warning in the TUI, exit `1` from the CLI, and a timer that only runs alerts. |
| Largest files and directories, type totals, apparent or allocated size | Sorting and totals match the fixtures. |
| Mount-safe scans with progress, cancel and WSL default | Bind-mount, subvolume and WSL fixtures; partial results; bounded memory. |
| Administrator scan | The reader keeps only `CAP_DAC_READ_SEARCH`, reads a private directory and cannot write to it. A wrong, refused or missing password gives the documented result. A script never escalates on its own. |
| Reasons for what was not scanned | Each `notEntered` reason has a fixture. An unread directory is never shown as zero. Snapshots are listed, not counted. |
| Search by name, extension, size and age | Pages return every row once, without loading the whole scan. |
| Growth snapshots and retention | Matching scopes compare. Different scopes, including administrator access, are refused. Old snapshots go. |
| Developer environments and project artifacts | Fixtures show counts, sizes and age. |
| Language, AI, IDE, Android, browser and Electron caches | Each detector has a clear reason and a reviewed cleanup. |
| Steam, Wine and Proton, VMs, Timeshift, swap, profiles | Read-only findings that flag active or special data. |
| Installed packages and apps | Each manager's size is labelled as its own estimate. |
| Duplicate, stale, empty-directory and broken-link finders | Hardlinks left out, content compared, uncertainty shown. |
| Trash default, protected paths, journal, undo | Collision, cross-mount, Ctrl+C, crash, refusal and restore tests. |
| Confirmation with a password in the TUI | Every change asks again, even seconds later. A wrong password changes nothing. The typed `yes` path works without a password or without `sudo`. The password never reaches arguments, logs or the journal. |
| Temporary, language, package, journal, Snap and Flatpak cleanup | Preview, apply, verify and denied cases per provider. |
| Docker and Podman images, containers, build cache, volumes | Exact selection; a named volume is never offered. |
| Old kernels, crash files, oversized logs | The running kernel stays; active logs are never truncated. |
| Deleted-but-open files, SMART, Btrfs and ZFS diagnostics | Fixtures and denied cases. Real SMART health and ZFS stay **unvalidated** tester checks. |
| Keep rules and hardlink replacement | Same content and metadata required; shared writes explained. |
| Move, compress and custom rules | Source kept on failure, output verified, limits enforced. |
| Per-user breakdown and scoped privilege | Owner totals with incomplete results marked. Only the reviewed command uses `sudo`. |
| TUI layout, colour, keys, mouse, help, units, fallback | Screens from 40×10 to 220×60 in every colour mode; PTY, tmux, SSH and signal restoration. |
| CLI, JSON, CSV, HTML and exit codes | Schemas validate, hostile names stay harmless, pipes work. |
| One native package | All four executables build and pass their checks. The launcher picks the right one on old glibc, new glibc and musl, and refuses other architectures. A clean install works without Node.js at runtime. |
| Shell completion, documentation, no telemetry, provenance | Completion tests, package audit, and registry and provenance checks after publication. |

## Quality, CI, and publication gate

Every gate must pass on the exact commit that is tagged. The publish workflow runs them again
before it publishes, with 400,000 entries for memory and speed; the million-entry run is done
by hand. The commands are the scripts in `package.json`.

| Gate | Command |
| --- | --- |
| Format and Clippy with no warnings | `npm run lint` |
| Rust, unit and contract tests | `npm test` |
| Real executable against sandbox trees | `npm run test:integration` |
| Crashes and journal recovery | `npm run test:recovery` |
| Real terminals | `npm run test:pty` |
| Lint, unit, integration, recovery and terminal tests together | `npm run check` |
| Memory and speed at one million entries | `npm run bench` |
| Four release executables and `SHA256SUMS` | `npm run build:release` |
| Packed package, installed and run | `npm run test:package` |
| Dependency advisories | `npm audit` and `cargo audit --deny warnings`, in CI |
| Real file-system faults and real apt, DNF5 and pacman cache cleanup | disposable containers, in CI |

Then, in order: a reviewed commit with green CI, the release owner's decision, protected
approval of the publish workflow, and a check of the published package and its provenance.
`1.0.0` is never moved, rebuilt or published again.

Rules for tests:

- Destructive tests run only in temporary sandboxes. Mount tests use a namespace or a VM.
- Test hostile names, invalid UTF-8, sparse files, hardlinks, unreadable directories,
  mounts, and data that changes during a scan.
- Compare scan totals with `du -x` on the same tree.
- Investigate a slower or larger result. Do not raise the budget in
  [ADR 0002](adr/0002-native-helper-and-index.md) to hide it.

## Working on this plan

Choose one crate and its matrix rows. Say which interface or schema changes, how the
feature behaves without its tool or permission, whether its action can be undone, and what
an incomplete result looks like. Change the code, schema, tests, documents and matrix row
together. Never let a provider delete, never let a screen run a command, and never go
around the plan and the journal.
