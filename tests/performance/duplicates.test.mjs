import assert from "node:assert/strict";
import { readdir } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { createLargeFixture } from "../fixtures/generate.mjs";
import { encode, engine, highWater, resident, temporaryDirectory } from "../support/binary.mjs";
import { LARGE, MEBIBYTE, PATIENCE } from "../support/budget.mjs";

test("duplicate searches and repeated wide-directory reviews keep bounded memory and descriptors", { timeout: PATIENCE }, async () => {
  const entries = Math.min(LARGE / 2, 100_000);
  const fixture = await createLargeFixture({ entries, fanOut: entries, bytesPerFile: 8 });
  const home = temporaryDirectory("bench");
  const indexDirectory = join(home, "index");
  const session = engine(PATIENCE);
  let peak = 0;
  const sample = setInterval(() => {
    peak = Math.max(peak, highWater(session.pid) ?? 0);
  }, 20);
  try {
    const scan = await session.request("scan", {
      roots: [encode(fixture.root)], crossFilesystems: false, excludes: [],
      accounting: "allocated", indexDirectory: encode(indexDirectory),
    });
    assert.equal(scan.event, "complete", JSON.stringify(scan.error));
    assert.equal(scan.result.complete, true);
    const arguments_ = { scanId: scan.result.scanId, indexDirectory: encode(indexDirectory), maximumFilesPerGroup: 10 };
    const first = await session.request("hash-candidates", arguments_);
    assert.equal(first.event, "complete", JSON.stringify(first.error));
    assert.equal(first.result.groups.length, 1);
    assert.equal(first.result.groups[0].files.length, 10);
    assert.equal(first.result.complete, false, "the ten-file cap must report the omitted twins");
    assert.ok(first.result.warnings.some((warning) => warning.includes("truncated")));
    const residentAfterFirst = resident(session.pid);
    const initialDescriptors = (await readdir(`/proc/${session.pid}/fd`)).length;
    for (let repeat = 0; repeat < 3; repeat += 1) {
      const duplicates = await session.request("hash-candidates", arguments_);
      assert.equal(duplicates.event, "complete", JSON.stringify(duplicates.error));
      assert.deepEqual(duplicates.result.groups, first.result.groups);
      const reviewed = await session.request("inspect", { paths: [encode(fixture.root)] });
      assert.equal(reviewed.event, "complete", JSON.stringify(reviewed.error));
      assert.ok(reviewed.result.paths[0].subtree, JSON.stringify(reviewed.result));
    }
    const after = resident(session.pid);
    const finalDescriptors = (await readdir(`/proc/${session.pid}/fd`)).length;
    assert.ok(after <= residentAfterFirst + 16 * MEBIBYTE,
      `repeated searches/reviews retained memory: ${residentAfterFirst / MEBIBYTE} -> ${after / MEBIBYTE} MiB`);
    assert.ok(finalDescriptors <= initialDescriptors + 2,
      `repeated searches/reviews retained descriptors: ${initialDescriptors} -> ${finalDescriptors}`);
    assert.ok(peak < 128 * MEBIBYTE, `one ${entries}-file size class used ${peak / MEBIBYTE} MiB`);
    process.stderr.write(`duplicate/review budget: ${entries} same-sized files; peak RSS ${(peak / MEBIBYTE).toFixed(1)} MiB; descriptors ${initialDescriptors} -> ${finalDescriptors}\n`);
  } finally {
    clearInterval(sample);
    await session.close();
    await fixture.cleanup();
  }
});
