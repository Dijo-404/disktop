# ADR 0008: One native executable, and administrator scans that only read

Status: accepted for `2.0.0`, which is not released

Supersedes [ADR 0001](0001-terminal-renderer.md). Amends
[ADR 0002](0002-native-helper-and-index.md), [ADR 0003](0003-prebuilt-binary-packaging.md),
[ADR 0004](0004-reviewed-action-pipeline.md) and
[ADR 0007](0007-manager-adapters-and-scoped-privilege.md).

## Context

`1.0.0` was a TypeScript program with a Rust helper. That caused three problems.

- **Two languages, two of everything.** Types, checks and tests existed on both sides, and
  every user needed the right Node.js version.
- **Scans missed what the user could not read.** `1.0.0` could measure those directories
  afterwards by running the system's `du` as root. The result was one level deep. It was
  not in the totals, the index, the search, or the growth history.
- **The project forbade the direct fix.** Its rule was that Disktop's own code never runs
  as root from an install the user can write to. That rule rules out a complete scan for
  anyone who installed with `npm` in their home directory.

The project owner decided that everything moves to Rust, and that a scan may use
administrator rights to read after the user types the `sudo` password.

## Decision

### One executable

Disktop is one Rust executable, `disktop`. It contains the TUI, the CLI and the engine. The
engine is the same file started as `disktop __engine`, a hidden mode that speaks the
existing protocol over pipes. It stays a separate process, so a failure in the interface
cannot damage a running change, and one process owns the index, the file changes and the
journal.

The code is a Cargo workspace: `core`, `app`, `storage`, `platform`, `providers`, `engine`,
`tui` and `cli`. A crate cannot use a crate it does not depend on. That replaces the ESLint
layering rules.

Node.js is not needed at runtime. The npm package carries four executables and a small
shell launcher that picks one. See [ADR 0003](0003-prebuilt-binary-packaging.md).

### Administrator scans

An administrator scan starts the engine through `sudo`:

```text
sudo -n -- /path/to/disktop __engine --reader UID:GID:GROUPS
```

The engine starts as root and gives root up before it reads any input. It:

1. takes the user's groups, group ID and user ID;
2. keeps exactly one capability, `CAP_DAC_READ_SEARCH`, and clears the inheritable and
   ambient sets;
3. sets `PR_SET_NO_NEW_PRIVS` and makes itself non-dumpable;
4. reads all of this back, and exits if anything differs.

After that it accepts only `hello`, `scan` and `cancel`.

`CAP_DAC_READ_SEARCH` allows reading any file and entering any directory. It allows no
write. So the process sees every directory, but it cannot change anything the user could
not. It writes the index as the user, so later scans and searches can open it. FUSE mounts
that refuse root still work, because the process has the user's ID.

### Passwords

Disktop asks for the password itself: in a popup in the TUI, and on the terminal, without
showing what is typed, on the command line. The password goes to a separate `sudo … -v` process
through its standard input, and nowhere else. It is never an argument, an environment
variable, a log line, a journal entry or part of an error. It is never written to the
process that will speak the engine protocol, because if `sudo` did not ask, the engine
would receive it as a request. It is held in one fixed buffer that is overwritten when it
is cleared or dropped.

`sudo` is not detached from the terminal session, because its ticket belongs to it. If
Disktop created the ticket, it ends the ticket when it exits normally.

Three choices follow for scans:

- `--sudo` requires administrator access and fails with `permission-denied` without it.
- `--no-sudo` never asks.
- With neither, a terminal session asks when `[scan] administrator` is `"ask"`, the
  default. If access is refused, an ordinary scan runs with the warning
  `scan-not-administrator`. A script or pipe never escalates on its own.

**Every change from the TUI asks for the password again**, even seconds after the last one.
It proves that the person at the keyboard means it. It does not give Disktop root: files
owned by root stay refused, and only a reviewed manager command runs through `sudo`
afterwards. If the account needs no password, or `sudo` is missing, the TUI asks for a
typed `yes`.

### What a complete scan counts

Btrfs snapshots share data with the files they were taken from. An administrator can enter
them all, and counting them would make totals exceed the disk. So an administrator scan
lists a nested snapshot and does not enter it. The warning `snapshot-not-counted` says how
many. A snapshot that was itself chosen as the root is scanned.

A snapshot record says whether its scan was an administrator scan. Scans with different
values are not compared, because the difference would read as growth.

The separate `du` measurement, and every field that carried it, is removed.

## Consequences

- One toolchain builds the product. JavaScript remains for the release scripts and the
  tests that drive the executable.
- The rule "Disktop's own code never runs as root from a user-writable install" is replaced
  by a narrower one: it starts as root, gives root up before it reads input, and only reads.
- An index can now name files from directories that only root can list. It has mode `0600`
  and belongs to the user. Anything running as that user can read it.
- The JSON loses the `elevated` fields and gains `administrator` and `notEntered`.
- A machine without `sudo`, or an account that may not use it, gets an ordinary scan. There
  is no `pkexec` path for scans.

## Residual risk

**If the user can write to the Disktop install, any program already running as that user
can replace the executable that `sudo` later runs.** The user types a password for a scan,
and the replacement runs as root, with full rights. Giving up root does not help here,
because the replacement would not do it.

The checksums in the package do not prevent this. Nothing checks them at startup, and a
program that can replace the executable could replace the check as well.

The same program could also show a false password prompt or change the user's shell. So the
risk is not unique to Disktop. But Disktop makes the target easy to find, and the default
is to ask.

What a user can do:

- install Disktop where only root can write;
- set `administrator = "never"`, or use `--no-sudo`;
- press Esc at the prompt.

This risk is accepted, and stated in the README, the [safety contract](../safety.md) and
the [threat model](../threat-model.md#a-user-writable-install-and-sudo).

## Alternatives considered

**Run the engine as plain root.** Simple, and rejected. A bug in the scanner would then be
a bug with full rights. It would create index files the user cannot open. It would follow
paths inside a cache directory that the user controls while holding root. It would also
lose the user's own FUSE mounts, which refuse root.

**Keep only `du`.** Its strength is that only system code runs as root, so the risk above
does not exist. Rejected because it does not give a complete scan: it sees one level, stops
at Btrfs subvolumes, cannot be browsed or searched, and never reaches the totals.

**Leave the full-screen interface so `sudo` can ask.** `sudo` would read the password
itself, and Disktop would never hold it. Rejected because the screen disappears in the
middle of a task, and because that prompt cannot say what the password is for or offer
"scan without it".

**Require a root-owned install, or copy the engine to a root-owned place first.** This
would close the residual risk for the executable. Requiring it refuses most `npx` and
home-directory installs. Installing a copy puts files outside the package, which then need
updates and removal. It would also leave the password popup in the user-writable program.
It can be added later without changing the protocol.

**Keep TypeScript for the interface.** Rejected by the project owner's decision, and it
keeps the two-language cost.

## Evidence and follow-up

- `crates/engine/src/reader.rs` holds the unit tests for parsing the identity and refusing
  to start without root. A test that needs a user namespace checks the capability sets, a
  read of a private file, refused writes, and the owner of the index. It is ignored by
  default.
- `crates/core/src/ports/admin.rs` tests the password buffer.
- `crates/engine/src/walk.rs` tests snapshots and the reasons for not entering a directory.
- **Open:** a real administrator scan through `sudo` on a supported distribution, `sudo-rs`,
  a wrong or expired password, and the TUI flow in a real terminal. Nothing here is
  validated until the [support matrix](../support-matrix.md) says so.
