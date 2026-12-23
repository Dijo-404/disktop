import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { test } from "node:test";
import { disktop, resident, terminalHome } from "../support/binary.mjs";
import { haveScript, openTerminal, TABS } from "../support/terminal.mjs";

const MEBIBYTE = 1024 * 1024;

async function settled(terminal) {
  let last;
  do {
    last = terminal.raw.length;
    await delay(500);
  } while (terminal.raw.length !== last);
  return resident(terminal.pid);
}

test("moving through a long listing and holding refresh down retain no memory", { timeout: 90_000 }, async (context) => {
  if (!haveScript(context)) return;
  const home = terminalHome();
  const tree = join(home, "projects");
  mkdirSync(tree);
  for (let index = 0; index < 3000; index += 1) writeFileSync(join(tree, `日本語-🎉-${index}`), "x".repeat(index % 97));
  assert.equal(disktop(home, ["scan", home, "--json"]).status, 0);

  const terminal = openTerminal(home, undefined, { COLORTERM: "truecolor" });
  try {
    await terminal.shows(TABS);
    terminal.type("2");
    await terminal.shows(/projects/);
    const rounds = async (count) => {
      for (let round = 0; round < count; round += 1) {
        terminal.type("j".repeat(200));
        terminal.type("k".repeat(200));
        terminal.type("r".repeat(200));
        await delay(20);
      }
      return settled(terminal);
    };
    const before = await rounds(5);
    const after = await rounds(50);
    context.diagnostic(`resident set ${(before / MEBIBYTE).toFixed(1)} MiB, after 30,000 keys ${(after / MEBIBYTE).toFixed(1)} MiB`);
    assert.ok(after - before < 8 * MEBIBYTE, `30,000 keys retained ${after - before} bytes`);
    terminal.type("q");
    assert.ok([0, 3].includes(await terminal.closed()));
  } finally {
    terminal.stop();
  }
});
