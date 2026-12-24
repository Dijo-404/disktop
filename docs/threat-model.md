# Action threat model

This covers `2.0.0`, which is in development: what Disktop does to a user's files, and how
it uses administrator rights. It is the reasoning behind [safety.md](safety.md),
[ADR 0004](adr/0004-reviewed-action-pipeline.md) and
[ADR 0008](adr/0008-native-rust-and-administrator-scans.md). The engine is the same
`disktop` executable, started as `disktop __engine`; the client is the part that starts it.
Disktop makes no network requests and collects no telemetry, so there is no remote attack
surface to model.

## What is being protected

A user's data, and the user's correct belief about what happened to it. The second
matters as much as the first: a result that overstates what was freed, or understates
what was removed, is a failure even when no bytes were lost.

Since `2.0.0` Disktop also handles the user's `sudo` password, and protects it while it
holds it.

## Who the attacker is

Disktop runs as the user, on the user's machine, so the interesting attackers are not
remote. They are:

1. **Another local process running as the same user** — a compromised browser extension,
   a build script, a background sync client. It can create, move, and delete anything the
   user can, at any moment, including between Disktop's check and Disktop's action.
2. **A local user who can write into a directory Disktop will act in** — anyone with
   write access to a shared or world-writable parent, `/tmp` most obviously.
3. **Whoever authored the filenames** — an extracted archive, a downloaded dataset, a
   dependency's cache. Names are attacker-controlled input.
4. **Whoever authored a manager's output** — `apt`, `docker`, `snap` and friends produce
   text Disktop parses; a package name is also attacker-influenced input.
5. **The user, by mistake** — the most common case. Selecting the wrong directory,
   answering a prompt without reading it, or believing an estimate was a measurement.

The user acting deliberately is not an attacker. Disktop refuses protected paths anyway,
because an intentional `rm -rf /usr` is not a use case it needs to serve.

## Trust boundaries

| Boundary | What crosses it | Why it is not trusted |
| --- | --- | --- |
| Filesystem to scanner | names, sizes, link counts, mount topology | attacker-controlled; changes while being read |
| Provider to application | findings, estimates, scopes | a provider is ordinary code that can be wrong |
| Stored plan to apply | an expiring reviewed plan | a file the same user, or anything running as them, can edit |
| Client to engine | requests over stdin | a bug in the client must not be enough to delete the wrong thing |
| User to administrator scan | a `sudo` password, then a read-only engine | it starts as root, so it must give that up before it reads anything |
| Manager to adapter | command output and exit status | free-form text from another program |
| Disktop to screen, report, log | filenames and paths | a name can contain escape sequences, newlines, or a formula |
| User to manager command | a `sudo`/`pkexec` confirmation | authority for one fixed command, not for the process |

## Attacks and what stops them

**Swap the target between check and action (TOCTOU).** Resolve every operation from a
verified parent directory descriptor, never from a path string, with `openat2` refusing
symlinks and mount crossings; compare the live `{device, inode, mount, type, size, mtime}`
against the fingerprint the reviewed plan recorded and skip anything that differs. This
narrows the window to the last component. *It does not close it* — see residual risks.

**Point a symlink at something else.** Symlinks are never followed, during scan or
during deletion. A selected symlink can be removed as the link object, under the same
policy, and removing it never touches its target.

**Reach a protected path by another name.** `/home/user/link-to-etc`, a bind mount of
`/etc` under the home directory, `..` inside a plan, a path with a trailing slash or a
doubled separator. Targets must be absolute and already normalized — unnormalized input
is refused rather than resolved — containment is compared segment by segment over bytes,
and backing mount and root identity are checked so an alias does not inherit the
allowance. `/home/example-backup` is not inside `/home/example`.

**Escalate through configuration.** `additional_allowed_roots` cannot name a protected
root, and it cannot name a shared container root either — `/home`, `/tmp`, `/var/tmp`,
`/mnt`, `/media`, `/run/media` — because allowing `/home` would otherwise reach every
other account on the machine. An allowed root is the scope of cleanup, never a target
itself, so widening the allowlist cannot turn a whole root into one selection. An unknown
key or section is an error, and then none of the file is applied: Disktop runs with its
built-in defaults. So one typo also undoes a stricter setting such as
`administrator = "never"`. The dashboard, `devices`, `scan`, `alerts check`, `clean` and
`report` say so with the warning `config-not-applied`; other commands, such as `explore`,
do not. Every integer setting is bounded, so a typo cannot make a reviewed
plan effectively never expire. There is no `--force` for a protected path.

The policy works on path bytes and cannot see ownership, so a root the user configures
inside their own home but which another account can write to is not detected here; the
engine checks ownership and parent safety against live descriptors before acting.

**Edit a stored plan.** Plans are private, bounded regular files opened without
following symlinks. The ID inside must match the filename, expiry is validated, and
publication refuses to replace an existing reviewed ID. Corruption or an unknown shape
refuses the plan; there is no stored checksum that authenticates deliberate edits by
another process running as the owner. Every operation and argument is re-derived from
the validated data, and live fingerprints and the engine's own protected-path
check remain the authority at apply time. A plan's internal ID can never direct prune
outside the plan store.

**Inject through a filename.** A name containing `\u001b[2J`, `\u009b2K`, U+202E, a
newline, or a leading `=` reaches a terminal, a log, an HTML report, and a CSV cell.
Display text is sanitized at the boundary where it is created, not at each use: C0
controls and DEL become Unicode Control Pictures, C1 controls, the line and paragraph
separators, and the bidirectional marks, overrides and isolates become `<U+XXXX>`,
invalid UTF-8 becomes U+FFFD, HTML escapes every value, and CSV prefixes an apostrophe to
a cell starting `=`, `+`, `-`, `@`, tab, or carriage return. The lossless bytes travel
separately and are what the operation uses. The schemas reject a display string
containing any of those characters, so this cannot regress silently.

An exported HTML report is a page somebody opens in a browser, holding names other
people chose. It contains no script and loads nothing, and it carries a
`Content-Security-Policy` of `default-src 'none'; style-src 'unsafe-inline'`, so a
mistake in escaping still could not run a script or send anything anywhere.
`tests/integration/report.test.mjs` exports trees of hostile names and checks this.

**Clobber a file through a report.** `--output` names a file, and that name can be a
file somebody did not mean to lose or a symlink planted to point at one. A report is
staged under a fresh name and published with `link`, which refuses any existing name,
symlinks included, so nothing is ever replaced or written through. As root, Disktop
writes no report file at all; the person redirects stdout instead. Filesystems without
hard-link support refuse publication, because an exclusive placeholder followed by an
ordinary rename could overwrite a file swapped in by another process.

What this does *not* give is uniqueness: distinct byte sequences can render identically,
and a file named `\u2400` looks like one containing a NUL byte. Two targets can therefore
look alike in a prompt, which is why confirmation shows scope and counts rather than
relying on a name.

**Feed the parser a hostile request or response.** The engine rejects unknown fields, unknown
operations, wrong protocol versions, malformed base64, out-of-range integers, and
requests over 64 MiB, draining an oversized line so the next request stays in sync. The client
validates every event before acting on it and never treats a missing final event as
success.

**Escalate a privileged action.** Only a specific adapter escalates, with fixed
arguments, an absolute trusted executable path, and after plan confirmation. The argv is
derived from the plan's validated items by a fixed template on every read and never
stored, so an edited plan cannot choose the program or its options. Disktop
itself is never run as root for cleanup; under EUID 0 it changes no file. A failed authentication is a permission result, never
a fallback to unprivileged deletion.

**Turn an administrator scan into root.** The engine for such a scan starts as root through
`sudo`. Before it reads any input it takes the user's IDs and groups, keeps only
`CAP_DAC_READ_SEARCH`, clears every other capability set, sets `PR_SET_NO_NEW_PRIVS`, and
makes itself non-dumpable. It reads all of this back and exits if anything differs. It then
accepts only `hello`, `scan` and `cancel`. A bug in the scanner, or a hostile file name, can
at worst read what root can read. It cannot write, delete or run anything as root. The
index is written with the user's own rights, so a symlink planted in the cache directory
gains nothing. This protects against bugs and hostile data. It does not protect against a
replaced executable; see the next section.

**Steal the password.** It is typed into Disktop's popup, or at its prompt on the
command line, and written to the standard input of a `sudo … -v` process, and nowhere else: not an argument, the environment, a log,
the journal or an error. It never goes to the process that will speak the engine protocol.
The buffer has a fixed size and is overwritten when it is cleared or dropped. The screen
state holds only the number of characters. A program already running as the user may still
be able to read Disktop's memory or watch the keyboard. Disktop cannot prevent that.

**Press a key at the wrong moment.** Every change from the TUI needs a review and then the
password again, every time. Where no password exists, it needs a typed `yes`. The password
here shows intent. It gives Disktop no extra rights, and files owned by root stay refused.

## A user-writable install and `sudo`

This is the most important remaining risk.

**If your account can write to the place Disktop is installed, any program already running
as you can replace the executable. The next time you give your password for an
administrator scan, `sudo` runs the replacement as root.** Installs with `npx`, or with
`npm install -g` into a home directory, are like this.

- Giving up root does not help. The real Disktop does it; a replacement would not.
- `SHA256SUMS` does not help. It finds damage when you check it by hand. Nothing checks it
  at startup, and whoever can replace the executable can replace the check.
- Other ways to the same end exist for such a program, such as a false password prompt or a
  changed shell profile. The risk is not unique to Disktop. But the default setting asks for
  the password, so Disktop is a clear target.

To avoid it, install Disktop where only root can write, set `administrator = "never"` under
`[scan]`, use `--no-sudo`, or decline the password prompt. Disktop accepts this risk so that a
complete scan works for ordinary installs.
[ADR 0008](adr/0008-native-rust-and-administrator-scans.md) lists the alternatives.

## Attacks on belief and timing

**Make the user believe a wrong number.** Estimated selected bytes, bytes moved to Trash,
and observed free-space change are three separate values, never summed into one claim.
Manager-reported counts stay labelled estimated or unknown and are never promoted to
exact. A missing tool is a capability state, not a zero. The observed free-space change
may include unrelated activity, and Disktop says so rather than attributing it.

**Interrupt at the worst moment.** Intent is journalled before any side effect and the
outcome after it, by a single writer. `Ctrl+C` stops before the next item and records a
partial result. Startup reconciles unfinished records before offering undo. Recovery
tests inject failure around every journal transition and verify replay does not repeat a
successful destructive operation.

## Residual risks, accepted and documented

- **Last-component name swap.** An actor with write access to a target's parent directory
  can replace the final component between fingerprint verification and the operation.
  The window is minimized and tested, unsafe shared-writable parents are refused, and
  Disktop does not claim to eliminate this race.
- **A replaced executable run by `sudo`.** See
  [above](#a-user-writable-install-and-sudo).
- **An index that names protected files.** After an administrator scan, the user's own index
  holds names and sizes from directories only root can list. It has mode `0600`. Every
  program running as that user can read it. Snapshots and reports can carry the same names.
- **A `sudo` ticket that stays valid.** After an administrator scan, `sudo` may accept
  further commands from the same terminal session until Disktop exits. It then ends a ticket it
  created and leaves one that was already there. If Disktop is killed, the ticket stays until
  `sudo` lets it expire.
- **A plan edited by its owner.** Detected only insofar as revalidation and the engine's
  independent checks reject what it asks for. A checksum cannot authenticate against the
  user who owns the key material, and Disktop does not pretend otherwise.
- **Reclaimed space is not always predictable.** Reflinks, compression, snapshots, and
  files still held open by another process mean the bytes a scan counted and the bytes
  `statfs` reports freed can legitimately differ. Disktop reports both rather than
  reconciling them.
- **Trash frees nothing immediately.** A Trash move on the same filesystem relocates data
  without increasing free space until Trash is emptied. This is stated in the preview and
  in the result.
- **A caller that supplies an incomplete context.** `classify_generic_target` fails closed
  on an empty mount or excluded-root list rather than skipping those rules, but it cannot
  detect a context that is merely wrong — a stale mount list, for example. The engine's
  independent checks are what catch that.
- **Manager actions can be irreversible and imprecise.** A manager may not offer a
  preview or exact counts. Disktop refuses an action whose destructive scope cannot be
  bounded, and labels the rest honestly instead of inventing precision.
