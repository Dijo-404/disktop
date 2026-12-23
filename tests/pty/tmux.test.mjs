import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { setTimeout as delay } from "node:timers/promises";
import { test } from "node:test";
import { terminalHome } from "../support/binary.mjs";
import { PROGRAM } from "../support/terminal.mjs";

const SERVER = `disktop-test-${process.pid}`;

function tmux(...args) {
  return spawnSync("tmux", ["-L", SERVER, "-f", "/dev/null", ...args], { encoding: "utf8" });
}

function haveTmux(context) {
  if (spawnSync("tmux", ["-V"], { encoding: "utf8" }).error?.code === "ENOENT") {
    context.skip("tmux is not installed");
    return false;
  }
  return true;
}

async function pane(expected) {
  const deadline = Date.now() + 10_000;
  let contents = "";
  do {
    const captured = tmux("capture-pane", "-p", "-t", "disktop");
    assert.equal(captured.status, 0, captured.stderr);
    contents = captured.stdout;
    if (expected.test(contents)) return contents;
    await delay(75);
  } while (Date.now() < deadline);
  assert.match(contents, expected, "the expected frame was not drawn before the deadline");
  return contents;
}

test("the TUI draws, redraws on resize, and hands the pane back inside tmux", async (context) => {
  if (!haveTmux(context)) {
    return;
  }
  const home = terminalHome();
  const environment = [
    `HOME=${home}`,
    `XDG_CONFIG_HOME=${home}/config`,
    `XDG_DATA_HOME=${home}/data`,
    `XDG_STATE_HOME=${home}/state`,
    `XDG_CACHE_HOME=${home}/cache`,
    "LANG=C.UTF-8",
    "TERM=tmux-256color",
  ].join(" ");
  try {
    const started = tmux(
      "new-session", "-d", "-s", "disktop", "-x", "80", "-y", "24",
      `env ${environment} ${PROGRAM}; echo "exited with $?"; sleep 30`,
    );
    assert.equal(started.status, 0, started.stderr);

    const first = await pane(/Disktop[^]*Disks[^]*free/i);
    for (const line of first.split("\n")) {
      assert.ok([...line].length <= 80, `a row is wider than the pane: ${JSON.stringify(line)}`);
    }

    tmux("send-keys", "-t", "disktop", "2");
    await pane(/Nothing (has been )?scanned/);

    tmux("resize-window", "-t", "disktop", "-x", "60", "-y", "18");
    await pane(/Explore[^]*Nothing (has been )?scanned/);

    tmux("resize-window", "-t", "disktop", "-x", "30", "-y", "8");
    await pane(/at least/);

    tmux("resize-window", "-t", "disktop", "-x", "100", "-y", "30");
    tmux("send-keys", "-t", "disktop", "q");
    const after = await pane(/exited with [03]/);
    assert.match(after, /exited with [03]/, "q leaves with a documented status");
    assert.doesNotMatch(after, /Explore/, "the alternate screen is gone and the shell's screen is back");
  } finally {
    tmux("kill-server");
  }
});
