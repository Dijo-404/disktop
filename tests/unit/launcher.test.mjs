import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";
import { RELEASE_TARGETS, binaryName } from "../../scripts/release-targets.mjs";

const work = mkdtempSync(join(tmpdir(), "disktop launcher "));
after(() => rmSync(work, { recursive: true, force: true }));

function script(path, body) {
  writeFileSync(path, `#!/bin/sh\n${body}\n`);
  chmodSync(path, 0o755);
}

const root = join(work, "lib", "disktop");
const launcher = join(root, "bin", "disktop");
const vendor = join(root, "vendor", "bin");
const tools = join(work, "tools");
for (const directory of [join(root, "bin"), vendor, tools, join(work, "bin")]) mkdirSync(directory, { recursive: true });
copyFileSync("bin/disktop", launcher);
chmodSync(launcher, 0o755);
for (const target of RELEASE_TARGETS) script(join(vendor, binaryName(target)), `printf '%s\\n' "$$" '${target.name}' "$#" "$@"; exit 7`);

function machine(uname, glibc) {
  script(join(tools, "uname"), `echo '${uname}'`);
  script(join(tools, "getconf"), glibc === undefined ? "exit 1" : `echo 'glibc ${glibc}'`);
  return { ...process.env, PATH: `${tools}:${process.env.PATH}` };
}

function chosen(uname, glibc) {
  const result = spawnSync(launcher, [], { encoding: "utf8", env: machine(uname, glibc) });
  assert.equal(result.stderr, "");
  return result.stdout.split("\n")[1];
}

test("the launcher picks the executable for the architecture, C library and glibc floor", () => {
  for (const [names, arch, rustArch] of [[["x86_64", "amd64"], "x64", "x86_64"], [["aarch64", "arm64"], "arm64", "aarch64"]]) {
    const { interpreter } = RELEASE_TARGETS.find((target) => target.name === `linux-${arch}-gnu`);
    assert.ok(RELEASE_TARGETS.some((target) => target.arch === arch && target.rustTarget.startsWith(rustArch)));
    const gnu = `linux-${arch}-${existsSync(interpreter) ? "gnu" : "musl"}`;
    for (const name of names) {
      for (const glibc of ["2.28", "2.39", "2.41.9000"]) assert.equal(chosen(name, glibc), gnu, `${name} glibc ${glibc}`);
      for (const glibc of ["2.17", "2.27", "unreadable", undefined]) assert.equal(chosen(name, glibc), `linux-${arch}-musl`, `${name} glibc ${glibc}`);
    }
  }
});

test("the launcher becomes the executable, through links, with arguments and status intact", async () => {
  symlinkSync("../lib/disktop/bin/disktop", join(work, "bin", "disktop"));
  symlinkSync(join(work, "bin", "disktop"), join(work, "bin", "again"));
  const args = ["scan", "a b", "", "*", "$HOME", "--json"];
  for (const command of [launcher, join(work, "bin", "disktop"), join(work, "bin", "again")]) {
    const child = spawn(command, args, { env: machine("x86_64"), cwd: "/" });
    let output = "";
    child.stdout.setEncoding("utf8").on("data", (chunk) => { output += chunk; });
    const status = await new Promise((resolve) => child.on("close", resolve));
    assert.equal(status, 7);
    assert.deepEqual(output.split("\n").slice(0, -1), [String(child.pid), "linux-x64-musl", String(args.length), ...args]);
  }
});

test("an unsupported architecture and a missing executable each say so and exit 2", () => {
  const refused = (uname, pattern) => {
    const result = spawnSync(launcher, ["--json"], { encoding: "utf8", env: machine(uname) });
    assert.equal(result.status, 2);
    assert.equal(result.stdout, "");
    assert.match(result.stderr, pattern);
    assert.equal(result.stderr.split("\n").length, 2);
  };
  refused("riscv64", /no executable for the riscv64 architecture/);
  chmodSync(join(vendor, "disktop-linux-x64-musl"), 0o644);
  refused("x86_64", /disktop-linux-x64-musl is missing or not executable/);
  rmSync(join(vendor, "disktop-linux-x64-musl"));
  refused("x86_64", /disktop-linux-x64-musl is missing or not executable/);
});
