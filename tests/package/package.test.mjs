import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { after, before, test } from "node:test";
import { inspectElf, targetMismatches } from "../../scripts/elf.mjs";
import { engineHello } from "../../scripts/engine-hello.mjs";
import { RELEASE_TARGETS, binaryName, hostTarget } from "../../scripts/release-targets.mjs";
import { readTarball } from "../../scripts/tarball.mjs";
import { compileBundle } from "../support/schemas.mjs";

const ROOT = fileURLToPath(new URL("../../", import.meta.url));
const MANIFEST = JSON.parse(readFileSync(join(ROOT, "package.json"), "utf8"));
const REQUIRE_ALL_TARGETS = process.env.DISKTOP_PACKAGE_REQUIRE_ALL_TARGETS === "1";
const GIVEN_TARBALL = process.env.DISKTOP_PACKAGE_TARBALL;
const MINUTES = 60_000;
const UNPACKED_CEILING_BYTES = 64 * 1024 * 1024;

const state = {};

function isolatedEnvironment(work) {
  const home = join(work, "home");
  const environment = {
    PATH: [join(work, "prefix", "bin"), dirname(process.execPath), "/usr/local/bin", "/usr/bin", "/bin"].join(":"),
    HOME: home,
    XDG_CONFIG_HOME: join(home, "config"),
    XDG_DATA_HOME: join(home, "data"),
    XDG_CACHE_HOME: join(home, "cache"),
    XDG_STATE_HOME: join(home, "state"),
    TMPDIR: join(work, "tmp"),
    LANG: "C.UTF-8",
    NO_COLOR: "1",
    npm_config_cache: join(work, "npm-cache"),
    npm_config_userconfig: join(work, "npmrc"),
    npm_config_globalconfig: join(work, "npmrc-global"),
    npm_config_update_notifier: "false",
    npm_config_fund: "false",
    npm_config_audit: "false",
    npm_config_loglevel: "warn",
  };
  for (const name of ["HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY", "https_proxy", "http_proxy", "no_proxy"]) {
    if (process.env[name] !== undefined) {
      environment[name] = process.env[name];
    }
  }
  return environment;
}

function run(command, args, { cwd = state.work, timeout = 5 * MINUTES } = {}) {
  const result = spawnSync(command, args, { cwd, env: state.environment, encoding: "utf8", timeout, shell: false });
  assert.equal(result.error, undefined, `${command} ${args.join(" ")}: ${result.error?.message}`);
  return result;
}

function sha256(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

function parseChecksums(text) {
  assert.match(text, /^(?:[0-9a-f]{64}  disktop-linux-(?:x64|arm64)-(?:gnu|musl)\n)+$/, "SHA256SUMS is not a well-formed checksum list");
  const lines = text.trimEnd().split("\n");
  const recorded = new Map(lines.map((line) => [line.slice(66), line.slice(0, 64)]));
  assert.equal(recorded.size, lines.length, "SHA256SUMS names a file twice");
  return recorded;
}

function expectedFiles(vendorNames) {
  const expected = new Set(["package.json", "README.md", "LICENSE", "THIRD_PARTY_NOTICES", "CHANGELOG.md", "bin/disktop", "schemas/cli/v1/README.md", "vendor/bin/SHA256SUMS"]);
  for (const name of readdirSync(join(ROOT, "schemas", "cli", "v1")).filter((file) => file.endsWith(".json"))) {
    expected.add(`schemas/cli/v1/${name}`);
  }
  for (const name of vendorNames) {
    expected.add(`vendor/bin/${name}`);
  }
  return expected;
}

before(async () => {
  state.work = await mkdtemp(join(tmpdir(), "disktop-package-"));
  state.environment = isolatedEnvironment(state.work);
  for (const directory of ["home", "tmp", "pack", "extract", "exec", "sandbox"]) {
    await mkdir(join(state.work, directory), { recursive: true });
  }
  await writeFile(join(state.work, "npmrc"), "");
  await writeFile(join(state.work, "npmrc-global"), "");

  if (GIVEN_TARBALL !== undefined) {
    state.tarball = GIVEN_TARBALL;
  } else {
    const vendor = join(ROOT, "vendor", "bin");
    assert.ok(
      existsSync(join(vendor, "SHA256SUMS")),
      "vendor/bin has no SHA256SUMS; build the executable to pack first: node scripts/build-release.mjs --target host",
    );
    const packed = run("npm", ["pack", "--ignore-scripts", "--pack-destination", join(state.work, "pack")], { cwd: ROOT });
    assert.equal(packed.status, 0, packed.stderr);
    state.tarball = join(state.work, "pack", `${MANIFEST.name}-${MANIFEST.version}.tgz`);
  }
  assert.ok(existsSync(state.tarball), `no tarball at ${state.tarball}`);
  state.tarballDigest = sha256(readFileSync(state.tarball));
  state.entries = readTarball(state.tarball);

  const extracted = run("tar", ["-xzf", state.tarball, "-C", join(state.work, "extract")]);
  assert.equal(extracted.status, 0, extracted.stderr);
  state.extracted = join(state.work, "extract", "package");
  state.hostBinary = binaryName(hostTarget());
});

after(async () => {
  if (state.tarball !== undefined && state.tarballDigest !== undefined) {
    assert.equal(sha256(readFileSync(state.tarball)), state.tarballDigest, "the tarball changed while it was being tested");
  }
  if (state.work !== undefined && process.env.DISKTOP_PACKAGE_KEEP !== "1") {
    await rm(state.work, { recursive: true, force: true });
  }
});

test("the tarball holds exactly the files a user needs, and nothing else", (context) => {
  const files = new Map();
  for (const entry of state.entries) {
    assert.ok(entry.name.startsWith("package/"), `entry outside package/: ${entry.name}`);
    assert.ok(["0", "5"].includes(entry.type), `${entry.name} is tar type ${entry.type}, not a regular file or directory`);
    if (entry.type === "0") {
      files.set(entry.name.slice("package/".length), entry);
    }
  }

  const sums = files.get("vendor/bin/SHA256SUMS");
  assert.ok(sums, "the package has no vendor/bin/SHA256SUMS");
  const recorded = parseChecksums(sums.data.toString("utf8"));
  const vendorNames = [...recorded.keys()];
  if (REQUIRE_ALL_TARGETS) {
    assert.deepEqual(vendorNames.sort(), RELEASE_TARGETS.map(binaryName).sort(), "a release packages all four executables");
  }
  assert.ok(recorded.has(state.hostBinary), `the package has no ${state.hostBinary}; build it with: node scripts/build-release.mjs --target host`);

  const forbidden = [
    /^(src|crates|tests|native|dist|docs|scripts|\.github|\.claude|coverage)\//,
    /(^|\/)(\.env[^/]*|\.npmrc|\.git|node_modules|target|fixtures)(\/|$)/,
    /\.(m?js|map|ts|rs|toml|tgz|sqlite|db|log)$/,
  ];
  for (const name of files.keys()) {
    for (const pattern of forbidden) {
      assert.doesNotMatch(name, pattern, `${name} must never ship`);
    }
  }

  const expected = expectedFiles(vendorNames);
  const unexpected = [...files.keys()].filter((name) => !expected.has(name)).sort();
  const missing = [...expected].filter((name) => !files.has(name)).sort();
  assert.deepEqual(unexpected, [], "files in the package that the allowlist does not name; review before adding them");
  assert.deepEqual(missing, [], "files the package must carry");

  for (const [name, entry] of files) {
    const executable = name === "bin/disktop" || recorded.has(name.replace("vendor/bin/", ""));
    assert.equal(entry.mode, executable ? 0o755 : 0o644, `${name} has mode ${entry.mode.toString(8)}`);
  }

  const unpacked = [...files.values()].reduce((total, entry) => total + entry.size, 0);
  assert.ok(unpacked < UNPACKED_CEILING_BYTES, `the package unpacks to ${unpacked} bytes`);
  context.diagnostic(`${state.tarball}: ${readFileSync(state.tarball).length} bytes packed, ${unpacked} unpacked, ${files.size} files, sha256 ${state.tarballDigest}`);
  for (const name of [...files.keys()].sort()) {
    context.diagnostic(`  ${files.get(name).mode.toString(8)} ${String(files.get(name).size).padStart(9)} ${name}`);
  }
});

test("the packaged manifest is the public CLI with no install-time code and no runtime dependency", () => {
  const manifest = JSON.parse(readFileSync(join(state.extracted, "package.json"), "utf8"));
  assert.equal(manifest.name, "disktop");
  assert.equal(manifest.version, MANIFEST.version);
  assert.equal(manifest.private, false);
  assert.deepEqual(manifest.bin, { disktop: "./bin/disktop" });
  assert.deepEqual(manifest.os, ["linux"]);
  assert.equal(manifest.cpu, undefined, "another architecture gets the launcher's own refusal");
  assert.equal(manifest.main, undefined);
  assert.equal(manifest.types, undefined);
  for (const hook of ["preinstall", "install", "postinstall", "prepare"]) {
    assert.equal(manifest.scripts?.[hook], undefined, `${hook} would run code at install time`);
  }
  assert.equal(manifest.dependencies, undefined);
  assert.equal(manifest.engines, undefined);
});

test("the packed executables carry the complete reviewed native third-party notices", () => {
  assert.equal(
    readFileSync(join(state.extracted, "THIRD_PARTY_NOTICES"), "utf8"),
    readFileSync(join(ROOT, "THIRD_PARTY_NOTICES"), "utf8"),
    "the tarball must retain every full licence text and attribution from its reviewed source tree",
  );
});

test("every packaged executable matches SHA256SUMS and is the binary its name says", (context) => {
  const sums = readFileSync(join(state.extracted, "vendor", "bin", "SHA256SUMS"), "utf8");
  const recorded = parseChecksums(sums);
  for (const [name, digest] of recorded) {
    const bytes = readFileSync(join(state.extracted, "vendor", "bin", name));
    assert.equal(sha256(bytes), digest, `${name} does not match SHA256SUMS`);
    assert.ok(!bytes.includes("DISKTOP_TEST_SUDO"), `${name} would let the environment replace sudo`);
    const target = RELEASE_TARGETS.find((candidate) => binaryName(candidate) === name);
    const facts = inspectElf(bytes);
    assert.deepEqual(targetMismatches(facts, target), [], name);
    context.diagnostic(`${name}: ${bytes.length} bytes, ${facts.glibc === null ? "static" : `GLIBC_${facts.glibc}`}`);
  }

  const gnu = spawnSync("sha256sum", ["--version"], { encoding: "utf8" }).status === 0;
  const checked = run("sha256sum", gnu ? ["--check", "--strict", "SHA256SUMS"] : ["-c", "SHA256SUMS"], { cwd: join(state.extracted, "vendor", "bin") });
  assert.equal(checked.status, 0, checked.stdout + checked.stderr);
});

test("the tarball installs globally into a clean prefix with no install scripts", () => {
  const installed = run("npm", ["install", "--global", "--prefix", join(state.work, "prefix"), "--ignore-scripts", state.tarball]);
  assert.equal(installed.status, 0, installed.stderr);
  state.packageRoot = join(state.work, "prefix", "lib", "node_modules", "disktop");
  state.bin = join(state.work, "prefix", "bin", "disktop");
  assert.ok(existsSync(state.bin), "npm did not link the disktop executable");
  state.validators = compileBundle(join(state.packageRoot, "schemas", "cli", "v1"));
});

function disktop(args, options) {
  return run(state.bin, args, { cwd: join(state.work, "home"), ...options });
}

function envelope(result, schema) {
  assert.notEqual(result.stdout.trim(), "", `no stdout; stderr: ${result.stderr}`);
  const document = JSON.parse(result.stdout);
  const validate = state.validators.get(schema);
  assert.ok(validate(document), `${schema}: ${JSON.stringify(validate.errors)}`);
  assert.equal(document.exitCode, result.status);
  return document;
}

test("the installed disktop answers --help, --version, --json, and devices --json", () => {
  const help = disktop(["--help"]);
  assert.equal(help.status, 0, help.stderr);
  assert.match(help.stdout, /disktop/);
  assert.match(help.stdout, /scan/);

  const version = disktop(["--version"]);
  assert.equal(version.status, 0, version.stderr);
  assert.equal(version.stdout.trim(), MANIFEST.version);

  const dashboard = envelope(disktop(["--json"]), "dashboard");
  assert.ok([0, 3].includes(dashboard.exitCode), `dashboard exited ${dashboard.exitCode}`);
  const devices = envelope(disktop(["devices", "--json"]), "devices");
  assert.ok([0, 3].includes(devices.exitCode), `devices exited ${devices.exitCode}`);
});

test("the installed launcher runs the packaged executable for this machine, and it scans", async (context) => {
  const hello = await engineHello(state.bin, ["__engine"]);
  assert.equal(hello.helperVersion, MANIFEST.version, "the engine reports the package version");
  assert.match(hello.buildChecksum ?? "", /^[0-9a-f]{64}$/, "a release build reports the build checksum it was given");
  const direct = await engineHello(join(state.packageRoot, "vendor", "bin", state.hostBinary), ["__engine"]);
  assert.equal(hello.buildChecksum, direct.buildChecksum, "the launcher started this machine's own executable");
  context.diagnostic(`${state.hostBinary}: ${hello.helperVersion}, build ${hello.buildChecksum}, openat2 ${JSON.stringify(hello.kernelCapabilities.openat2)}`);

  const sandbox = join(state.work, "sandbox");
  await mkdir(join(sandbox, "nested"), { recursive: true });
  await writeFile(join(sandbox, "a.txt"), "a".repeat(4096));
  await writeFile(join(sandbox, "nested", "b.bin"), Buffer.alloc(65536, 1));
  const scan = envelope(disktop(["scan", sandbox, "--json"]), "scan");
  assert.equal(scan.status, "complete", JSON.stringify(scan.warnings ?? scan.error));
  assert.equal(scan.data.capability.status, "available");
  assert.ok(BigInt(scan.data.totals.apparentBytes) >= 69632n, JSON.stringify(scan.data.totals));
});

test("the package exposes package.json and the CLI schemas, and no library surface", () => {
  const require = createRequire(join(state.work, "prefix", "lib", "node_modules", "probe.cjs"));
  assert.equal(require.resolve("disktop/package.json"), join(state.packageRoot, "package.json"));
  assert.equal(require.resolve("disktop/schemas/cli/v1/envelope.json"), join(state.packageRoot, "schemas", "cli", "v1", "envelope.json"));
  for (const specifier of ["disktop", "disktop/bin/disktop", "disktop/vendor/bin/SHA256SUMS"]) {
    assert.throws(() => require.resolve(specifier), { code: "ERR_PACKAGE_PATH_NOT_EXPORTED" }, specifier);
  }
});

test("npm exec runs the same tarball", () => {
  const exec = (args) => run("npm", ["exec", "--yes", "--package", state.tarball, "--", "disktop", ...args], { cwd: join(state.work, "exec") });
  const version = exec(["--version"]);
  assert.equal(version.status, 0, version.stderr);
  assert.equal(version.stdout.trim(), MANIFEST.version);
  const scan = envelope(exec(["scan", join(state.work, "sandbox"), "--json"]), "scan");
  assert.equal(scan.status, "complete", JSON.stringify(scan.error ?? scan.warnings));
});
