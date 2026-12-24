# Cleanup safety contract

This is the contract for every change Disktop makes. It describes `2.0.0`, which is in
development; [PLAN.md](../PLAN.md#feature-acceptance-matrix) says what is still unproven.
The **engine** is the part that touches files: the same executable, started as
`disktop __engine`. The **client** is the TUI or the command you ran. In short:

- Nothing changes without a reviewed plan and a confirmation.
- Each item is checked again right before it is touched, by the engine itself.
- Trash is the default. Permanent removal is a separate, reviewed choice.
- Every step is written to a journal before and after it happens.
- Disktop never changes your files as root.

[threat-model.md](threat-model.md) states the attackers and residual risks these rules
answer to; [adr/0004](adr/0004-reviewed-action-pipeline.md) records why there is one
pipeline and one journal.

The refusal policy is code, not only prose: `crates/core/src/domain/protected_paths.rs` classifies a target against protected roots, shared container roots such as `/home` and `/tmp`, the home directory itself, mount roots, Trash, Disktop state, and the allowed roots. An allowed root is the scope of cleanup and never a target itself; an unnormalized or relative path is refused rather than resolved; and an incomplete mount or excluded-root context refuses everything rather than skipping a rule. The policy sees only path bytes, so ownership and parent safety are checked by the engine against live descriptors.

## Trust boundaries

Filesystem contents, filenames, mount topology, provider results, external manager output, and stored plan files can change or be malformed. A TUI selection or CLI argument is an intent, not authority to delete. The engine must enforce the protected-path and identity checks itself, even if the client already checked them. Both use the same lists, which live once in `crates/core/src/domain/protected_paths.rs`.

Generic cleanup is limited to explicitly allowed, user-owned roots. It refuses `/`, the user's home directory itself, `/usr`, `/etc`, `/boot`, `/bin`, other protected system roots and their aliases or descendants, Disktop state, Trash, mount roots, swap, active logs, unsafe shared-writable parents, and nested mounts. No `--force` option overrides a protected path. Symlinks are never followed during scan or deletion. A selected symlink may be removed as the link object after review, subject to the same policy.

The engine requires the Linux path-resolution primitives chosen for the action. If `openat2`, a safe Trash location, a required filesystem operation, a manager, or a permission is unavailable, it refuses the affected action and reports why. There is no fallback to recursive shell deletion.

The journal is protected before an action can record intent. The engine resolves its
directory without symlinks, pins that directory open, requires user ownership and
mode `0700`, and refuses unsafe shared-writable ancestors. The journal itself must
be a user-owned regular file with one hardlink and mode `0600`; a symlink, extra
hardlink, ownership mismatch, or failed permission change refuses the action. Creating
the directory and journal also makes their directory entries durable.

## Required action sequence

1. **Discover:** A provider or explicit user selection identifies a candidate. The UI labels evidence and uncertainty.
2. **Preview:** Build an immutable, expiring plan. An exact-entry plan fixes paths and expected device, inode, mount, type, size, and modification time for each item. A manager-scope plan fixes an adapter command and bounded selection. Show exact counts or mark counts as estimated or unknown.
3. **Confirm:** Show the operation, scope, totals or estimates, warnings, permission requirement, reversibility, and likely regeneration cost. In the TUI, accepting the review leads to a password prompt, every time; see [Privileges and recovery](#privileges-and-recovery). Non-interactive mutation requires a stored `PLAN_ID` and `--yes`. An irreversible plan also requires its explicit acknowledgement. An apply flag cannot silently change a Trash plan into permanent removal.
4. **Revalidate:** Before each item, resolve from a verified parent directory descriptor without following symlinks or crossing mounts; compare the reviewed fingerprint. Skip or refuse anything changed. Recheck a selected directory subtree before a directory action. A manager adapter performs a live preflight and refuses unbounded scope.
5. **Journal and apply:** Persist intent before a side effect, then persist per-item outcomes. The engine writes the sole durable action journal; manager adapters report their operations through journal messages. Cancellation stops before the next item and records a partial outcome. Inside an item it is heard wherever stopping changes nothing: while a directory is being reviewed again, and while a copy or an archive is being written or read back before it is published, in which case the staged output is taken back, the source is untouched, and the item is skipped as `cancelled`. Once an output is published the item runs to its end, because stopping between a publish and the source's disposal is the one place a stop would leave something half done.
6. **Verify and report:** Compare the result to the reviewed plan and read filesystem capacity again where possible. Show selected bytes, bytes moved to Trash, and observed free-space change as separate values. Concurrent processes can affect the observed change.

At startup, reconcile unfinished journal records before offering undo or claiming an action complete. An undo restores only if it can identify its recorded item and the original destination is free; it never overwrites an unrelated new file.

## What the implemented actions do

`clean plan` classifies the target against `crates/core/src/domain/protected_paths.rs`, measures
its footprint through the scan index, records the device, inode, type, size, and
modification time each entry has at that moment, and stores the result under
`$XDG_STATE_HOME/disktop/plans` with an expiry. Nothing has changed on disk when a
plan is written.

`clean apply` refuses a plan that is unknown, unconfirmed, expired, or irreversible
without its acknowledgement, and then hands it to the engine. The engine repeats the
protected-path check from the other side of the process boundary, resolves the
target's parent one segment at a time from `/` with `openat2` and no symlink
resolution, compares the live entry against the reviewed fingerprint, writes the
item's intent to the journal, performs one constrained syscall, and writes the
outcome. A Trash move reserves its `.trashinfo` with an exclusive create and renames
with `RENAME_NOREPLACE`, so the kernel refuses rather than overwriting. The
name a file gets in Trash, and the name anything is staged under before it is
published, start with the file's own name and are shortened — never through
the middle of a character — when that name is near the 255-byte limit, so a
long name can still be trashed, moved, and compressed; the original path is in
the `.trashinfo` and the journal either way. An archive whose name would not fit
is refused before anything is written. The
rename takes whatever is under the name at that instant, so the engine then
checks that what arrived in Trash is the inode it revalidated: a file saved
over the reviewed one in between is renamed straight back and the item skipped
as `changed-target`, rather than recorded under an identity an undo would not
recognise.

An item whose outcome could not be written to the journal is reported `uncertain`, not
completed: the record is the authority an undo and a restart read, so an outcome nobody
could record is something Disktop cannot prove happened.

`clean plan --operation empty-trash` plans the one operation whose target the generic
policy excludes. It can name this user's own Trash and nothing else, the engine checks
the same thing from its side against the home Trash it was given and the two per-mount
locations the specification defines, and it is irreversible, so applying it needs
`--permanent`.

`history` reconciles before it lists: an item whose intent was written and whose
outcome was not reads as `uncertain`, and the action holding it is uncertain too.
`undo` refuses a permanent removal, refuses an unreconciled action, and restores with
`RENAME_NOREPLACE`, so a name something else has taken is skipped and the newer file
is left alone. It also compares what is in Trash against the device, inode, kind, size,
modification time, and available birth time recorded when the move happened: an inode
can be recycled immediately after unlinking, and a name is free again the moment somebody takes the original out
by hand, and an undo that trusted the name alone would move a stranger's file to a path
it never came from. A file edited in Trash is skipped too. Older internal journals
without the complete fingerprint remain readable, but their items cannot be undone.
The restored entry is checked again after the rename. If a replacement raced with
undo, the engine returns it to its Trash name with a no-overwrite rename and retains
its metadata; a rollback it cannot complete is recorded as uncertain.

### Limits that remain

A reviewed directory carries a digest of everything beneath it: each entry's
relative path bytes, kind, inode, size, and modification time, children in byte
order. The engine takes it with `inspect` when the plan is made and takes it again
immediately before the directory is moved to Trash, erased, copied, compressed, or
disposed of after a copy, and skips the item as `changed-target` when anything below
it was added, removed, renamed, or rewritten. Emptying Trash does the same, so
something trashed after the review is not released by it. A directory with another
filesystem mounted anywhere inside it, or one Disktop cannot read all the way down,
is refused at planning time. The window between that last digest and the syscall
remains, as the race below describes.

No action goes more than 512 directories below a reviewed one — the same ceiling
as the scan's walk. Reviewing, copying, archiving, and removing a tree each keep
their directories on an explicit stack with one descriptor open per level, so no
tree is deep enough to overflow the engine's stack partway through an item; a
deeper one is refused when it is planned, and refused again before anything in
it is touched, rather than half-processed. The engine raises its own descriptor
soft limit to the hard limit at startup so a tree at the ceiling fits.

Sorted directory snapshots used by review, copying, archiving, and removal retain
at most 64 KiB of names before spilling to an anonymous SQLite database. One traversal
shares a 2 MiB page cache across its stack and reads spilled names in bounded pages.
Hardlink identity maps spill after approximately 1 MiB rather than growing with every
inode. A scratch write failure fails the operation through its existing error path;
it never silently drops names or identities. Scans and duplicate searches stream
their index rows, and duplicate output has a conservative 8 MiB budget in addition
to its group and file caps. The repeated-operation resource regression exercises
100,000 files in one directory, checks memory bounds, and checks that descriptors
do not accumulate between operations.

The identity comparison is the device, inode, type, size, and modification time. The
kernel's mount id travels with them as context and is not compared.

A path whose bytes are not valid UTF-8 cannot be named as a command-line argument,
because Disktop refuses an argument that is not UTF-8. Such a path is still discovered,
indexed, planned from a finding, moved, and restored byte for byte; only typing it
directly into `--path` is impossible.

## Trash and irreversible actions

### Trash

Trash follows the [freedesktop specification](https://specifications.freedesktop.org/trash/latest/).
Disktop uses your home Trash, or a checked Trash directory on the same filesystem. It
reserves the metadata first and records the exact original path. If it cannot find a safe
Trash directory, it refuses. Moving to Trash usually frees no space until Trash is emptied.
Emptying Trash is its own reviewed action and cannot be undone.

### What cannot be undone

- permanent removal and emptying Trash;
- replacing a duplicate with a hardlink;
- a move or a compression that removes its source permanently;
- every manager action.

Each has its own warning in the plan. A move or compression is as reversible as what it does
to its source. The plan fixes that as `sourceDisposition`: `trash` keeps the original
recoverable, `permanent` makes the whole plan irreversible. Disktop works this out itself, in
`crates/core/src/domain/actions.rs`, and never believes what a stored plan says about it.

### Where a move or an archive may go

Two different questions have two different functions.

- `classify_generic_target` asks what Disktop may **remove**. Only things inside allowed
  roots pass.
- `classify_destination` asks where Disktop may **write**. A move to another disk has to
  write outside those roots, so `/mnt/archive` is a good destination and a bad target.

A destination may still not be a protected system root, a shared directory such as `/home`
itself, Trash, or Disktop's own state.

### Moving and compressing

The source is not touched until its replacement is proven good.

1. Write the output under a temporary name.
2. Check it. A copy is synced and read back from the disk, and digests are compared. An
   archive is decompressed, and the result is compared with what went in. Comparing content
   matters: a count of entries would miss a file rewritten to the same length.
3. Check that the source did not change while it was being read. If it did, the output is
   thrown away and the item is skipped as `changed-target`. An archive member must also have
   exactly the length its header promised.
4. Sync the output, publish it with a rename that never replaces a file, and sync the
   directory. Without that last sync, a power cut could lose the name of the only copy.
5. Check the source once more, then send it to Trash or remove it, as the plan says.

If anything fails before step 4 publishes, the source stays and the temporary output is
removed. If the source cannot be dealt with after step 4, it stays, and the item is
`uncertain`, not failed. Running it again would only hit the copy that is already there.

### Replacing a duplicate with a hardlink

- The two files must be on the same filesystem, with the same content, owner, permissions,
  ACLs and extended attributes.
- The plan names the copy that stays. "The first one" would be a dangerous rule for something
  that cannot be undone.
- The engine reads both files in full, right before the change. A digest only suggests
  candidates and never allows the change.
- The names are exchanged, not overwritten. The engine then checks that the file it swapped
  out is the one it compared. If a program saved over it in between, the exchange is reversed
  and the item is skipped as `changed-target`. If a save lands between the exchange and that
  check, the item is `uncertain` and names the file that holds the save.
- Afterwards both names are one file. A change to one shows in the other, and the plan warns
  about that.

[ADR 0006](adr/0006-content-identity-and-archive-dependencies.md) explains why.

### Manager-owned files

Manager-owned state is changed only through scoped, fixed-argument manager adapters with probe, preview where supported, live preflight, apply, verification, permission mapping, and journal records. A manager may not provide exact item counts or byte savings; the UI must say so. An adapter never substitutes `rm -rf` for a missing manager.

## What a manager action does

A manager plan holds an action, its items, and its parameters. Its commands are derived
from those by the fixed templates in `crates/core/src/domain/managers.rs` whenever the plan is read,
so editing a plan file can change which reviewed items are named and cannot change which
program runs or with which options; an item whose id could read as an option is refused.
Docker and Podman removals are never forced, so the engine refuses anything still in
use, and only volumes the engine marked anonymous are ever offered: a named volume no
container uses can still hold the only copy of a database. An old-kernel purge keeps the
running and the newest kernel, is offered only when a simulated removal takes exactly
the reviewed packages, and runs as `dpkg --purge` or `rpm -e`, which never remove
anything else. A release counts as a kernel only when its modules are installed under
`/lib/modules`, and `-unsigned`, `-dbg`, and `-dbgsym` packages count as the release
they name. Crash and temporary files go only where systemd-tmpfiles' own age rules send
them.

Apply preflights live: an item that is gone or in use again is skipped, and the whole
action is refused when a reviewed package is no longer an old kernel — it may be the
running or the newest one now — or a simulation no longer matches. A command stopped
while it ran is verified like one that finished, and a per-item command that exited
non-zero fails its item whatever a listing says. The executor journals through one engine session — the action and its items
before anything runs, each command's start before it is spawned and its exit after —
and asks the manager again afterwards what really went. A command that started and never
reported back is `uncertain` after reconciliation, and so is its action.

Only a root-privilege command is escalated, as `sudo -- /usr/bin/TOOL ARGS` (with `-n`
when nobody can answer a prompt) or, interactively without sudo, `pkexec`. A refused
password skips the rest of the action, is journalled, and makes the result partial; it
is never a reason to try another way.

## Running as root

Run Disktop as yourself. It asks for administrator rights when it needs them.

If you do run it as root, it starts only from an install that root owns. The executable, and
every directory above it, must belong to root and be closed to other accounts. Otherwise it refuses with `permission-denied`: root running a file that an ordinary account
can change is that account running as root. Inside an unprivileged user namespace this is not required, because there EUID 0
has only its creator's power.

As root, Disktop changes no file itself. The client plans no such change, and the engine
refuses it from its own side. Clean-up after a crash removes nothing. Scans, listings and
reviewed manager actions still work.

An administrator scan is a different thing. There you run Disktop as yourself, and only the
scan starts through `sudo`.

## What a crash leaves staged

The engine journals the device, inode, kind, size, modification time, and available
birth time of everything it stages — a partial copy, an
archive being written, the link a hardlink replacement exchanges — the moment the name
is created. When reconciliation finds an item a crash left uncertain, it removes that
staged name only if it still holds the same device, inode, kind, and birth time;
anything else at that name is left in place and named in
the item's record. Birth time stays fixed while a copy is written and distinguishes
a recycled inode. If the filesystem does not report birth time, cleanup requires the
original size and modification time to match as well; a changed partial output is
left for review rather than removed on insufficient evidence. Old staging records
without a full fingerprint are also left in place.
A device number that changed at a reboot is followed only when the filesystem's UUID matches the
recorded one; when it cannot be matched, nothing is removed and the record is kept.
At runtime the engine keeps a descriptor open to the staged inode until publication
or cleanup, preventing inode reuse even when birth time is unavailable.

A staging name has to be free when it is created — a file is created exclusively and a
directory with a `mkdir` that fails on `EEXIST` — so a name somebody took between the
check and the create is skipped for the next one rather than written into, published as
the copy, or removed when the item gives up. Directories in a copy are written with the
owner's permissions and take their own mode once everything inside them has arrived, so
a read-only directory such as a Go module cache's copies like any other. Taking back a
staged copy makes its directories writable first, because Disktop made them; a user's
own read-only directory is never made writable to get a removal through.

Every recursive removal — erasing a tree, emptying Trash, discarding a staged copy —
opens each directory it descends into without crossing a mount, so a filesystem mounted
inside a reviewed tree after review is refused rather than deleted through.

Before an irreversible removal starts — an erase, emptying Trash, or a move or compress
that removes its source permanently — the engine checks that this user may remove
entries from every directory in the tree and from the one holding it. Disktop never
changes permissions on a user's files to force a removal, so a tree with a read-only
directory inside it (a Go module cache is full of them) is refused whole, naming the
directory, instead of being removed up to that directory and no further. A move or
compress checks this before it copies anything.

## What an action checked afterwards

Every result carries a list of checks the apply made once the engine had finished. They
answer a different question from the engine's per-item outcomes: the engine says what it
did to each target, and this says whether the action as a whole did what the plan
described, asked from the side the plan is on.

A check that could not run is `unavailable` and never `passed`. "It was fine" and "nobody
could tell" are different answers and only one of them is evidence, which is the same
rule the free-space readings and the size bases follow. A `failed` check keeps the result
off `complete` whatever the engine reported, and `disktop clean apply` exits `3`.

An undo looks for the same device, inode, birth time, size and modification time. A device
number can change at a reboot, so the engine also records which filesystem held the item, by
its UUID, and follows the new number when the UUID matches. FAT and exFAT keep no stable inode
numbers, so an undo there works only until the disk is unmounted.

An undo restores the source and stops there. A move or a compression also published
something, and that output is named in the result and left exactly where it was put:
removing it is a plan somebody reviews and confirms, not a side effect of undoing
something else.

## Privileges and recovery

Disktop runs as you. Two things use administrator rights, and neither lets Disktop change a
file as root.

**An administrator scan** reads directories that only root can open. Disktop starts its own
engine through `sudo`. Before it reads any input, that process becomes your user again and
keeps one right, `CAP_DAC_READ_SEARCH`: it may read any file and enter any directory. It
checks that this worked, or it exits. It accepts only a scan. It cannot write or delete
anything you could not. If access is refused, `--sudo` fails; without that option an
ordinary scan runs and says so with `scan-not-administrator`.

**A reviewed manager command** that needs root runs alone through `sudo` or `pkexec`, with
fixed arguments.

**A change made in the TUI asks for your password again**, after the review and every time.
This covers Trash, permanent removal, moves, compression, hardlinks, restores and manager
actions. It shows that you mean it. It gives Disktop no extra rights: files owned by root
stay refused. If your account needs no password, or `sudo` is missing, you type `yes`
instead. Esc cancels, and nothing changes. The command line keeps `--yes` and `--permanent`.

The password goes only to `sudo`, through its standard input. It is never in an argument,
the environment, a log, the journal or an error.

**The remaining risk.** If your account can write to the Disktop install, any program
already running as you can replace the executable that `sudo` later runs. The replacement
would run as root. An install that only root can write prevents this. So does not using
administrator scans: set `administrator = "never"` under `[scan]`, or use `--no-sudo`. The
[threat model](threat-model.md#a-user-writable-install-and-sudo) and
[ADR 0008](adr/0008-native-rust-and-administrator-scans.md) say more.

The engine records completed, skipped, failed, and remaining items after Ctrl+C or a process crash. `tests/recovery/journal.test.mjs` kills the real engine partway through a list of targets and asserts that the record never reads as complete, that no item is left claiming to be running once reconciliation has looked at it, and that nothing left its original path without the journal accounting for it. Tests for file deletion, Trash, undo, move, and compression run only in temporary sandboxes; mount tests use a namespace or VM.

There is a remaining Linux race when another actor with write access to the same parent directory swaps the final component between verification and operation. The implementation must minimize and test this window, and must refuse unsafe shared-writable parents. Do not claim perfect race elimination.

How small the window is depends on the operation. A Trash move and a hardlink replacement check what their rename or exchange actually took and put anything else straight back, so a swap costs nothing but a skipped item. A permanent erase has no way back: `unlinkat` removes whatever holds the name at that instant, and a file renamed over the reviewed one in the microseconds after its last check is removed with it. That is the same exposure `rm` has, it needs an actor already able to write in the target's parent, and closing it would need a removal primitive the kernel does not offer.

### What a copy keeps, and its remaining limit

A copy is meant to need the room the plan measured, and to be the same tree.

- A sparse file keeps its holes. The copy asks the source for its data with `SEEK_DATA` and `SEEK_HOLE`, writes only that, and sets the length at the end, so a disk image arrives no larger than it was. The verification still reads every byte back, holes as zeros. A destination filesystem that cannot hold a hole (FAT and exFAT) allocates it anyway.
- A file with several names inside a moved tree is copied once and linked under its other names, and inside a compressed tree it is stored once with a hard-link member for each other name, the way `tar` writes it. Each link is checked to be the very file the copy wrote before the next entry is read.
- A rename into Trash, and an undo's rename out of it, is followed by an `fsync` of both directories before the journal records it, so a power cut cannot leave the journal saying an item moved while the disk still has it where it was. If that `fsync` fails, the item is `uncertain` and says where the file is.
- Permissions, modification times (of files and directories), the group, POSIX ACLs, `user.*` attributes, and file capabilities come across. Labels the system assigns itself, such as `security.selinux`, are left to the destination. If the destination cannot hold an attribute or ACL, a move that would remove the original for good is refused as `metadata-incompatible` before anything is published, and one that sends the original to Trash names what the copy lost. An owner or group that cannot be kept, or a setuid or setgid bit that would then belong to somebody else, is dropped and named, and the copy never grants its new group more than everybody already had.
- A compressed file keeps the same things, on the `.zst` itself. A `.tar.zst` stores each member's mode, owner, group and modification time, and cannot hold ACLs or extended attributes. A tree that has any follows the same rule: refused if the original would be removed for good, and named in the result if it goes to Trash.

One limit on space remains, and it does not lose data. A file whose other names are outside the tree is copied as a file of its own, because what it shares with is not being moved, and a scan that reached the outside name first counted its bytes there rather than in the tree. The copy can then need more room than the plan measured. When that happens it stops with `no-space`, what was staged is removed, and the source is untouched.
