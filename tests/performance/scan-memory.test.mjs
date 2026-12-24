import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { test } from "node:test";
import { createLargeFixture } from "../fixtures/generate.mjs";
import { BINARY, disktop, encode, engine, highWater, isolated, temporaryDirectory } from "../support/binary.mjs";
import { LARGE, MEBIBYTE, OUTLASTS_PROGRESS_INTERVAL, PATIENCE, timingsAreBinding } from "../support/budget.mjs";

const SMALL = Math.max(2_000, Math.round(LARGE / 10));

function peakBytes(args, home) {
  return new Promise((resolve, reject) => {
    const child = spawn(BINARY, args, { env: isolated(home), stdio: ["ignore", "pipe", "inherit"] });
    let stdout = "";
    let peak = 0;
    child.stdout.setEncoding("utf8").on("data", (chunk) => { stdout += chunk; });
    const sample = setInterval(() => { peak = Math.max(peak, highWater(child.pid) ?? 0); }, 20);
    child.on("error", reject);
    child.on("close", () => {
      clearInterval(sample);
      resolve({ bytes: peak, stdout });
    });
  });
}

test(`the interface's memory does not grow with entry count (${SMALL} against ${LARGE} entries)`, { timeout: PATIENCE }, async (context) => {
  const small = await createLargeFixture({ entries: SMALL, fanOut: 512 });
  const large = await createLargeFixture({ entries: LARGE, fanOut: 512 });
  try {
    const home = temporaryDirectory("bench");
    const smallPeak = await peakBytes(["scan", small.root, "--json"], temporaryDirectory("bench"));
    const largePeak = await peakBytes(["scan", large.root, "--json"], home);
    const { data, warnings } = JSON.parse(largePeak.stdout);
    assert.equal(data.completeness.complete, true, `the scan was partial: ${JSON.stringify(warnings)}`);
    assert.ok(BigInt(data.completeness.scannedEntries) >= BigInt(large.entryCount), "the large tree was not fully walked");

    context.diagnostic(`peak RSS ${(smallPeak.bytes / MEBIBYTE).toFixed(1)} -> ${(largePeak.bytes / MEBIBYTE).toFixed(1)} MiB`);
    assert.ok(largePeak.bytes > 0 && largePeak.bytes < 64 * MEBIBYTE, `peak RSS ${largePeak.bytes} is outside the 64 MiB budget`);
    assert.ok(largePeak.bytes < smallPeak.bytes + 8 * MEBIBYTE, `memory grew with the tree: ${smallPeak.bytes} -> ${largePeak.bytes}`);

    const started = performance.now();
    const page = disktop(home, ["explore", large.root, "--limit", "50", "--json"]);
    const elapsed = performance.now() - started;
    assert.equal(page.status, 0, page.stderr);
    assert.ok(JSON.parse(page.stdout).data.entries.length > 0);
    context.diagnostic(`explore page including process start: ${elapsed.toFixed(0)} ms`);
    if (timingsAreBinding) assert.ok(elapsed < 200, `an index page took ${elapsed.toFixed(0)} ms`);
  } finally {
    await small.cleanup();
    await large.cleanup();
  }
});

test("the engine reports progress quickly and stays inside its own budget", { timeout: PATIENCE }, async (context) => {
  const fixture = await createLargeFixture({ entries: LARGE, fanOut: 512 });
  const session = engine(PATIENCE);
  let peak = 0;
  const sample = setInterval(() => { peak = Math.max(peak, highWater(session.pid) ?? 0); }, 20);
  try {
    const started = performance.now();
    let firstProgress;
    const scan = await session.request("scan", {
      roots: [encode(fixture.root)], crossFilesystems: false, excludes: [], accounting: "allocated",
      indexDirectory: encode(temporaryDirectory("bench")),
    }, (event) => { if (event.event === "progress") firstProgress ??= performance.now() - started; });
    const finished = performance.now() - started;
    peak = Math.max(peak, highWater(session.pid) ?? 0);
    assert.equal(scan.event, "complete", JSON.stringify(scan.error));
    assert.equal(scan.result.complete, true, JSON.stringify(scan.result.warnings));
    context.diagnostic(`first progress ${firstProgress?.toFixed(0) ?? "n/a"} ms, finished ${finished.toFixed(0)} ms, peak RSS ${(peak / MEBIBYTE).toFixed(1)} MiB`);
    assert.ok(peak < 512 * MEBIBYTE, `engine peak RSS ${peak} exceeds 512 MiB`);
    if (LARGE >= OUTLASTS_PROGRESS_INTERVAL) assert.notEqual(firstProgress, undefined, "the scan never reported progress");
    const firstSign = firstProgress ?? finished;
    if (timingsAreBinding) assert.ok(firstSign < 2_000, `the first progress or result took ${firstSign.toFixed(0)} ms`);
  } finally {
    clearInterval(sample);
    await session.close();
    await fixture.cleanup();
  }
});
