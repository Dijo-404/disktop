import assert from "node:assert/strict";
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { BINARY, disktop, envelope, isolated, temporaryDirectory } from "../support/binary.mjs";
import { haveScript, openTerminal, TABS } from "../support/terminal.mjs";

const PASSWORD = "correct horse";
const PATIENCE = 60_000;
const options = { skip: !readFileSync(BINARY).includes("DISKTOP_TEST_SUDO") && "a release build has no stand-in for sudo" };

const read = () => delay(500);

function machine() {
  const home = temporaryDirectory("administrator");
  mkdirSync(join(home, ".cache", "pip"), { recursive: true });
  writeFileSync(join(home, ".cache", "pip", "wheel"), Buffer.alloc(65_536, 1));
  const sudo = join(home, "sudo");
  const ticket = join(home, "ticket");
  const log = join(home, "sudo.log");
  writeFileSync(sudo, `#!/bin/sh
printf '%s\\n' "$*" >> '${log}'
case "$*" in
  "-k") rm -f '${ticket}' ;;
  "-n -v") [ -e '${ticket}' ] || { echo 'sudo: a password is required' >&2; exit 1; } ;;
  "-k -n -v") echo 'sudo: a password is required' >&2; exit 1 ;;
  "-S -p "*" -v"|"-k -S -p "*" -v")
    IFS= read -r typed
    [ "$typed" = '${PASSWORD}' ] || { echo 'Sorry, try again.' >&2; echo 'sudo: 1 incorrect password attempt' >&2; exit 1; }
    [ "$1" = -k ] || : > '${ticket}' ;;
  "-n -- "*" __engine --reader "*) [ -e '${ticket}' ] || exit 1; exec "$3" __engine ;;
  *) exit 1 ;;
esac
`);
  chmodSync(sudo, 0o755);
  const environment = { DISKTOP_TEST_SUDO: sudo };
  return {
    home, environment,
    grant: () => writeFileSync(ticket, ""),
    granted: () => existsSync(ticket),
    calls: () => existsSync(log) ? readFileSync(log, "utf8") : "",
    run: (args, schema) => envelope(disktop(home, [...args, "--json"], { env: isolated(home, environment) }), schema),
  };
}

test("scan --sudo reads as administrator once sudo allows it, and says so in the scan and its snapshot", options, () => {
  const { home, grant, calls, run } = machine();
  const refused = run(["scan", home, "--sudo"], "scan");
  assert.equal(refused.error.code, "permission-denied");
  grant();
  assert.equal(run(["scan", home, "--sudo"], "scan").data.administrator, true);
  assert.match(calls(), new RegExp(`__engine --reader ${process.getuid()}:${process.getgid()}:`));
  assert.equal(run(["snapshots", "list"], "snapshots").data.snapshots[0].scope.administrator, true);
});

test("a run with no terminal, or with --no-sudo, never calls sudo", options, () => {
  const { home, calls, run } = machine();
  assert.notEqual(run(["scan", home], "scan").data.administrator, true);
  assert.notEqual(run(["scan", home, "--no-sudo"], "scan").data.administrator, true);
  assert.equal(calls(), "");
});

test("the popup takes the password for a scan, refuses a wrong one, and shows neither", options, async (context) => {
  if (!haveScript(context)) return;
  const { home, environment, granted, calls } = machine();
  const terminal = openTerminal(home, undefined, environment);
  try {
    await terminal.shows(TABS);
    terminal.type("2");
    await terminal.shows(/Nothing scanned yet/);
    terminal.type("h");
    await terminal.shows(/Administrator access/);
    await read();
    terminal.type("wrong\r");
    await terminal.shows(/Wrong password\. Try again/);
    terminal.type(`${PASSWORD}\r`);
    await terminal.shows(/^(?![^]*Administrator access)[^]*\.cache/);
    assert.equal(granted(), true);
    terminal.type("q");
    await terminal.closed();
    assert.equal(granted(), false, "the ticket this process made is given back");
    for (const secret of [PASSWORD, "wrong"]) assert.ok(!terminal.raw.includes(secret) && !calls().includes(secret));
  } finally {
    terminal.stop();
  }
});

test("moving something to Trash asks for the password again and does nothing without it", options, async (context) => {
  if (!haveScript(context)) return;
  const { home, environment, grant } = machine();
  const cache = join(home, ".cache", "pip");
  grant();
  const terminal = openTerminal(home, undefined, environment);
  try {
    await terminal.shows(TABS);
    terminal.type("3");
    let listed = await terminal.shows(/› □/, PATIENCE);
    for (let row = 0; row < 60 && !/› □.*pip/.test(listed); row += 1) {
      terminal.type("j");
      await terminal.changes(listed);
      listed = terminal.screen.text();
    }
    assert.match(listed, /› □.*pip/);
    terminal.type("c");
    await terminal.shows(/Move to Trash[^]*\.cache\/pip/, PATIENCE);
    await read();
    terminal.type("y");
    await terminal.shows(/Confirm with your password/);
    await read();
    assert.equal(existsSync(cache), true);
    terminal.type("wrong\r");
    await terminal.shows(/Wrong password\. Try again/);
    assert.equal(existsSync(cache), true);
    terminal.type(`${PASSWORD}\r`);
    await terminal.shows(/Moved to Trash/);
    assert.equal(existsSync(cache), false);
    assert.equal(existsSync(join(home, "data", "Trash", "files", "pip")), true);
  } finally {
    terminal.stop();
  }
});
