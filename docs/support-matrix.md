# Linux support matrix

This page says what Disktop needs, and what has been checked on which system.

- **For `2.0.0`**, this page lists what it needs, what CI checks on every commit, and what was
  seen on real systems. Anything not listed as checked is not validated.
- **The results further down are from `1.0.0`**. It was a different program, so they do not
  prove anything about `2.0.0`. The [release record](release-readiness.md) has the details.
- **Four checks were deferred to testers on 2026-10-07** by the release owner: SMART health,
  ZFS, WSL, and manager actions other than package caches. They are still **unvalidated**, for
  both versions.

## What 2.0.0 needs

| Requirement | Minimum | Below it |
| --- | --- | --- |
| Operating system | Linux, set by `os` in `package.json` | npm does not install it. macOS is not supported. |
| Architecture | x86-64 or ARM64 | `bin/disktop` says so and exits with status 2. `package.json` lists no `cpu`, so npm itself does not refuse. |
| Kernel, to scan or change files | 5.6, for `openat2` | Refused as `unsupported-kernel`. Listing disks still works. The same happens when a sandbox blocks `openat2`. There is no weaker fallback. |
| C library | none | The glibc build runs with glibc 2.28 or later. Everything else, such as Alpine or an older glibc, gets the static musl build. |
| Node.js | not needed at runtime | npm needs Node.js to install the package. |
| `sudo`, for an administrator scan | any version that can keep a login for a short time | An ordinary scan runs, or `--sudo` fails with `permission-denied`. |

The launcher checks the architecture and glibc version only. It does not check checksums.
[ADR 0003](adr/0003-prebuilt-binary-packaging.md) has the packaging contract.

## Administrator access

| Case | What should happen | Checked |
| --- | --- | --- |
| `sudo` with a password | One prompt, then a complete scan. | On 2026-12-24 on one Arch host with Btrfs on LUKS: 8,907,237 entries on four disks and no directory refused. The scan stayed incomplete because an NTFS disk could not read 25 files. |
| A wrong password | Nothing changes. | In a container with a real `sudo`, before the last changes to `2.0.0`. The test suites use a stand-in for `sudo`. |
| An account that needs no password | No prompt for a scan. The TUI asks for a typed `yes` before a change. | The change, in the same container. |
| No `sudo`, or an account that may not use it | An ordinary scan with `scan-not-administrator`. The TUI asks for a typed `yes` before a change. | The change, in the same container. |
| `sudo` set to keep no login (`timestamp_timeout=0`, or one login per process) | Administrator scans from the TUI are unavailable, with that reason. | Not validated. |
| `sudo-rs` | Not known. | Not validated. |
| FUSE and NFS mounts that refuse root | FUSE should work, because the scan runs with your user ID. NFS may still refuse. | Not validated. |
| Btrfs snapshots | Listed, not counted, with `snapshot-not-counted`. | 42 snapshots on the same Arch host. |

## What CI checks for 2.0.0

`scripts/build-release.mjs` builds all four executables. The publish workflow builds them the
same way.

| Check | Where |
| --- | --- |
| `disktop-linux-x64-gnu`, `disktop-linux-x64-musl`, `disktop-linux-arm64-gnu` and `disktop-linux-arm64-musl` build, match their names, and match `SHA256SUMS` | x86-64 runner |
| Each executable starts and reports the right version | its own architecture: Ubuntu 24.04, AlmaLinux 8 (glibc 2.28) and Alpine |
| The launcher picks a working executable | the same three systems |
| The package holds only allowed files, installs, and scans | Node.js 24 and 26 for npm, on x86-64 and ARM64; Alpine; Ubuntu, Fedora and Arch containers |
| Full disk, full journal, read-only source, and moves between disks | a private container, with no skipped cases |
| Real apt, DNF5 and pacman cache cleanup | disposable containers |

CI does not run an administrator scan through a real `sudo`.

## Results from 1.0.0: distributions

These are the recorded results of the published version. "Helper" is the separate Rust program
it used.

| Environment | Planned checks | Current status |
| --- | --- | --- |
| Ubuntu | TypeScript/Rust checks, dpkg and apt adapters, integration tests, PTY tests, packed install. | CI container (`ubuntu:24.04`): PTY, read-only manager discovery/kernel preview, inventory and package smoke tests as an ordinary account; root inventory from a root-owned global install. Actual apt cache cleanup passed through a reviewed plan, exact-command sudo and native journal in a disposable Ubuntu 24.04 container. Kernel purge and other manager mutations still need separate checks. |
| Fedora | rpm/dnf adapters and Linux integration tests in container or VM. | CI container (`fedora:latest`): the same checks, including dnf cache discovery and kernel preview. Actual DNF5 cache cleanup passed through the real reviewed pipeline on Fedora 44; old-kernel removal remains unproven. |
| Arch | pacman adapter and Linux integration tests in container or VM. | CI container (`archlinux:latest`): the same checks, including pacman cache discovery. Actual pacman cache cleanup passed through the real reviewed pipeline in a disposable Arch container. |
| Host or VM with systemd and representative mounts | User timer, scoped privilege, mount topology, SMART where hardware permits, Btrfs/ZFS where available. | Partly, on one Arch host (kernel 6.18, util-linux 2.42): Btrfs on LUKS with six subvolume mounts scanned as one filesystem (291 GiB of 331 GiB used found, the rest unreadable to the user or shared between files), a FAT `/boot` and the pseudo filesystems refused, an unmounted NTFS partition and a locked LUKS drive listed, and the read-only measurement as root through pkexec's desktop dialog (583 unreadable directories, 55.9 GiB). The current timer and mount-fault checks are recorded below. Non-cache privileged manager cleanup, SMART health and ZFS remain unvalidated. |
| WSL | Detect Windows mounts and exclude `/mnt/c` by default; naming the path scans it, and `exclude_windows_mounts = false` in the `[scan]` section of `config.toml` stops leaving it out. | Not validated. |
| tmux and SSH terminal | 80×24 layout, mouse fallback, `NO_COLOR`, ASCII rendering, and terminal restoration. | tmux drew at 80×24, handled resize and below-minimum states, and restored the shell screen. A real rootless loopback SSH server passed ASCII/NO_COLOR output and quit/SIGINT restoration, including exact stty state. Mouse input is exercised by PTY tests; mouse through a remote SSH/tmux chain remains unproven. |

Containers cannot prove hardware health, real mount behavior, privilege prompts, or terminal behavior for every host. Those cases need a host or VM check before a support claim is made. Linux distribution names above describe the CI targets, not a complete compatibility list.

## Results from 1.0.0: manager adapters

| Adapter | Distribution | Checked here |
| --- | --- | --- |
| apt (`apt-get clean`), old kernels (`dpkg --purge`, simulated with `apt-get -s purge`) | Debian, Ubuntu | Actual cache cleanup through scoped sudo and the native journal on Ubuntu 24.04; kernel removal remains fixture coverage. |
| dnf (`dnf clean packages`), old kernels (`rpm -e`, tested with `rpm -e --test`) | Fedora | Actual DNF5 cache cleanup through scoped sudo and the native journal on Fedora 44; kernel removal remains fixture coverage. |
| pacman (`pacman -Sc`) | Arch | Actual cache cleanup through scoped sudo and the native journal in Arch; host cache discovery remains read-only and kernels report nothing to remove. |
| journald (`journalctl --vacuum-size`) | systemd hosts | Disk usage read on an Arch host (read-only). |
| Snap (`snap remove --revision`) | Ubuntu and others | Fixture output; not run on a host. |
| Flatpak (`flatpak uninstall --unused`) | any | Installations listed on an Arch host (read-only). |
| Docker, Podman | any | Docker read on an Arch host (read-only), including the named-versus-anonymous volume split; Podman from fixture output. |
| systemd-tmpfiles (`--clean`, crash prefixes) | systemd hosts | Dry runs on an Arch host. |
| `sudo -n` refusal | any | Observed on an Arch host where sudo needs a password. |
| systemd user timer | systemd hosts | Real user-manager runtime install, fixture alert execution, disable and removal passed using throwaway unit files. Existing timer units are preserved. |

The mandatory disposable-manager gate runs real apt/DNF5/pacman cache cleanup as an
ordinary account, with only the exact reviewed command granted sudo rights. It refuses
host execution, writable repository mounts, cache mounts and any cache containing more
than its root-certified fixture. It checks plan review, started/finished journal
acknowledgements, removal, live verification, preserved package databases/sentinel data,
complete history and refused undo. No fake command runner participates. Other manager
mutations retain real-helper/fake-runner integration coverage and the host gaps above.

The 2026-10-07 host inventory found both connected NVMe SSDs and all eleven persistent
partition/mapper/LVM entries, including EFI/reserved/swap partitions. Actual private
mounts proved same-filesystem coverage and bind/other-filesystem exclusions. The
isolated container fault gate proved full output, full journal, read-only source and
cross-device actions without skips. The real user timer and SSH checks are now
validated, as are actual apt/DNF5/pacman cache mutations in disposable containers.
Non-cache manager mutations, SMART hardware health, ZFS and WSL remain the outstanding
environment checks, assigned to testers after initial publication. See the
[tester guide](tester-guide.md) for checks and evidence to attach to a result PR.
The packed CLI's actual SMART queries under read-only NVMe device
mappings reported permission denial and incomplete discovery safely, without claiming
health or widening privileges. Earlier read-only scoped `du`/pkexec and Btrfs
host results above remain evidence for those narrower behaviors.

## Optional tools

| Dependency | Feature area | If absent or denied |
| --- | --- | --- |
| `lsblk`, mountinfo, `statfs` | Device, mount, capacity and inode inventory | Report what source is unavailable and mark inventory incomplete. |
| `lsof` | Deleted-but-open files | Show `missing-tool` or `permission-denied`; do not report zero open files. memfds, shared memory and anonymous inodes are excluded from the total, because those bytes were never on a disk. |
| `smartctl` | SMART health | Show unavailable or permission state. smartctl exits non-zero with an empty stderr when it cannot open a device, so the denial is read from its own JSON. |
| apt/dnf/pacman, Snap, Flatpak | Package counts, sizes, managed cleanup | Disable only the affected adapter and show why. |
| Docker/Podman | Container footprint and cleanup | Disable the affected manager action; never delete its storage directly. |
| `btrfs`, `zfs` | Subvolume and snapshot listing | A machine without them is a machine without them, not an incomplete reading. A ZFS denial is reported and makes the result incomplete. A Btrfs refusal is a warning only, because `btrfs` prints the same error on a filesystem that is not Btrfs. |
| `notify-send`, systemd user instance | Opt-in desktop alert timer | CLI alert check remains usable; notification/timer capability is separate. |
| `sudo` or `pkexec` | Reviewed privileged manager action | Refuse that action when scoped elevation cannot run. Disktop itself never runs as root for it. |

Network and removable mounts are shown in the disk list. "Everything on this computer" leaves them out and says so; choose one to scan it. Scans stay on one filesystem by default, which includes that filesystem's other subvolume mounts below the root (Btrfs `/home` under `/`); unmounted data partitions and locked encrypted containers are listed with their size and no usage. Permission-denied paths and optional-tool gaps must remain visible in TUI and JSON. A successful read-only inventory does not imply that cleanup is supported on the same host.

Crash cleanup uses filesystem birth time to distinguish recycled staging inodes.
On a filesystem that does not report it through `statx`, a partial output whose
size or modification time changed since staging was recorded is kept and named in
history for review. Undo requires the journal's complete moved-file fingerprint;
older internal records lacking it remain readable but their undo is refused.
