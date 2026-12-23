import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";
import { createLargeFixture } from "../fixtures/generate.mjs";
import { encode, engine, resident, temporaryDirectory } from "../support/binary.mjs";
import { LARGE, MEBIBYTE, PATIENCE, timingsAreBinding } from "../support/budget.mjs";

const BROWSE_BUDGET_MS = 50;

test(
  "a directory of half the tree is browsed in pages whose cost and memory do not grow",
  { timeout: PATIENCE },
  async () => {
    const entries = Math.max(5_000, Math.round(LARGE / 2));
    const fixture = await createLargeFixture({ entries, fanOut: entries });
    const home = temporaryDirectory("bench");
    const indexDirectory = join(home, "cache", "disktop");
    const session = engine(PATIENCE);
    try {
      const scan = await session.request("scan", {
        roots: [encode(fixture.root)],
        crossFilesystems: false,
        excludes: [encode(indexDirectory)],
        accounting: "allocated",
        indexDirectory: encode(indexDirectory),
      });
      assert.equal(scan.event, "complete", JSON.stringify(scan.error));
      const scanId = scan.result.scanId;
      const query = (filter, sort, cursor, limit = "200") =>
        session.request("query-index", {
          scanId,
          indexDirectory: encode(indexDirectory),
          filter,
          sort,
          order: "descending",
          limit,
          ...(cursor === undefined ? {} : { cursor }),
        });

      const bucket = join(fixture.root, "bucket-0");
      const own = await query({ atPath: encode(bucket) }, "allocated", undefined, "1");
      assert.equal(own.result.entries.length, 1);
      const parentId = own.result.entries[0].id;

      const timings = [];
      let afterFirstCycle;
      const pages = 50;
      for (const sort of ["allocated", "apparent", "modified", "name"]) {
        const seen = new Set();
        let cursor;
        for (let page = 0; page < pages; page += 1) {
          const started = process.hrtime.bigint();
          const answer = await query({ parentId }, sort, cursor);
          timings.push(Number(process.hrtime.bigint() - started) / 1e6);
          assert.equal(answer.event, "complete", JSON.stringify(answer.error));
          for (const entry of answer.result.entries) {
            assert.equal(seen.has(entry.id), false, `${sort}: a child came back on two pages`);
            seen.add(entry.id);
          }
          cursor = answer.result.nextCursor;
          if (cursor === undefined) {
            break;
          }
        }
        afterFirstCycle ??= resident(session.pid);
      }
      for (let round = 0; round < 5; round += 1) {
        for (const sort of ["allocated", "apparent", "modified", "name"]) {
          let cursor;
          for (let page = 0; page < pages; page += 1) {
            const answer = await query({ parentId }, sort, cursor);
            cursor = answer.result.nextCursor;
            if (cursor === undefined) {
              break;
            }
          }
        }
      }
      const afterMany = resident(session.pid);

      timings.sort((left, right) => left - right);
      const median = timings[Math.floor(timings.length / 2)];
      const slowest = timings.at(-1);
      process.stderr.write(
        `browse ${entries} children by parentId, 200 per page: median ${median.toFixed(1)} ms, ` +
          `slowest ${slowest.toFixed(1)} ms over ${timings.length} pages; ` +
          `engine RSS ${(afterFirstCycle / MEBIBYTE).toFixed(1)} -> ${(afterMany / MEBIBYTE).toFixed(1)} MiB ` +
          `over ${timings.length * 5} further pages\n`,
      );

      assert.ok(
        afterMany - afterFirstCycle < 4 * MEBIBYTE,
        `engine memory grew with pages: ${(afterFirstCycle / MEBIBYTE).toFixed(1)} -> ${(afterMany / MEBIBYTE).toFixed(1)} MiB`,
      );
      if (timingsAreBinding) {
        assert.ok(median < BROWSE_BUDGET_MS, `a page of children took ${median.toFixed(1)} ms at the median`);
      }
    } finally {
      await session.close();
      await fixture.cleanup();
    }
  },
);
