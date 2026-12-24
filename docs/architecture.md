# Architecture

This describes `2.0.0`, which is in development. [PLAN.md](../PLAN.md) has the scope and
the open gates. This document says where code belongs and why.

## One executable, two processes

Disktop is one Rust executable. It runs in two roles:

- **The client** is what you start: the TUI or a CLI command. It reads the disks, runs the
  detectors, asks questions and shows results.
- **The engine** is the same file, started by the client as `disktop __engine`. It walks
  directory trees, keeps the index, compares files, changes files, and writes the journal.

They talk over pipes, one JSON object per line. [native-protocol.md](native-protocol.md)
defines it. The engine is a child process, not a service: it ends when the client is done.

Two processes are worth the cost. One process owns every file change and the record of it.
A crash in the interface cannot leave a change half recorded. And a scan with administrator
rights can run in a process that does nothing else.

## Crates

~~~text
                         cli  (executable, commands, composition)
        ┌─────────┬───────┼─────────┬──────────┬─────────┐
        v         v       v         v          v         v
       tui     storage  platform  providers  engine     app
        │         │       │         │          │         │
        ├──> app  │       │         │          │         │
        └─────────┴───────┴────> core <────────┴─────────┘
~~~

The diagram leaves out one edge: `platform` also uses `storage`, to read and write the timer
units safely.

| Crate | What belongs there |
| --- | --- |
| `core` | Types, sizes, paths, plans, policy and errors in `domain/`. The traits that adapters implement in `ports/`. No I/O. |
| `app` | One module per use case: scan, explore, find, plan, apply, undo, alerts. Report renderers in `reports/`. |
| `storage` | `config.toml`, XDG directories, plans, snapshots, and writing report files. |
| `platform` | Everything that is Linux: disk inventory, package managers, trusted commands, `sudo`, notifications, and the engine client. |
| `providers` | Detectors. Each one looks for one kind of thing and returns findings. |
| `engine` | The walk, the index, duplicate search, file changes and the journal. |
| `tui` | State, controller, views and widgets. |
| `cli` | The parser, the commands, text and JSON output, and `composition.rs`. |

**The crate graph is the layering.** Cargo refuses to build code that uses a crate it does
not list. So a detector cannot reach the engine, and the TUI cannot reach a Linux adapter.
In `1.0.0` ESLint rules did this job.

The graph has a limit: every crate can use the standard library. `crates/core/tests/layering.rs` fails when shipped code in `core`, `app`, `providers`, `tui`
or a command names `std::fs`, `std::process` or `std::net`, or when a crate other than `cli`
gains a dependency on another Disktop crate. It matches text, so review still matters.

`crates/cli/src/composition.rs` builds the adapters and passes them to everything else.
Nothing else builds one. That is what stops a screen or a command from quietly using
something it should not.

## How each task flows

| Task | Path | What is stored |
| --- | --- | --- |
| Show disks | `lsblk`, `/proc/self/mountinfo` and `statfs`, joined in `platform/inventory`, then `app::dashboard` | nothing |
| Scan | `app::scan`, `ScanPort`, engine walk | index in the cache directory, snapshot in the data directory |
| Explore a scan | `app::explore`, `FileIndexPort`, one page at a time from the engine | nothing |
| Find things to clean | detectors name paths; `app::footprint` measures them all in one engine scan | a separate small index, so it never pushes out your scan |
| Change files | `app::plan_action`, a stored plan, a confirmation, `app::apply_action`, engine | plan and journal in the state directory |
| Run a manager command | the same plan and confirmation, then `platform/managers`; the engine journals it | journal |
| Report | `app::report`, a renderer | only a file you asked for |

The engine is the only writer of the journal. The client writes its own settings-related
files: plans, snapshots, reports and user timer units.

A scan reports progress while it runs and can end early. The index stays on disk, so memory
does not grow with the number of files. [ADR 0002](adr/0002-native-helper-and-index.md) has
the limits.

Stopping works the same way everywhere. The caller cancels a token, the client sends
`cancel`, and the engine stops at a safe point and sends its last event. A partial result
says it is partial. A missing last event is never read as success.

## Administrator access

The client always runs as the ordinary user. `AdminPort` in `core` is the only way to ask
`sudo` for anything about a password, and `platform` implements it.

- **Scan.** The client starts the engine through `sudo` in reader mode. The engine gives up
  root, keeps the right to read everything, and accepts only a scan.
- **Change, from the TUI.** The password is checked again. The change itself still runs as
  the user.
- **Manager command.** Only that command runs through `sudo`.

[ADR 0008](adr/0008-native-rust-and-administrator-scans.md) explains the choice and its
risk.

## Shared contracts

- `RawPath` keeps the exact bytes of a path. Its display text is separate and is never used
  to find a file.
- Bytes, inode numbers, counts and nanosecond times are decimal strings in JSON.
- `Device`, `Partition`, `Filesystem` and `Mount` are different things and stay separate.
- A `Finding` always says how its size was obtained. An unmeasured size is `unknown` and
  has no number. Two detectors that find the same directory are merged.
- An `ActionPlan` does not change after review, and it expires.
- An `ActionResult` keeps selected bytes, bytes moved to Trash and the observed change in
  free space apart.
- A `Capability` is available, or says why it is not.

The public JSON is defined in `schemas/cli/v1/` and the engine protocol in
`schemas/native/v1/`. Change a schema together with its examples, tests and documents. See
also [providers.md](providers.md) and [safety.md](safety.md).

## Adding something

Pick the crate. Say which port and schema change, what happens when a tool or permission is
missing, whether an action can be undone, and what an incomplete result looks like. Find
the row in the [acceptance matrix](../PLAN.md#feature-acceptance-matrix). Change code and
documents together.
