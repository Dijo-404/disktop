# Disktop

**See where your disk space went, and get it back safely.** Disktop shows what fills your
Linux disks and helps you clean up. It has a full-screen terminal interface, and a command
line with JSON output for scripts.

- **Every disk at a glance.** Free space, partitions, mounts, and a warning before a disk
  fills up. Partitions that are locked or not mounted are listed too.
- **Scans that reach every directory.** Disktop can ask for your password and read
  protected directories as administrator. It only reads.
- **Finds what is worth looking at.** Large files, growth since the last scan, duplicates,
  old files, empty directories, broken links, build output, caches, containers, package
  caches, logs, old kernels and more.
- **Changes nothing on its own.** You review every change first. Files go to Trash by
  default, and you can undo that from History.

> **Version 2.0.0 is in development and not released.** This page describes it. The
> published version is
> [Disktop 1.0.0 on npm](https://www.npmjs.com/package/disktop/v/1.0.0), from 2026-10-07.
> It works differently in places: it needs Node.js 24 or 26 to run, and it measures
> protected directories separately instead of scanning them. The
> [release record](https://github.com/Dijo-404/disktop/blob/main/docs/release-readiness.md)
> has its verification, and its own
> [README](https://github.com/Dijo-404/disktop/blob/v1.0.0/README.md) describes it.

## Install

```sh
npx disktop@1.0.0            # run the published version without installing
npm install -g disktop@1.0.0 # or install the `disktop` command
```

`1.0.0` is also on
[GitHub Packages](https://github.com/Dijo-404/disktop/pkgs/npm/disktop) as
`@dijo-404/disktop`. Only the package name differs. GitHub asks for a token even for public
packages: use a personal access token (classic) with `read:packages` as the password.

```sh
npm login --scope=@dijo-404 --auth-type=legacy --registry=https://npm.pkg.github.com
npm install -g @dijo-404/disktop@1.0.0
```

To try 2.0.0, [build it from source](#development).

What 2.0.0 needs:

| | |
| --- | --- |
| System | Linux on x86-64 or ARM64. Any C library: glibc 2.28 or later uses one build, everything else a static one. |
| Kernel | 5.6 or later to scan and clean up. Older kernels can still list disks. |
| Node.js | Not needed to run Disktop. npm needs it to install the package. |
| `sudo` | Optional. Without it, Disktop scans what your account can read. |
| Other tools | Optional: `lsblk`, package managers, `docker` or `podman`, `journalctl`, `lsof`, `smartctl`, `notify-send`, systemd. A feature that needs a missing tool says so. |

The package runs no install script. Run Disktop as yourself. **Do not run
`sudo npx disktop`.** Disktop asks for administrator rights when it needs them.

## First steps

```sh
disktop            # open the terminal interface
```

1. The first page lists your disks. Press `2` for **Explore**.
2. Press Enter to scan everything on this computer, or `h` for your home directory only.
3. Type your password if Disktop asks, or press Esc to scan without it.
4. Open the largest directories with Enter. Go back up with `h`.
5. Press `3` for **Clean** to see what can be removed. Press `c` to review it.

The same from a script:

```sh
disktop --json                      # disks as JSON
disktop scan ~                      # scan a directory; changes nothing
disktop explore ~ --min-size 1GiB   # the largest things in it
disktop find duplicates --path ~/Downloads
disktop clean                       # what could be cleaned up
disktop clean plan FINDING_ID       # review one of them
disktop clean apply PLAN_ID --yes   # do exactly what was reviewed
disktop history                     # what was done
disktop undo ACTION_ID --yes        # put it back from Trash
```

## Scanning protected directories

Some directories can only be read by an administrator. When a scan starts in a terminal,
Disktop asks for your `sudo` password so that they are counted too.

- The part that runs through `sudo` gives up root before it reads anything. It keeps one
  right: reading any file or directory. It still cannot write or delete anything that you
  could not.
- To scan without it, press Esc in the terminal interface, or press Enter alone at the
  `disktop scan` prompt. The result says what was left out. In the terminal interface, press
  `A` later to include it.
- `disktop scan --sudo` requires administrator access. `disktop scan --no-sudo` never asks.
- Scripts are never asked. To turn the question off everywhere, set
  `administrator = "never"` under `[scan]` in the configuration.
- Btrfs snapshots are listed but not counted. They share space with your files, so
  counting them would count that space twice.

**One risk to know about.** If you installed Disktop in a place your account can write to,
such as your home directory, any program already running as you could replace it. The
replacement would then run as root the next time you type your password. An install that
only root can write avoids this. See the
[threat model](https://github.com/Dijo-404/disktop/blob/main/docs/threat-model.md#a-user-writable-install-and-sudo).

## The terminal interface

| Page | What it shows |
| --- | --- |
| **1 Disks** | Every disk and partition, how full it is, and how much is free. |
| **2 Explore** | What a scan found, one directory at a time, largest first. |
| **3 Clean** | Everything you could clean up, grouped by kind. |
| **4 Developer** · **5 Apps** | The same, only for developer tools or for installed apps. |
| **6 History** | What Disktop changed, with undo where it is possible. |

The bottom line shows the keys that matter now. `?` shows all of them.

| Key | Does |
| --- | --- |
| Arrows, or `j` `k` | Move. `g` and `G` go to the first and last row. |
| `1` to `6`, Tab | Switch page. |
| Enter | Open. `h` goes up one level in Explore. |
| `S` | Choose what to scan. `r` scans the same again. |
| `A` | Include protected directories. |
| `/` | Filter, for example `report ext:log >1GiB age>30 type:dir`. |
| `s`, `f`, `t` | Sort, find files, file types. |
| Space, then `c` | Select, then review a cleanup. |
| `u` | Undo a move to Trash, in History. |
| `U` | Switch between GiB and GB. |
| Esc | Close, or stop what is running. |
| `q` | Quit. |

No single key changes anything. After you accept a review, Disktop asks for your password
again, every time. If your account needs no password, or there is no `sudo`, it asks you to
type `yes` instead. Entering your password here does not make Disktop root: it still changes
files as you.

The terminal needs at least 40×10 characters. `NO_COLOR` turns colour off, and
`DISKTOP_ASCII=1` uses plain characters. `DISKTOP_NO_MOUSE=1` turns the mouse off.

## The command line

| Command | |
| --- | --- |
| `disktop devices` | All drives, partitions and volumes, with free space. |
| `disktop alerts check` | Exits with `1` when a disk is nearly full. `--threshold N`, `--notify`. |
| `disktop scan [PATH]` | Scan a directory and save the result. `--sudo`, `--no-sudo`, `--accounting`, `--cross-filesystems`, `--throttle`, `--max-depth`. |
| `disktop explore [PATH]` | Read a saved scan. `--sort`, `--kind`, `--min-size`, `--ext`, `--older-than`, `--type-totals`, `--owners`. |
| `disktop find duplicates\|stale\|empty\|broken` | Search a saved scan. |
| `disktop snapshots list\|diff` | What grew between two scans. |
| `disktop clean` | What could be cleaned up, with sizes. |
| `disktop clean plan FINDING_ID\|--path PATH` | Review one change. It is saved and expires. |
| `disktop clean apply PLAN_ID --yes [--permanent]` | Do what was reviewed. |
| `disktop history`, `disktop undo ACTION_ID --yes` | What was done, and undoing a move to Trash. |
| `disktop report --format json\|csv\|html` | A report to keep or share. |
| `disktop timer install\|uninstall` | A disk space check every hour. It never cleans. |
| `disktop completion bash\|zsh\|fish` | Tab completion for your shell. |

Add `--json` for machine-readable output. Exit status: `0` complete, `1` alert threshold
reached, `2` error, `3` incomplete result, `130` interrupted.
[docs/cli.md](https://github.com/Dijo-404/disktop/blob/main/docs/cli.md) has every option,
and [schemas/cli/v1](schemas/cli/v1) defines the JSON.

## How Disktop keeps your files safe

1. **Finding is separate from deleting.** The code that finds things cannot remove them.
2. **Every change is a reviewed plan.** It lists exact files and expires. Applying it
   cannot do anything else.
3. **Each file is checked again before it is touched.** If it changed since the review, it
   is skipped.
4. **System directories are refused.** There is no option that overrides this.
5. **Trash is the default.** Moving to Trash usually frees no space until you empty it.
   Disktop says so, and shows the real change in free space separately.
6. **Everything is written down** before and after it happens. If the outcome is not known,
   for example after a power cut, Disktop says `uncertain`, never "done".
7. **Disktop never changes your files as root.** Only a package or container manager can
   run with administrator rights, one reviewed command at a time.

The details and the limits are in the
[safety contract](https://github.com/Dijo-404/disktop/blob/main/docs/safety.md) and the
[threat model](https://github.com/Dijo-404/disktop/blob/main/docs/threat-model.md).

## What the numbers mean

- Sizes are the space files take on disk. `--accounting apparent` counts file lengths
  instead.
- A file with several names (hardlinks) is counted once.
- `unknown` means nobody measured it. It does not mean zero. `~` marks an estimate.
- Totals can differ from `df`. Snapshots, shared or compressed data, and deleted files that
  a program still has open are the usual reasons.
- A scan that missed something says so and exits with `3`.

## Settings and data

Settings are optional and live in `~/.config/disktop/config.toml`.
[docs/config.example.toml](https://github.com/Dijo-404/disktop/blob/main/docs/config.example.toml)
explains each one. You can also write your own cleanup rules there. A rule can only select
files; it cannot run a command.

Disktop keeps saved scans in `~/.local/share/disktop` and `~/.cache/disktop`, and plans
and history in `~/.local/state/disktop`. The XDG variables move them.

**The scan index can name files from protected directories** after an administrator scan.
Only your account can read it.

On WSL, `/mnt/c` and `/mnt/wsl` are left out unless you scan them by name. Set
`exclude_windows_mounts = false` under `[scan]` to stop leaving them out.

**Privacy:** Disktop makes no network requests and collects nothing.

## Limits

- Linux only.
- Sizes from package managers are their own estimates.
- SMART disk health, ZFS, WSL and some package manager actions have not been confirmed on
  real systems. The
  [support matrix](https://github.com/Dijo-404/disktop/blob/main/docs/support-matrix.md)
  shows what was checked, and the
  [tester guide](https://github.com/Dijo-404/disktop/blob/main/docs/tester-guide.md)
  explains how to help.

## Development

You need the Rust version in `rust-toolchain.toml`, and Node.js 24 or later for the tests
and release scripts.

```sh
npm ci
npm run build                  # target/debug/disktop
target/debug/disktop --help
npm run check                  # lint and every ordinary test
```

Start with [CONTRIBUTING.md](https://github.com/Dijo-404/disktop/blob/main/CONTRIBUTING.md).
Report security problems as described in
[SECURITY.md](https://github.com/Dijo-404/disktop/blob/main/docs/SECURITY.md).

## License

[Apache License 2.0](LICENSE). Bundled components keep their own licences, listed in
[THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES).
