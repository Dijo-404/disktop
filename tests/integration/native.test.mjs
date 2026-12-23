import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { test } from "node:test";
import { BINARY, encode, engine, isolated, request, temporaryDirectory } from "../support/binary.mjs";
import { compileBundle } from "../support/schemas.mjs";

const schemas = compileBundle("schemas/native/v1");
const OPERATIONS = ["hello", "probe", "cancel", "scan", "query-index", "hash-candidates", "inspect", "trash", "erase", "empty-trash", "restore", "dedup-hardlink", "copy-move", "compress", "manager-begin", "manager-append", "manager-finish", "journal-reconcile"];

test("native hello reports only the implemented operations", async () => {
  const session = engine();
  const hello = await session.complete("hello");
  await session.close();
  assert.deepEqual(hello.supportedOperations, OPERATIONS);
  assert.equal(typeof hello.kernelCapabilities.openat2.available, "boolean");
});

test("an operation this build does not implement is refused without changing a file", async () => {
  const target = join(temporaryDirectory("native"), "keep-me.txt");
  await writeFile(target, "data stays here\n");
  const session = engine();
  const refused = await session.request("system-prune", { path: target });
  await session.close();
  assert.equal(refused.event, "error");
  assert.equal(refused.error.code, "unknown-operation");
  assert.equal(await readFile(target, "utf8"), "data stays here\n");
});

test("responses are matched to their own request, even when sent together", async () => {
  const session = engine();
  const [probe, refused, hello] = await Promise.all([
    session.request("probe"), session.request("system-prune", { path: "L3RtcA==" }), session.request("hello"),
  ]);
  await session.close();
  assert.deepEqual([probe.event, refused.event, hello.event], ["complete", "error", "complete"]);
  assert.equal(refused.error.code, "unknown-operation");
});

test("every line the engine writes validates against the v1 event schema", async () => {
  const session = engine();
  await session.complete("hello");
  session.send(request("cancel", "cancel-1", { cancelRequestId: "hello-1" }));
  session.send({ ...request("hello", "old-client"), protocolVersion: 2 });
  await session.close();

  assert.equal(session.events.length, 3);
  for (const event of session.events) {
    assert.ok(schemas.get("event")(event), `${JSON.stringify(event)}: ${JSON.stringify(schemas.get("event").errors)}`);
  }
  assert.equal(session.events[1].error.code, "unknown-request");
  assert.equal(session.events[2].error.code, "unsupported-protocol-version");
});

test("a request larger than one mebibyte is answered under its own ID", async () => {
  const session = engine(5_000);
  const paths = Array.from({ length: 1000 }, (_, index) => encode(`/nonexistent${`/${"x".repeat(200)}`.repeat(8)}/${index}`));
  const inspected = await session.complete("inspect", { paths });
  await session.close();
  assert.equal(inspected.paths.length, paths.length);
});

const isRunning = (pid) => {
  try {
    return !/^State:\s+Z/m.test(readFileSync(`/proc/${pid}/status`, "utf8"));
  } catch {
    return false;
  }
};
const groupOf = (pid) => Number(readFileSync(`/proc/${pid}/stat`, "utf8").split(") ")[1].split(" ")[2]);

test("the engine is in its own process group, and still ends when Disktop is killed outright", async () => {
  const home = temporaryDirectory();
  const root = join(home, "scan");
  for (let index = 0; index < 32; index += 1) {
    mkdirSync(join(root, String(index)), { recursive: true });
    writeFileSync(join(root, String(index), "data"), Buffer.alloc(4096));
  }
  const child = spawn(BINARY, ["scan", root, "--throttle", "1", "--json"], { env: isolated(home), stdio: "ignore" });
  const closed = new Promise((done) => child.on("close", done));
  try {
    let helper;
    const started = Date.now() + 15_000;
    while (helper === undefined) {
      assert.ok(Date.now() < started && isRunning(child.pid), "the scan never started its engine");
      const [pid] = readFileSync(`/proc/${child.pid}/task/${child.pid}/children`, "utf8").split(" ").filter(Boolean).map(Number);
      if (pid !== undefined && groupOf(pid) === pid) helper = pid;
      else await delay(20);
    }
    assert.notEqual(helper, groupOf(child.pid));
    child.kill("SIGKILL");
    await closed;
    const deadline = Date.now() + 15_000;
    while (isRunning(helper) && Date.now() < deadline) await delay(50);
    assert.equal(isRunning(helper), false, "the engine saw its input close and ended");
  } finally {
    child.kill("SIGKILL");
  }
});
