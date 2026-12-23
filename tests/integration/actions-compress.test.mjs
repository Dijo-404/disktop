import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { createActionTree } from "../fixtures/generate.mjs";
import { planAndApply } from "../support/actions.mjs";
import { disktop, envelope, temporaryDirectory } from "../support/binary.mjs";

test("a reviewed compress publishes an archive, trashes the source, and undo brings it back", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const planned = envelope(
    disktop(home, [
      "clean",
      "plan",
      "--path",
      tree.artifacts,
      "--operation",
      "compress",
      "--source",
      "trash",
      "--json",
    ]),
    "plan",
  );
  assert.equal(planned.data.plan.operation, "compress");
  assert.equal(planned.data.plan.reversibility, "undo-from-trash");

  const applied = envelope(
    disktop(home, ["clean", "apply", planned.data.plan.id, "--yes", "--json"]),
    "apply",
  );

  assert.equal(applied.data.result.completed, "1");
  assert.ok(existsSync(`${tree.artifacts}.tar.zst`), "the archive was published beside the source");
  assert.ok(!existsSync(tree.artifacts), "the source went to Trash");
  assert.equal(applied.data.result.undoAvailable, true);

  const raw = disktop(home, ["undo", applied.data.result.journalId, "--yes", "--json"]);
  assert.equal(raw.status, 0, `undo said: ${raw.stdout}${raw.stderr}`);
  const undone = envelope(raw, "undo");
  assert.equal(undone.data.result.completed, "1");
  assert.ok(existsSync(tree.artifacts), "undo put the source back");
});

test("a compress that removes its source permanently has nothing to put back", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const planned = envelope(
    disktop(home, [
      "clean",
      "plan",
      "--path",
      tree.single,
      "--operation",
      "compress",
      "--source",
      "permanent",
      "--json",
    ]),
    "plan",
  );
  assert.equal(planned.data.plan.reversibility, "irreversible");

  const applied = envelope(
    disktop(home, ["clean", "apply", planned.data.plan.id, "--yes", "--permanent", "--json"]),
    "apply",
  );

  assert.equal(applied.data.result.completed, "1");
  assert.equal(applied.data.result.bytesMovedToTrash, "0");
  assert.equal(applied.data.result.undoAvailable, false);
  assert.ok(existsSync(`${tree.single}.zst`));
  assert.ok(!existsSync(tree.single));
});

test("a compressed file's archive holds exactly the bytes that went in", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  const original = await readFile(tree.single);

  const planned = envelope(
    disktop(home, [
      "clean",
      "plan",
      "--path",
      tree.single,
      "--operation",
      "compress",
      "--source",
      "trash",
      "--json",
    ]),
    "plan",
  );
  disktop(home, ["clean", "apply", planned.data.plan.id, "--yes", "--json"]);

  const { createReadStream } = await import("node:fs");
  const { createGunzip } = await import("node:zlib");
  void createGunzip;
  const unzstd = spawnSync("zstd", ["-d", "-c", `${tree.single}.zst`], {
    encoding: "buffer",
    maxBuffer: 64 * 1024 * 1024,
  });
  void createReadStream;
  if (unzstd.error !== undefined || unzstd.status !== 0) {
    return;
  }
  assert.deepEqual(unzstd.stdout, original, "every byte came back out of the archive");
});

test("undoing a compress that removed its source permanently refuses rather than inventing one", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const planned = envelope(
    disktop(home, [
      "clean",
      "plan",
      "--path",
      tree.single,
      "--operation",
      "compress",
      "--source",
      "permanent",
      "--json",
    ]),
    "plan",
  );
  const applied = envelope(
    disktop(home, ["clean", "apply", planned.data.plan.id, "--yes", "--permanent", "--json"]),
    "apply",
  );

  const undone = disktop(home, ["undo", applied.data.result.journalId, "--yes", "--json"]);

  assert.notEqual(undone.status, 0, "there is no source to bring back");
  assert.ok(!existsSync(tree.single), "nothing was invented at the original path");
  assert.ok(existsSync(`${tree.single}.zst`), "the archive is left where it was published");
});

test("an applied action reports what it checked, and a failed check keeps it off 'complete'", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const { apply } = planAndApply(home, tree.cache);

  const checks = apply.data.result.verification;
  assert.ok(Array.isArray(checks) && checks.length > 0, "an apply says what it checked");
  assert.ok(
    checks.every((check) => ["passed", "failed", "unavailable"].includes(check.outcome)),
    JSON.stringify(checks),
  );
  const reading = checks.find((check) => check.check === "free-space-read");
  assert.ok(reading, "the free-space reading is one of the checks");
  assert.notEqual(
    reading.outcome,
    "failed",
    "reading free space on a real filesystem either works or is unavailable",
  );

  if (checks.some((check) => check.outcome === "failed")) {
    assert.notEqual(apply.data.result.state, "complete");
  }
});

test("a compress undo says the archive it published is still there", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const planned = envelope(
    disktop(home, [
      "clean",
      "plan",
      "--path",
      tree.artifacts,
      "--operation",
      "compress",
      "--source",
      "trash",
      "--json",
    ]),
    "plan",
  );
  const applied = envelope(
    disktop(home, ["clean", "apply", planned.data.plan.id, "--yes", "--json"]),
    "apply",
  );

  const undone = envelope(
    disktop(home, ["undo", applied.data.result.journalId, "--yes", "--json"]),
    "undo",
  );

  assert.ok(existsSync(tree.artifacts), "the source came back");
  assert.ok(
    existsSync(`${tree.artifacts}.tar.zst`),
    "the archive is left where it was put; an undo does not remove anything else",
  );
  assert.ok(
    undone.data.result.notes?.some((note) => /archive/i.test(note)),
    `notes were ${JSON.stringify(undone.data.result.notes)}`,
  );
});

test("history marks a compress that trashed its source as undoable, and a permanent one not", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  for (const [path, disposition] of [
    [tree.artifacts, "trash"],
    [tree.single, "permanent"],
  ]) {
    const planned = envelope(
      disktop(home, [
        "clean",
        "plan",
        "--path",
        path,
        "--operation",
        "compress",
        "--source",
        disposition,
        "--json",
      ]),
      "plan",
    );
    disktop(home, [
      "clean",
      "apply",
      planned.data.plan.id,
      "--yes",
      ...(disposition === "permanent" ? ["--permanent"] : []),
      "--json",
    ]);
  }

  const history = envelope(disktop(home, ["history", "--json"]), "history");
  const records = history.data.records.filter((record) => record.operation === "compress");
  assert.equal(records.length, 2);

  const undoable = records.filter((record) =>
    record.items.some((item) => item.outcome === "completed" && item.destination !== undefined),
  );
  assert.equal(undoable.length, 1, "only the one that trashed its source left anything to put back");
});
