import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { temporaryDirectory, terminalHome } from "../support/binary.mjs";
import { haveScript, inTerminal, openTerminal, PROGRAM, quote, ENTERED } from "../support/terminal.mjs";

const ANSI = /\u001b\[[0-9;?]*[A-Za-z]/;

test("help renders and exits cleanly in an 80 by 24 PTY", (context) => {
  if (!haveScript(context)) return;
  const result = inTerminal(temporaryDirectory(), `${PROGRAM} --help`, { NO_COLOR: "1", TERM: "dumb" });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /Disktop: Linux terminal storage manager/);
  assert.doesNotMatch(result.stdout, ANSI);
});

test("--json on a terminal still writes only the envelope, with no escape sequences", (context) => {
  if (!haveScript(context)) return;
  const result = inTerminal(temporaryDirectory(), `${PROGRAM} --json`, { TERM: "xterm-256color" });
  assert.ok([0, 3].includes(result.status), `unexpected exit ${result.status}: ${result.stderr}`);
  assert.equal(JSON.parse(result.stdout.replace(/\r/g, "")).command, "dashboard");
  assert.doesNotMatch(result.stdout, ANSI);
});

for (const [name, command, environment] of [
  ["a piped stdin", `printf 'q' | ${PROGRAM}`, { TERM: "xterm-256color" }],
  ["a dumb terminal", PROGRAM, { TERM: "dumb" }],
]) {
  test(`${name} gets the text dashboard, not a full screen it cannot use`, (context) => {
    if (!haveScript(context)) return;
    const result = inTerminal(temporaryDirectory(), command, environment);
    assert.ok([0, 3].includes(result.status), result.stderr);
    assert.doesNotMatch(result.stdout, ENTERED);
    assert.match(result.stdout, /Mount\s+Type/);
  });
}

test("Ctrl+C typed at a terminal stops a scan through the engine, which survives to report it", async (context) => {
  if (!haveScript(context)) return;
  const home = terminalHome();
  const root = join(home, "scan");
  for (let index = 0; index < 64; index += 1) {
    mkdirSync(join(root, String(index)), { recursive: true });
    writeFileSync(join(root, String(index), "data"), Buffer.alloc(4096));
  }
  const terminal = openTerminal(home, `sh -c ${quote(`trap '' INT; (sleep 1.5; echo READY >&2) & trap - INT; exec ${PROGRAM} scan ${quote(root)} --throttle 1 --json`)}`);
  try {
    await terminal.shows(/READY/);
    terminal.type("\u0003");
    const status = await terminal.closed();
    const output = terminal.raw.replace(/\r/g, "");
    const document = JSON.parse(output.slice(output.indexOf("{")));
    assert.equal(status, 130, JSON.stringify(document.error ?? document.warnings));
    assert.equal(document.command, "scan");
    assert.equal(document.status, "incomplete");
    assert.ok(document.warnings.some((warning) => warning.code === "cancelled"), "the engine stopped the walk and said so");
  } finally {
    terminal.stop();
  }
});
