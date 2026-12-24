# Engine protocol

Status: protocol version 1, as `2.0.0` uses it. `2.0.0` is not released.
[`schemas/native/v1/`](../schemas/native/v1/) is the normative wire contract:
`request.json` is one line in, `event.json` one line out.

The **engine** is the part of Disktop that reads trees and changes user files. In `1.0.0`
it was a separate program called the helper. Some field names, messages and schema
descriptions still say "helper"; they mean the engine.

## Starting the engine

The engine is the `disktop` executable itself, started as `disktop __engine`. The client
starts the executable it is already running from, with a fixed argument list and no
shell. `__engine` is not a user command and does not appear in help.

Nothing looks for a binary or checks a checksum at startup, because there is no second
file to find. Checksums are checked when a release is built, in CI, and in the package
tests; see [ADR 0003](adr/0003-prebuilt-binary-packaging.md).

`disktop __engine` takes no further argument except the administrator reader below.
Anything else exits with status 1 and a message on stderr. The engine raises its own
descriptor limit to the hard limit before it reads a request.

### Administrator reader

An administrator scan needs to open directories the ordinary user cannot. The client
runs:

```text
sudo -n -- /path/to/disktop __engine --reader UID:GID:GROUP,GROUP
```

The client never writes a password to this process. A separate `sudo` call has already
checked it. `UID`, `GID` and the supplementary groups are the ordinary user's. The group
list may be empty. UID 0, signs, names, missing fields and extra fields are refused.

The engine must start as root. Before it reads any request it:

1. sets the supplementary groups, then all group IDs, then all user IDs to that user;
2. reduces its permitted and effective capabilities to exactly `CAP_DAC_READ_SEARCH`,
   and clears the inheritable and ambient sets;
3. turns off `PR_SET_KEEPCAPS`, sets `PR_SET_NO_NEW_PRIVS`, and makes itself
   non-dumpable.

It then reads all of that back: user and group IDs, groups, capability sets, and each
flag. If any value differs, it exits with status 1 without reading a request.

`CAP_DAC_READ_SEARCH` lets a process read any file and search any directory. It gives no
right to write. So the reader can list every directory, but it writes its index as the
ordinary user and cannot change anything that user could not.

The reader accepts only `hello`, `scan` and `cancel`. Every other known operation answers
`permission-denied`. `hello` lists only those three.

A client that already runs as root starts no reader. It sends `administrator: true` with
the scan instead, and an engine that is neither a reader nor root answers
`permission-denied`.

The index of an administrator scan names files from directories only root can list, and
the ordinary user can read that index. [threat-model.md](threat-model.md) covers this and
the risk of running a user-writable executable through `sudo`.

## Transport and negotiation

Requests go to stdin and events to stdout, one JSON object per line. Stderr carries
diagnostics only.

The client starts with `hello`. The answer holds the version (`helperVersion`), the build
checksum (`null` in a development build), the platform, the architecture, whether
`openat2` works, and the supported operations. `probe` returns the same facts. `openat2`
is probed on `/`, so an unreadable working directory does not look like a missing kernel
feature.

Every request has a protocol version, a request ID, an operation, and arguments. Unknown
fields, versions and operations are refused. A request ID is 1 to 128 ASCII letters,
digits, `.`, `-` or `_`. An ID that is still running cannot be used again.

Every event repeats the request ID and carries an event ID that counts from 1 for that
request.

- A quick operation emits one `complete` or `error`.
- `scan`, `hash-candidates`, `inspect` and every action that changes user files run on
  their own thread. Each emits `accepted`, then any `progress` or `item-result`, then
  exactly one `complete` or `error`.
- A scan reports progress after 4,096 entries or 250 ms, whichever comes first, and at
  most ten times a second.

A missing final event is never success. All events leave through one lock, so two
requests never mix inside one line.

### Limits

- **Request size.** One request line may be 64 MiB. A longer line is read to its end and
  answered with `request-too-large`, and the next request works. The engine takes the
  request ID from the first 4,096 bytes when it can, so the client can end the right
  request. If it cannot, `requestId` is `null`.
- **Malformed requests.** The same rule applies: `invalid-request` carries the request ID
  when the line holds a valid one.
- **Concurrency.** At most eight threaded operations run in one session. A ninth is
  refused. `cancel` still works.

### Cancellation

`cancel` names the request to stop. A scan stops at a directory boundary, closes its
handles, stores what it read, and emits `complete` with `complete: false` and a
`cancelled` warning. An ID that is not running answers `unknown-request`.

Closing stdin means the client has gone. The engine cancels every running request, waits
for each to finish, and exits.

## Path and number encoding

Linux paths are bytes, so every path in a request is canonical base64 of the raw bytes.
The engine never resolves a path from display text. A path with a NUL byte is refused.
Names in the index keep their exact bytes, including invalid UTF-8 and control bytes.

Device and inode numbers, counts, byte sizes, and nanosecond timestamps are decimal
strings, so no JSON reader can round them. A leading zero or a sign is refused. Allocated
and apparent sizes are separate fields. See
[ADR 0005](adr/0005-lossless-values-in-contracts.md).

## Operations

| Group | Operations | What they do |
| --- | --- | --- |
| Handshake | `hello`, `probe` | Version, platform, `openat2` probe, supported operations. |
| Control | `cancel` | Stop a named request at a safe point. |
| Read | `scan`, `query-index`, `hash-candidates`, `inspect` | Walk a tree into an index, page through that index, find duplicate candidates in it, and digest everything below a reviewed directory. |
| Change | `trash`, `erase`, `empty-trash`, `restore`, `dedup-hardlink`, `copy-move`, `compress` | Check the plan and target again, act, and journal each item. |
| Manager journal | `manager-begin`, `manager-append`, `manager-finish` | Record a manager action. The engine never runs a manager command. |
| Recovery | `journal-reconcile` | Settle interrupted records, then return a page of history. |

Listing and reconciling are one operation, so nobody can read a history that still claims
an abandoned action is running. A page holds at most 200 records and stops at 5,000 items
in all. A record shows its first 1,000 items and counts the rest in `itemsOmitted`.
`restore` reads the whole record from the journal and does not depend on this page.

Under EUID 0 every "Change" operation is refused.

## Scanning

The walk opens each directory with `openat2` and `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS |
RESOLVE_NO_MAGICLINKS`. It adds `RESOLVE_NO_XDEV` unless `crossFilesystems` is set. So a
symlink, a `..` or a procfs link cannot lead it out of its tree. A kernel without
`openat2` gets `unsupported-kernel` and no scan. There is no weaker fallback.

The walk keeps one open directory per level and goes at most 512 levels deep. Its memory
follows the depth of the tree, not the number of files. A scan that stays on one
filesystem never triggers an automount.

### Mounts

A scan without `crossFilesystems` stays on the root's filesystem. That includes other
mounts of the same filesystem when they show a part nothing else in the scan reaches,
such as a Btrfs `/home` subvolume under `/`. The engine decides this from
`/proc/self/mountinfo` and checks the mount ID again on the directory it opened.

It does not enter another filesystem, a mount that repeats a tree the scan already
reaches, or a mount that shows a wider tree around one it already reaches. Each is
reported as `crossed-filesystem-skipped`, and the message says which case it is. So is a
mount that lies below one of these and that no root reaches.

With `crossFilesystems` it enters every filesystem, and still enters each tree of each one
once. NFS mounts are always entered, because the kernel does not say which part of the
server they show.

### Roots, excludes and snapshots

- When one root contains another, the inner root is counted first and its directory is
  not added to the totals again. The outer directory's own size still includes it. The same
  holds for two roots that are two mounts of one directory.
- An exclude that is a chosen root, or contains one, is dropped for that root. That is how
  a disk under `/run/media` can be scanned while `/run` is excluded by default.
- Excludes are compared by real location as well as by name, so a root reached through a
  symlink does not bypass them.
- In an administrator scan, a nested Btrfs snapshot is listed but not entered, unless it
  is itself a root. Snapshots share space with their source, so entering one would count
  that space twice. One `snapshot-not-counted` warning says how many there were. An
  ordinary nested subvolume is entered.

### What a scan could not read

A row for a directory the walk did not enter, or could not finish reading, has no
`childEntries` and says why in `notEntered`:

| `notEntered` | Meaning |
| --- | --- |
| `permission` | This account may not read it. |
| `other-filesystem` | A mount the scan stays out of. |
| `snapshot` | A Btrfs snapshot, listed but not counted. |
| `depth` | Below the depth limit. |
| `excluded` | An exclude covers it. |
| `changed` | It was moved or replaced while the scan ran. |
| `error` | Another read error. |

Its size is unknown, never zero. `unentered` finds these rows, except those marked
`excluded`. An excluded row appears only when a query names its parent or its exact path.

A directory that can be listed but not searched (mode `0444`) is `permission`, not
`changed`. A symlink is `broken` only when its target is known not to resolve. One whose
target cannot be checked is not called broken.

Warning codes a scan emits are `inaccessible-directory`, `unreadable-entry`,
`changed-during-scan`, `crossed-filesystem-skipped`, `symlink-not-followed`,
`depth-limit-reached`, `snapshot-not-counted`, `cancelled` and `warnings-truncated`.
`inaccessible-directory` is a refused permission or a scan root that could not be opened,
and `inaccessibleDirectories` counts them. `unreadable-entry` is a file or directory that
the filesystem failed to read, such as a damaged one; administrator access does not help. At most 256 are listed;
`warnings-truncated` counts the rest by code. A result with `complete: false` always
carries a warning that says what is missing. The CLI adds `scan-not-administrator` itself
when a scan wanted administrator access and ran without it; the engine never sends that
code.

### Bytes

Bytes count once per `(device, inode)`. A second hardlink is indexed with `shared: true`,
and its bytes go to `sharedBytes`, never into the totals. Each directory's size is added
up on the way back out, so a listing can rank directories without a second walk.

## The index

`scan` and `query-index` carry the `indexDirectory`. The client owns the location, because
a query often runs in a different engine process from the scan that wrote the index.

Each scan is one SQLite file under `index-v3/`. The directory has mode `0700` and the
files `0600`, because the index names every file it saw.

1. A scan writes `<scanId>.sqlite.partial`, with no secondary index and no `fsync` per
   commit. A crash leaves a file that is thrown away.
2. At the end, finished or cancelled, the engine builds the indexes, writes the totals,
   syncs the file, and renames it to `<scanId>.sqlite`. Nothing writes to it again.
3. Queries open that file read-only, so a reader never waits for a writer.

The writer holds a lock on its partial file. A later scan removes a partial file only when
it can take that lock, so it never removes one another scan is writing. Old scans are
removed as whole files when there are too many or they use too much space. An index that
cannot be read is an error, not a pruned scan.

A page holds at most 1,000 rows and a cursor for the next page. `parentId` lists one
directory, `underPath` a whole subtree, and `atPath` the one row at exactly that path. A
path the scan never saw is refused. To browse a directory, ask for its row with `atPath`,
then page its children with `parentId`. Pages for one directory, and for a large subtree
sorted by size or time, come from an index. Name search and the rare-flag filters read
their whole range.

## Finding duplicates

`hash-candidates` reads the index, then file content, in three steps:

1. Group regular files by size. A size only one file has is never opened.
2. Compare a digest of the first and last 64 KiB.
3. Compare a digest of every byte.

Two names for one inode count as one file, because removing one frees nothing. Each file
is opened without following a symlink, and its identity is checked before and after
hashing. A file that changed makes the result incomplete.

The output has a limit on groups, on files per group (both at most 1,000), and on size
(8 MiB). Reaching one makes the result incomplete and says so. At most 64 warnings about
single files are listed. Scratch data goes to an anonymous on-disk database that is
released when the search ends.

A digest only groups candidates. It never allows a change. See
[ADR 0006](adr/0006-content-identity-and-archive-dependencies.md).

## Manager actions

The client runs a manager command; the engine records it.

- `manager-begin` stores the action, its commands in order, and the reviewed items, in one
  transaction. It answers with the action's ID.
- `manager-append` with `phase: "started"` is durable before each command starts.
  `phase: "finished"` follows, with the exit status and the end of its output.
- `manager-finish` stores the outcome of every reviewed item, plus anything else the
  manager removed (`observed`), in one transaction. The action is `complete` only when
  every item completed and every command exited with 0. Otherwise it is `partial`.

Only the engine process that began an action may append to it or finish it. If that
process dies, a command that started and never finished becomes `uncertain`, and so does
the action. The engine checks every tool against its own list and refuses an argument or
item with a control byte.

## Changing files

Every action follows the same steps:

1. Check the target against the protected-path rules. The lists are shared with the rest
   of Disktop through `disktop-core`; the engine applies them itself and does not trust the
   client's answer.
2. Open the target's parent one segment at a time from `/`, without following symlinks.
3. Compare the live file with the reviewed fingerprint: device, inode, type, size and
   modification time.
4. For a directory, compare the digest of everything below it.
5. Write the intent to the journal.
6. Act.
7. Write the outcome, then emit `item-result`.

An item that fails a step stops there, its reason goes to the journal, and the next item
begins. An item never reached because of a cancel is recorded the same way. The whole request is
refused when `openat2` is missing, the mount table cannot be read, or the user's home
directory cannot be found.

`mountId` travels with the fingerprint as context and is not compared.

A parent directory other accounts can write to, without a sticky bit, is refused. A
group-writable directory is accepted only when it belongs to this user, the group is this
user's own private group, and it has no access list. A group counts as private only when
`/etc/nsswitch.conf` names no directory service for accounts, because the engine cannot see
who else such a service puts in it.

The engine is the only writer of action history. It writes with `synchronous = FULL`. The
journal directory must belong to the user and has mode `0700`. The journal is a regular
file with one link and mode `0600`. If any of that cannot be made true, the action is
refused before it starts. No directory above the journal may belong to, or be writable
by, another ordinary account.

A result keeps these apart: selected bytes, bytes moved to Trash, free space before and
after, completed, skipped and failed counts, and whether undo is possible. Bytes are the
plan's own measurement. The free-space readings are the observation beside it.
[safety.md](safety.md) has the full rules and limits.

### Hardlink replacement

`dedup-hardlink` opens the kept file once, syncs it, and holds it open for the whole
action. For each target it checks, in order:

| Check | Refusal |
| --- | --- |
| Already the same inode | `already-linked`, skipped |
| Same filesystem | `different-filesystem` |
| Same owner, group, permissions, ACLs and extended attributes | `metadata-incompatible` |
| Same content, byte for byte | `content-changed` |

It then links the kept file under a staging name in the target's directory, checks that
the staged link is the kept inode, exchanges the two names, and checks the old file again.
A file that changed in between is exchanged back. Only then is the old inode released. A
filesystem that cannot exchange names answers `unsupported-filesystem`.

An item reports the bytes it freed. That is zero when the old file had another name.
Nothing goes to Trash, and undo is not possible.

### Move to another disk

`copy-move` checks the destination directory once, before any item. For each item it:

1. refuses early if the source could not be sent to Trash or removed as planned, if the
   name is taken, or if the destination has too little free space;
2. copies to `<name>.disktop-partial-<pid>-<n>`, keeping the group, ACLs, extended
   attributes, permissions, modification times, and holes in sparse files;
3. syncs the copy, reads it back, and compares digests;
4. checks that the source has not changed;
5. publishes with a rename that never replaces an existing name, and checks that the
   published name is the copy it verified;
6. syncs the destination directory;
7. checks the source again, then sends it to Trash or removes it, as the plan says.

A failure before step 5 removes the staged copy and leaves the source alone. After step 5,
a source that cannot be dealt with is kept and the item is `uncertain`.

Some filesystems cannot hold every attribute. With the source going to Trash, the item
completes and names what the copy lost. With permanent removal, a lost ACL or extended
attribute stops the item as `metadata-incompatible`, before anything is published.

A mount inside the source, a socket, a device node or a FIFO stops the item. A symlink is
copied as a symlink.

### Compress

`compress` follows the same steps. A file becomes `<name>.zst` and a directory
`<name>.tar.zst`. The archive includes the directory's own entry. An empty
`destinationDirectory` means beside the source.

The check is different: the engine decompresses the archive and compares the digest with
that of the bytes that went in. It also reads a directory's archive back as a tar.

An archive is published with mode `0600`, because it can hold private files from inside a
public directory.

### What undo needs

`trash`, and a move or compress that sends its source to Trash, record where the
**source** went. `restore` uses that to put it back and never overwrites what is there
now. The published copy or archive stays. A permanent action records no such place, so
there is nothing to restore.

## Tests

Rust tests beside the engine's code cover the protocol, the walk, the index, and every
action in temporary sandboxes. `tests/contract/native-schema.test.mjs` checks the schema
examples. `tests/integration/native.test.mjs` starts the real engine and checks its output
against `event.json`. `tests/recovery/journal.test.mjs` kills it in the middle of an action
and reads the journal back.

A change to a request, an event, the index layout or the journal needs its schema,
examples, tests and this document changed with it.
