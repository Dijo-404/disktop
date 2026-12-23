import assert from "node:assert/strict";
import { test } from "node:test";
import { fullScreen, haveScript, TABS } from "../support/terminal.mjs";

test("the TUI opens on a terminal, lists the disks, quits on q, and hands the terminal back", async (context) => {
  if (!haveScript(context)) return;
  await fullScreen({}, async (terminal) => {
    await terminal.shows(/\/.*\d%|\d.*(free|GiB|MiB)/);
    terminal.type("q");
  });
});

test("Ctrl+C after the TUI has the keyboard restores the terminal and reports 130", async (context) => {
  if (!haveScript(context)) return;
  await fullScreen({}, (terminal) => terminal.type("\u0003"), [130]);
});

for (const [signal, status] of [["SIGTERM", 143], ["SIGHUP", 129]]) {
  test(`${signal} from outside restores the terminal and then takes its course`, async (context) => {
    if (!haveScript(context)) return;
    await fullScreen({}, (terminal) => process.kill(terminal.pid, signal), [status]);
  });
}

test("? opens help, Escape closes it, and a vim key before it does no harm", async (context) => {
  if (!haveScript(context)) return;
  await fullScreen({}, async (terminal) => {
    terminal.type("j");
    terminal.type("?");
    const help = await terminal.shows(/quit/i);
    terminal.type("\u001b");
    await terminal.changes(help);
    terminal.type("q");
  });
});

test("every tab draws inside a real terminal and the keyboard reaches each one", async (context) => {
  if (!haveScript(context)) return;
  await fullScreen({}, async (terminal) => {
    let before = await terminal.shows(TABS);
    for (const [key, expected] of [["2", /Nothing (has been )?scanned/], ["3", TABS], ["4", TABS], ["5", TABS], ["6", /^(?![^]*scanned)[^]*(No|Nothing)[^\n]* yet/]]) {
      terminal.type(key);
      await terminal.changes(before);
      before = await terminal.shows(expected);
    }
    terminal.type("q");
  });
});

test("a mouse click on a tab switches to it, and mouse reporting is switched off on the way out", async (context) => {
  if (!haveScript(context)) return;
  const terminal = await fullScreen({}, async (open) => {
    const lines = (await open.shows(TABS)).split("\n");
    const row = lines.findIndex((line) => /Explore.*History/.test(line));
    const at = `${[...lines[row].slice(0, lines[row].indexOf("Explore"))].length + 3};${row + 1}`;
    open.type(`\u001b[<0;${at}M\u001b[<0;${at}m`);
    await open.shows(/Nothing (has been )?scanned/);
    open.type("q");
  });
  assert.match(terminal.raw, /\u001b\[\?1006h/, "SGR mouse reporting was requested");
  assert.match(terminal.raw, /\u001b\[\?1000l/, "and turned off again on exit");
});
