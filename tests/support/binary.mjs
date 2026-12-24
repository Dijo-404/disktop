import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { compileBundle } from "./schemas.mjs";

const profile = process.env.DISKTOP_REQUIRE_RELEASE_BENCHMARK === "1" ? "release" : "debug";
export const BINARY = resolve(process.env.DISKTOP_BIN ?? `target/${profile}/disktop`);

const created = [];
function discard(path) {
  try {
    rmSync(path, { recursive: true, force: true });
  } catch (error) {
    if (error.code !== "EACCES") throw error;
    spawnSync("chmod", ["-R", "u+rwX", "--", path]);
    rmSync(path, { recursive: true, force: true });
  }
}
process.on("exit", () => {
  for (const path of created) discard(path);
});

export function temporaryDirectory(label = "home", parent = tmpdir()) {
  const path = mkdtempSync(join(parent, `disktop-${label}-`));
  created.push(path);
  return path;
}

export function isolated(home, extra = {}) {
  return {
    ...process.env,
    NO_COLOR: "1",
    HOME: home,
    XDG_CONFIG_HOME: join(home, "config"),
    XDG_DATA_HOME: join(home, "data"),
    XDG_CACHE_HOME: join(home, "cache"),
    XDG_STATE_HOME: join(home, "state"),
    ...extra,
  };
}

export function configure(home, text) {
  mkdirSync(join(home, "config", "disktop"), { recursive: true });
  writeFileSync(join(home, "config", "disktop", "config.toml"), text);
}

export function terminalHome() {
  const home = temporaryDirectory("terminal");
  configure(home, '[scan]\nadministrator = "never"\n');
  return home;
}

export function disktop(home, args, options = {}) {
  const result = spawnSync(BINARY, args, {
    encoding: "utf8", maxBuffer: 64 * 1024 * 1024, stdio: ["ignore", "pipe", "pipe"], env: isolated(home), ...options,
  });
  assert.equal(result.error, undefined, result.error?.message);
  return result;
}

let validators;
export function envelope(result, schema) {
  assert.notEqual(result.stdout.trim(), "", `no stdout; stderr was: ${result.stderr}`);
  return validated(JSON.parse(result.stdout), schema);
}

export function validated(document, schema) {
  validators ??= compileBundle("schemas/cli/v1");
  const validate = validators.get(schema);
  assert.ok(validate, `${schema} has no schema`);
  assert.ok(validate(document), `${schema}: ${JSON.stringify(validate.errors)}`);
  return document;
}

export const encode = (path) => Buffer.from(path).toString("base64");

export const request = (operation, requestId, operationArguments = {}) =>
  ({ protocolVersion: 1, requestId, operation, arguments: operationArguments });

const memory = (pid, field) => Number(new RegExp(`${field}:\\s*(\\d+) kB`).exec(readFileSync(`/proc/${pid}/status`, "utf8"))[1]) * 1024;
export const resident = (pid) => memory(pid, "VmRSS");
export function highWater(pid) {
  try {
    return memory(pid, "VmHWM");
  } catch {
    return undefined;
  }
}

export function engine(patience = 30_000) {
  const child = spawn(BINARY, ["__engine"], { stdio: ["pipe", "pipe", "pipe"] });
  const waiting = new Map();
  const events = [];
  const closed = new Promise((done, fail) => {
    child.on("error", fail);
    child.on("close", (code, signal) => {
      for (const { fail: reject, limit } of waiting.values()) {
        clearTimeout(limit);
        reject(new Error(`the engine ended: ${code ?? signal} ${stderr}`));
      }
      done({ code, signal, stderr });
    });
  });
  let buffer = "";
  let stderr = "";
  let next = 0;
  child.stdin.on("error", () => {});
  child.stderr.setEncoding("utf8").on("data", (chunk) => { stderr += chunk; });
  child.stdout.setEncoding("utf8").on("data", (chunk) => {
    const lines = (buffer + chunk).split("\n");
    buffer = lines.pop();
    for (const line of lines) {
      const event = JSON.parse(line);
      events.push(event);
      const entry = waiting.get(event.requestId);
      entry?.onEvent?.(event);
      if (event.event === "complete" || event.event === "error") {
        waiting.delete(event.requestId);
        clearTimeout(entry?.limit);
        entry?.done(event);
      }
    }
  });
  return {
    child,
    pid: child.pid,
    events,
    closed,
    send(message) {
      child.stdin.write(typeof message === "string" ? message : `${JSON.stringify(message)}\n`);
    },
    request(operation, operationArguments = {}, onEvent = undefined) {
      next += 1;
      const requestId = `${operation}-${next}`;
      return new Promise((done, fail) => {
        const limit = setTimeout(() => child.kill("SIGKILL"), patience);
        waiting.set(requestId, { done, fail, onEvent, limit });
        this.send(request(operation, requestId, operationArguments));
      });
    },
    async complete(operation, operationArguments) {
      const event = await this.request(operation, operationArguments);
      assert.equal(event.event, "complete", JSON.stringify(event.error));
      return event.result;
    },
    close() {
      child.stdin.end();
      return closed;
    },
  };
}
