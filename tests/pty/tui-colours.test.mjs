import assert from "node:assert/strict";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { terminalHome } from "../support/binary.mjs";
import { fullScreen, haveScript, openTerminal, TABS } from "../support/terminal.mjs";

function colours(raw) {
  return [...raw.matchAll(/\u001b\[([0-9;:]*)m/g)]
    .flatMap(([, parameters]) => parameters.replaceAll(":", ";").match(/[34]8;2;\d+;\d+;\d+|[34]8;5;\d+|\d+/g) ?? [])
    .filter((code) => /^(3[0-8]|4[0-8]|9\d|10[0-7])(;|$)/.test(code));
}

test("NO_COLOR is honoured inside the TUI: attributes, but never a colour", async (context) => {
  if (!haveScript(context)) return;
  const terminal = await fullScreen({ NO_COLOR: "1" }, (open) => open.type("q"));
  assert.deepEqual(colours(terminal.raw), []);
});

test("a truecolor terminal receives the Mocha palette over its own background", async (context) => {
  if (!haveScript(context)) return;
  const terminal = await fullScreen({ COLORTERM: "truecolor" }, (open) => open.type("q"));
  const used = colours(terminal.raw);
  assert.ok(used.includes("38;2;203;166;247"), "the accent is Mocha mauve");
  assert.ok(used.includes("38;2;205;214;244"), "text is the Mocha foreground");
  assert.equal(used.includes("48;2;30;30;46"), false, "the terminal's own background is left alone");
});

test("a terminal that says it is light gets the dark background, however late or silent it is", async (context) => {
  if (!haveScript(context)) return;
  for (const [wait, painted] of [[0, true], [600, false]]) {
    const home = terminalHome();
    const terminal = openTerminal(home, undefined, { COLORTERM: "truecolor" });
    try {
      while (!terminal.raw.includes("\u001b]11;?")) {
        assert.ok(!terminal.ended, "the terminal was never asked");
        await delay(2);
      }
      await delay(wait);
      terminal.type("\u001b]11;rgb:ffff/ffff/ffff\u001b\\\u001b[?62;22c");
      const shown = await terminal.shows(TABS);
      await delay(300);
      assert.match(terminal.screen.text(), TABS, shown);
      assert.doesNotMatch(terminal.raw, /Nothing (has been )?scanned/, "the reply was not taken as keys");
      assert.equal(colours(terminal.raw).includes("48;2;30;30;46"), painted, `after ${wait} ms`);
      terminal.type("q");
      assert.ok([0, 3].includes(await terminal.closed()));
    } finally {
      terminal.stop();
    }
  }
});

test("an ANSI terminal receives only its sixteen colours", async (context) => {
  if (!haveScript(context)) return;
  const terminal = await fullScreen({ TERM: "xterm", COLORTERM: "" }, (open) => open.type("q"));
  const used = colours(terminal.raw);
  assert.ok(used.length > 0);
  for (const code of used) assert.ok(!code.includes(";") || (/8;5;/.test(code) && Number(code.split(";")[2]) < 16), `unsupported colour ${code}`);
});

test("a non-UTF-8 locale draws ASCII only", async (context) => {
  if (!haveScript(context)) return;
  await fullScreen({ LANG: "C", LC_ALL: "C" }, async (terminal) => {
    assert.match(await terminal.shows(TABS), /^[\n -~]*$/);
    terminal.type("2");
    assert.match(await terminal.shows(/Nothing (has been )?scanned/), /^[\n -~]*$/);
    terminal.type("q");
  });
});
