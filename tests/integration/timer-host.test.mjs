import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { BINARY, disktop, envelope, isolated, temporaryDirectory } from "../support/binary.mjs";

const SERVICE = "disktop-alerts.service";
const TIMER = "disktop-alerts.timer";
const systemctl = (...args) => spawnSync("systemctl", ["--user", ...args], { encoding: "utf8", timeout: 15_000 });

test("a real user timer installs, would run only the alert command, and uninstalls", {
  skip: process.env.DISKTOP_TEST_SYSTEMD !== "1" && "set DISKTOP_TEST_SYSTEMD=1 on a host with a systemd user instance",
}, (t) => {
  const runtime = process.env.XDG_RUNTIME_DIR;
  assert.ok(runtime?.startsWith("/"), "XDG_RUNTIME_DIR must name this user's runtime directory");
  for (const name of [SERVICE, TIMER]) {
    if (systemctl("show", name, "--property=LoadState", "--value").stdout.trim() !== "not-found") {
      t.skip(`${name} already exists; the host's configured timer is left alone`);
      return;
    }
  }
  const home = temporaryDirectory();
  const run = (action) => envelope(disktop(home, ["timer", action, "--json"], { env: isolated(home, { XDG_CONFIG_HOME: runtime }) }), "timer");
  t.after(() => run("uninstall"));

  assert.equal(run("install").status, "complete");
  assert.equal(systemctl("is-active", TIMER).stdout.trim(), "active");
  const command = systemctl("show", SERVICE, "--property=ExecStart", "--value").stdout;
  assert.ok(command.includes(`argv[]=${BINARY} alerts check --notify ;`), command);
  assert.equal(run("uninstall").status, "complete");
  assert.notEqual(systemctl("is-active", TIMER).stdout.trim(), "active");
  return assert.rejects(readFile(join(runtime, "systemd", "user", TIMER)), { code: "ENOENT" });
});
