import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { setTimeout as delay } from "node:timers/promises";
import { BINARY, isolated, terminalHome } from "./binary.mjs";

export const ENTERED = /\u001b\[\?1049h/;
const LEFT = /\u001b\[\?1049l/;
const CURSOR_SHOWN = /\u001b\[\?(25h|0c)/;

export const quote = (value) => `'${value.replaceAll("'", "'\\''")}'`;
export const PROGRAM = quote(BINARY);

export function haveScript(context) {
  if (spawnSync("script", ["--version"]).error?.code !== "ENOENT") return true;
  context.skip("util-linux script is not installed");
  return false;
}

const wide = (character) => /\p{Emoji_Presentation}|[\u1100-\u115f\u2e80-\ua4cf\uac00-\ud7a3\uf900-\ufaff\ufe30-\ufe6f\uff00-\uff60]/u.test(character);

export class Screen {
  constructor(columns = 80, rows = 24) {
    Object.assign(this, { columns, rows, row: 1, column: 1, pending: "", overflow: [] });
    this.clear();
  }

  clear() {
    this.cells = Array.from({ length: this.rows }, () => Array(this.columns).fill(" "));
  }

  write(chunk) {
    const text = this.pending + chunk;
    const partial = /\u001b(\[[0-9;:?<>=!]*|[()]?|\][^\u0007\u001b]*)$/.exec(text);
    this.pending = partial?.[0] ?? "";
    for (const [piece, , parameters, final] of text.slice(0, text.length - this.pending.length).matchAll(/\u001b(\[([0-9;:?<>=!]*)([@-~])|[()].|\][^\u0007\u001b]*(?:\u0007|\u001b\\)|[^[\]()])|[^]/gu)) {
      if (final !== undefined) this.control(final, parameters);
      else if (piece === "\n") this.row += 1;
      else if (piece === "\r") this.column = 1;
      else if (piece === "\b") this.column -= 1;
      else if (piece >= " " && !piece.startsWith("\u001b")) this.put(piece);
    }
  }

  control(final, parameters) {
    const [first, second] = parameters.split(";").map((value) => Number(value) || 0);
    const blank = (from, to) => { this.cells[this.row - 1]?.fill(" ", from, to); };
    if (final === "H" || final === "f") [this.row, this.column] = [first || 1, second || 1];
    else if (final === "G") this.column = first || 1;
    else if (final === "d") this.row = first || 1;
    else if (final === "A") this.row -= first || 1;
    else if (final === "B") this.row += first || 1;
    else if (final === "C") this.column += first || 1;
    else if (final === "D") this.column -= first || 1;
    else if (final === "K") blank(first === 0 ? this.column - 1 : 0, first === 1 ? this.column : this.columns);
    else if (final === "J" || (final === "h" && parameters === "?1049")) this.clear();
    if (final === "H" && (this.row > this.rows || this.column > this.columns)) this.overflow.push(`${this.row};${this.column}`);
  }

  put(character) {
    if (/^\p{M}$/u.test(character)) return;
    const width = wide(character) ? 2 : 1;
    const line = this.cells[this.row - 1];
    if (line === undefined || this.column + width - 1 > this.columns) this.overflow.push(`${this.row};${this.column} ${character}`);
    else {
      line[this.column - 1] = character;
      if (width === 2) line[this.column] = "";
    }
    this.column += width;
  }

  text() {
    return this.cells.map((line) => line.join("").trimEnd()).join("\n");
  }
}

export function inTerminal(home, command, environment = {}) {
  return spawnSync("script", ["-q", "-e", "-c", `stty rows 24 cols 80; ${command}`, "/dev/null"], {
    encoding: "utf8", timeout: 30_000, env: isolated(home, { NO_COLOR: "", LANG: "C.UTF-8", LC_ALL: "", ...environment }),
  });
}

export function openTerminal(home, command = PROGRAM, environment = {}) {
  const child = spawn("script", ["-q", "-e", "-c", `stty rows 24 cols 80; echo PID=$$; exec ${command}`, "/dev/null"], {
    env: isolated(home, { NO_COLOR: "", TERM: "xterm-256color", LANG: "C.UTF-8", LC_ALL: "", ...environment }),
  });
  const terminal = {
    raw: "",
    screen: new Screen(),
    get pid() { return Number(/PID=(\d+)/.exec(terminal.raw)[1]); },
    type: (keys) => child.stdin.write(keys),
    async shows(expected, patience = 10_000) {
      const deadline = Date.now() + patience;
      while (!expected.test(terminal.screen.text())) {
        assert.ok(Date.now() < deadline && !terminal.ended, `${expected} was never shown:\n${terminal.screen.text()}\n${terminal.ended ? "the program had ended" : ""}`);
        await delay(25);
      }
      return terminal.screen.text();
    },
    async changes(from) {
      for (const deadline = Date.now() + 10_000; terminal.screen.text() === from; await delay(25)) assert.ok(Date.now() < deadline, `nothing changed:\n${from}`);
      await delay(100);
    },
    async closed() {
      const limit = setTimeout(() => child.kill("SIGKILL"), 20_000);
      const status = await ended;
      clearTimeout(limit);
      return status;
    },
    stop: () => child.kill("SIGKILL"),
  };
  child.stdin.on("error", () => {});
  child.stdout.setEncoding("utf8").on("data", (chunk) => {
    terminal.raw += chunk;
    terminal.screen.write(chunk);
  });
  const ended = new Promise((done, fail) => {
    child.on("error", fail);
    child.on("close", (code) => { terminal.ended = true; done(code); });
  });
  return terminal;
}

export const TABS = /Disktop[^]*Disks.*Explore.*Clean.*History/;

export async function fullScreen(environment, use, expected = [0, 3]) {
  const terminal = openTerminal(terminalHome(), undefined, environment);
  try {
    await terminal.shows(TABS);
    await use(terminal);
    const status = await terminal.closed();
    assert.ok(expected.includes(status), `unexpected exit ${status}`);
    assert.match(terminal.raw, ENTERED, "the TUI uses the alternate screen");
    assert.match(terminal.raw, LEFT, "and leaves it on the way out");
    assert.match(terminal.raw, CURSOR_SHOWN, "with the cursor shown again");
    assert.deepEqual(terminal.screen.overflow, [], "nothing was drawn outside the terminal");
    return terminal;
  } finally {
    terminal.stop();
  }
}
