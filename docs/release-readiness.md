# Release records

## 2.0.0

`disktop@2.0.0` was published on npm on **2026-12-24 at 06:02:10.532 UTC**, and `latest` points
to it. The tag, the commit and the artifact never change.

| Evidence | Recorded result |
| --- | --- |
| Tag and commit | `v2.0.0`, `5fc030b01794e39cd07e7a0b02d5143c1daa6c87` |
| CI on that commit | [Run 51511354576](https://github.com/Dijo-404/disktop/actions/runs/51511354576), 23 of 23 jobs |
| Publication | [Run 51512841581](https://github.com/Dijo-404/disktop/actions/runs/51512841581), approved by the release owner in `npm-publish`. Its registry check passed. |
| Artifact | `disktop-2.0.0.tgz`, SHA-256 `576d54a5b7f45668cbfb3f35b4c225a99782f4f22979aa4694dfc5150703c6ed`, integrity `sha512-X5/DasVvtFtheGPUeXxHkxmDgNC8g15T9jhV/eN+0UCPcLBABbchLCcdBFIdzxee1Qh8a1o9aTFE3nXAsQK8sA==` |
| Check outside the workflow | The tarball from npm has the SHA-256 the workflow recorded. `npm audit signatures` verified the registry signature and the attestation. |
| Verification workflow | [Run 51524609485](https://github.com/Dijo-404/disktop/actions/runs/51524609485) of `verify-release.yml` passed against the published package. |
| Memory and speed at one million entries | Run by hand on 2026-12-24, on the CI build of commit `41b193a`. The program in the artifact is identical to it. All five tests passed: engine peak 22.5 MiB, first progress after 102 ms. |

What was seen on real systems, and what is still not validated, is in the
[support matrix](support-matrix.md).

## 1.0.0

This part is the record of `1.0.0`. It describes that version only: its Node.js program, its
separate Rust helper, and the checks that were run on them. It is no evidence for `2.0.0`.

`disktop@1.0.0` is publicly available on npm, with `latest` pointing to `1.0.0`.
The registry records publication at **2026-10-07 18:05:58.620 UTC**. The same
artifact, renamed `@dijo-404/disktop`, has been mirrored on GitHub Packages since
2026-11-08 ([record](#github-packages-mirror)).
Engineering and independent postpublication verification passed on 2026-10-07.

**Release-owner decision, 2026-10-07:** the remaining real-environment checks for
SMART hardware health, ZFS, WSL and non-cache manager mutations are assigned to
testers after the initial publication. These checks remain unvalidated and are
deferred from the initial-publication prerequisites. The
[support matrix](support-matrix.md) records their status; the
[tester guide](tester-guide.md) describes the follow-up evidence.

Phase 8 is **complete under that dated manual-check deferral**. All automated
CI/safety/recovery/performance/advisory gates, exact-artifact verification and
protected publication approval passed. Independent clean registry installation
and cryptographic signature/provenance verification passed after the original
publish workflow's immediate registry check failed. The read-only remote verification
recovery also passed, without repeating publication.

### Publication and verification

| Evidence | Recorded result |
| --- | --- |
| Reviewed source | Tag [`v1.0.0`](https://github.com/Dijo-404/disktop/tree/v1.0.0), commit [`3d6448560d19d75b27fce75765819d89f36be09e`](https://github.com/Dijo-404/disktop/commit/3d6448560d19d75b27fce75765819d89f36be09e). |
| Reviewed-source CI | [Run 37659556807](https://github.com/Dijo-404/disktop/actions/runs/37659556807): all 19 jobs passed. |
| Protected publication | [Run 37661525351](https://github.com/Dijo-404/disktop/actions/runs/37661525351), attempt 1: build/artifact gates passed, protected approval was granted, and `npm publish` succeeded. The workflow's overall result is **failure** because its immediate registry verification returned 404. |
| Public registry | [`disktop@1.0.0`](https://registry.npmjs.org/disktop/1.0.0) and `latest` are available. Actual publication timestamp: 2026-10-07T18:05:58.620Z. |
| Registry tarball | [Downloaded artifact](https://registry.npmjs.org/disktop/-/disktop-1.0.0.tgz) matches the reviewed SHA-256 `a2deddd76c137e349370fb839b887baff14b3ec27c649f1ce809616bf8b39acd`; 7,925,061 compressed bytes and 192 allowed files. |
| Clean registry consumer | Installation succeeded in a fresh prefix; CLI version is `1.0.0`. All ten package consumer checks passed with no skips, covering help/version, JSON, inventory, a real packaged-helper scan, global installation, npm execution and tamper refusal. |
| npm signature audit | `npm audit signatures --json --include-attestations` passed with empty `invalid` and `missing` results, verifying `disktop@1.0.0` and its npm publish/SLSA v1 bundles. |
| Independent cryptographic verification | Passed at 2026-10-07T18:15:40.150Z: both registry ECDSA signatures verified using TUF-authenticated keys; npm publish and SLSA DSSE/SCT/Rekor bundles verified. The certificate's GitHub OIDC issuer and exact `publish.yml@refs/heads/main` identity, source commit, workflow invocation and artifact digests all match. |
| Public attestations | [Registry bundles](https://registry.npmjs.org/-/npm/v1/attestations/disktop@1.0.0): provenance Rekor entry `3133905813`, integrated at 18:01:44 UTC; npm publish entry `3133923981`, integrated at 18:05:59 UTC on 2026-10-07. Both identify the same `disktop@1.0.0` SHA-512 digest as registry integrity. |
| Read-only remote verification recovery | [Run 37667376793](https://github.com/Dijo-404/disktop/actions/runs/37667376793) passed on PR #21: exact source/tag and tarball digest, clean registry install, npm signature audit, certified GitHub signer and source identity, help/version, all ten package checks and final unchanged-artifact checksum. The workflow has read-only permissions and no publication credential or publishing step. |

The original workflow's early 404 is preserved as a failed verification attempt,
not rewritten as a successful run. Public metadata briefly showed npm's temporary
`0.0.0-stage` placeholder before `1.0.0` became available; that observation does not
represent an ongoing approval requirement. The release was not republished.

These are postrelease repository records. The tagged source and npm tarball retain
their original documentation; later documentation commits neither move `v1.0.0`
nor replace its artifact. See [the publication record and verification procedure](../CONTRIBUTING.md#publish-100).

### GitHub Packages mirror

GitHub's npm registry accepts only owner-scoped names, so `disktop@1.0.0` is mirrored
there as `@dijo-404/disktop@1.0.0` by
[`mirror-github-packages.yml`](https://github.com/Dijo-404/disktop/blob/e67dc90c4206f15639092b1a33bd2deeaa15f925/.github/workflows/mirror-github-packages.yml). The
mirror is neither a rebuild nor a new release. The workflow downloads the published
tarball, requires the audited SHA-256 above and the registry's SHA-512, and changes
only the `name` line of its `package.json`.
[`scripts/mirror-github-package.mjs`](https://github.com/Dijo-404/disktop/blob/e67dc90c4206f15639092b1a33bd2deeaa15f925/scripts/mirror-github-package.mjs) refuses the
result unless every other entry keeps its bytes and mode. The workflow then installs
that file into a clean prefix and scans with its packaged helper. Only after these
checks does the protected `npm-publish` job attest the file and publish it with the
repository's `GITHUB_TOKEN`. The unchanged `repository` field links the package to
this repository. A GitHub artifact attestation binds the mirror's digest to the
publishing run, and npm signed its own provenance statement while publishing.

| Evidence | Recorded result |
| --- | --- |
| Mirror publication | [Run 42503754817](https://github.com/Dijo-404/disktop/actions/runs/42503754817), dispatched from `main` at merge commit [`e67dc90`](https://github.com/Dijo-404/disktop/commit/e67dc90c4206f15639092b1a33bd2deeaa15f925). `prepare` passed, Dijo-404 approved the `npm-publish` deployment, and [`@dijo-404/disktop@1.0.0`](https://github.com/Dijo-404/disktop/pkgs/npm/disktop) was published to `https://npm.pkg.github.com/` at 2026-11-08 17:13 UTC. Both jobs passed. |
| Mirror artifact | `dijo-404-disktop-1.0.0.tgz`, SHA-256 `1b23622bb611692677ce6d3d22c31bdc0b2dd3cc5dfd717dd6273cecf4ecb302`, integrity `sha512-0vOssSAgXCwbFpTf/7eRoaGM8fsfk4jLvEplxDY4mYSJK4ZDFDSXCjclYSxqWDoJDDE/LCzRS5tFc+FPiMenyg==`, 192 files. Apart from the `name` line of `package.json`, every entry has the bytes and mode of the npm tarball `a2deddd7…`; this was rechecked separately against the run's uploaded artifact. |
| Pre-publication consumer | The same file installed into a clean prefix and reported `1.0.0`. Its packaged helper passed its checksum check and completed a scan. |
| GitHub Packages consumer | The published package downloaded from GitHub Packages with the same SHA-256. A clean install resolved it from `npm.pkg.github.com` with matching integrity and reported `1.0.0`. |
| Artifact attestation | [Attestation 65087055](https://github.com/Dijo-404/disktop/attestations/65087055): SLSA v1 build provenance, Rekor entry `3758350985`, integrated 17:13:41 UTC. A separate `gh attestation verify` confirmed the subject digest, the signer `mirror-github-packages.yml@refs/heads/main`, source commit `e67dc90`, the `workflow_dispatch` trigger and run 42503754817 attempt 1. |
| npm provenance | `npm publish` signed a provenance statement from the job's OIDC identity: Rekor entry `3758351012`, integrated 17:13:43 UTC. Whether GitHub Packages serves it to `npm audit signatures` has not been checked. |
| Visibility and link | The [package page](https://github.com/Dijo-404/disktop/pkgs/npm/disktop) is visible without signing in and links this repository. Installing still requires a GitHub token with `read:packages`. |
| Open advisories at mirroring | RustSec published RUSTSEC-2026-0391, -0398, -0403 and -0410 (plus unsoundness warnings) against `zstd` 0.14.0, `zstd-safe` 8.0.0 and `zstd-sys` 2.1.0 on 2026-10-16, after `1.0.0` passed its advisory gate. The helper in both the npm package and the mirror is that `1.0.0` build. It creates one encoder or decoder per operation over files it wrote itself, and does not use the seekable, dictionary, training, `StableInBuffer` or WebAssembly paths the advisories name. The release owner approved mirroring the unchanged artifact on 2026-11-08; a fix needs a separately authorised maintenance release. npm's open advisories at that date affected development dependencies only. |

### Executed gates

| Gate | Result |
| --- | --- |
| `npm run check` | Typecheck/lint/build passed; 1,086 unit/contract, 128 integration, 13 recovery and 18 PTY tests passed. |
| Rust formatting, Clippy `-D warnings`, locked tests | Passed; 266 tests, no ignored tests. |
| `npm run bench` | Seven checks passed at 1,000,000 entries; unchanged memory and latency budgets, including the category-aggregation scaling regression. |
| Private filesystem faults | Full output, full journal, read-only source and cross-device moves passed without skips in an isolated container, with source bytes preserved on refusal. |
| Actual mount topology | Repeating bind mounts and another filesystem excluded; a non-overlapping mount of the root filesystem included. |
| `DISKTOP_TEST_SYSTEMD=1` timer gate | Actual user-manager runtime install, fixture alert execution and removal passed. |
| `DISKTOP_TEST_SSH=1` terminal gate | Three checks passed: actual rootless loopback SSH, ASCII/NO_COLOR 80×24 output, quit/SIGINT restoration including exact terminal attributes. |
| Real privileged package-cache cleanup | apt, DNF5 and pacman passed in disposable containers: reviewed plan, exact-command sudo, native started/finished journal, live verification, irreversible-undo refusal; sentinel data and package databases preserved. Wrapper SIGINT/SIGTERM/SIGHUP cleanup and cleanup-error regressions passed. |
| Four-target production native build | x64/ARM64, GNU/musl built; executable bits, ELF targets, glibc 2.28 floor and all four SHA-256 checks passed. |
| Exact packed artifact, installed into clean homes/prefixes | Ten checks passed on Node 26.10 glibc, Node 24.21 glibc and Node 24.21 musl; global CLI and npm exec, help/version, JSON, devices, scans and tamper refusal worked. |
| Dependency advisories | npm: zero vulnerabilities; RustSec: zero vulnerabilities and warnings across the locked native dependency tree. |
| Workflow/static hygiene | actionlint, changed-script syntax and whitespace checks passed; no unfinished TODO/FIXME, credentials or debug artifacts found. |

The executed engineering gates above describe the reviewed `v1.0.0` source.
Postrelease documentation and verification tooling must pass their applicable CI
checks separately; they do not change the source or artifact already published.

The ordinary integration suite explicitly skips absent apt/dnf on the Arch test host,
second-filesystem cases and opt-in timer/namespace/disposable-manager gates. Their available environments
are exercised separately; the mandatory container fault gate refuses skips. The
ordinary PTY suite skips the opt-in SSH test, whose real enabled run is recorded above.
Host inventory identified both connected NVMe SSDs and every partition/logical volume,
including firmware/reserved/swap entries; an inaccessible Docker mount correctly
produced an incomplete result instead of zero usage.

The tarball contains only 192 allowed files: compiled runtime JavaScript, four verified
helpers and their checksum list, public CLI schemas, README, changelog, license,
complete third-party license notices and npm metadata. It is approximately 7.4 MiB
compressed and 16.4 MiB unpacked. It has no
installation hook, compilation requirement, source, tests, user data or development
dependencies. [Package tests](../tests/package/package.test.mjs) inspect its contents,
permissions and checksums, and run what is installed from it.

### Changed contracts and regression ownership

| Owning boundary | Contract/acceptance effect | Fixtures and tests |
| --- | --- | --- |
| Domain/inventory, CLI and reports | Additive `volumes` in device/report JSON, lossless sizes and every physical backing drive; no automatic mounting or unlocking. | CLI schemas/examples, mixed/multiple-drive/RAID fixtures; inventory, lsblk, report and CLI contract tests. |
| Native traversal/actions/journal | Bounded directory/inode/duplicate scratch storage; unchanged mutation authority, stronger metadata/restore/journal checks and cancellation. Duplicate output cap documented in native schema. | Rust sandbox tests, native/scan/actions integrations, crash recovery, filesystem fault and resource gates. |
| Application/ports/adapters/storage | Optional internal abort signals, live task readings, truthful permission/measurement/entry-limit failures, immutable plan and report publication. Public error envelopes remain v1. | Discovery, ZFS denial/failure/malformed readings and snapshot-query cancellation, overflowing AppImage/multi-repository package-cache directories, real apt/DNF5/pacman apply/journal/verification, manager/query cancellation, unreadable/invalid-byte/sparse fixtures, plan/report/locator/timer regressions. |
| TUI | Same application services and reviewed confirmations; Mocha truecolor and reduced-color/no-color/ASCII modes, bounded pending tasks and no stale updates. | 40×10 through 220×60 screen tests, PTY/tmux/SSH, session and long-running memory regressions. |
| Packaging/workflows | Fixed four-helper names and allowlist, advisory gates, mandatory real filesystem faults and binding release-build performance checks. | Release contracts, helper lifecycle tests, packed clean-consumer execution and CI matrix. |

Reports and plans refuse filesystems that cannot provide their no-replace atomic
publication primitive. This preserves the refusal policy; reports can still go to
stdout or to a supported output filesystem. Filesystem accounting cannot identify
exclusive Btrfs/reflink/compression extents, and Linux cannot make every metadata
comparison atomic with a following syscall. Those existing boundaries, their
conservative checks and uncertain journal outcomes are explained in
[safety](safety.md) and the [threat model](threat-model.md).
