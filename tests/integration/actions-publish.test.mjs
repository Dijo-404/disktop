import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chmod, mkdir, readFile, stat, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { createActionTree } from "../fixtures/generate.mjs";
import { disktop, envelope, temporaryDirectory } from "../support/binary.mjs";

test("a move plan fixes its destination and disposition, and applying it refuses rather than guessing", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  const destination = join(home, "archive");
  await mkdir(destination, { recursive: true });

  const sameDisk = disktop(home, [
    "clean",
    "plan",
    "--path",
    tree.artifacts,
    "--operation",
    "move",
    "--destination",
    destination,
    "--source",
    "trash",
    "--json",
  ]);
  assert.equal(sameDisk.status, 2);
  assert.match(JSON.parse(sameDisk.stdout).error.message, /same filesystem/i);
});

test("a compress plan publishes beside the source and says what becomes of it", async () => {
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
  assert.equal(planned.data.plan.sourceDisposition, "trash");
  assert.equal(planned.data.plan.reversibility, "undo-from-trash");
  assert.equal(
    planned.data.plan.destination.display,
    dirname(tree.artifacts),
    "an archive lands beside what it archives unless somebody says otherwise",
  );
});

test("a compress plan that removes its source permanently says it cannot be undone", async () => {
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
      "permanent",
      "--json",
    ]),
    "plan",
  );

  assert.equal(planned.data.plan.reversibility, "irreversible");
  assert.ok(planned.data.plan.warnings.some((warning) => /cannot be undone/i.test(warning)));
});

test("a trash plan refuses a destination rather than ignoring it", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const result = disktop(home, [
    "clean",
    "plan",
    "--path",
    tree.artifacts,
    "--operation",
    "trash",
    "--destination",
    home,
    "--json",
  ]);

  assert.equal(result.status, 2);
  assert.match(JSON.parse(result.stdout).error.message, /destination/i);
});

test("a reviewed hardlink replacement makes one inode out of two copies and cannot be undone", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const planned = envelope(
    disktop(home, [
      "clean",
      "plan",
      "--path",
      tree.duplicates.original,
      "--replace",
      tree.duplicates.copy,
      "--operation",
      "hardlink",
      "--json",
    ]),
    "plan",
  );

  assert.equal(planned.data.plan.operation, "dedup-hardlink");
  assert.equal(planned.data.plan.reversibility, "irreversible");
  assert.equal(planned.data.plan.keepPath.display, tree.duplicates.original);
  assert.equal(planned.data.plan.entries.length, 2);

  const before = await stat(tree.duplicates.original);
  const copyBefore = await stat(tree.duplicates.copy);
  assert.notEqual(before.ino, copyBefore.ino, "the fixture starts as two separate inodes");

  const applied = envelope(
    disktop(home, ["clean", "apply", planned.data.plan.id, "--yes", "--permanent", "--json"]),
    "apply",
  );

  assert.equal(applied.data.result.completed, "1");
  assert.equal(
    applied.data.result.bytesMovedToTrash,
    "0",
    "nothing went to Trash, so nothing can be put back",
  );
  assert.equal(applied.data.result.undoAvailable, false);

  const after = await stat(tree.duplicates.original);
  const copyAfter = await stat(tree.duplicates.copy);
  assert.equal(after.ino, copyAfter.ino, "both names now reach one inode");
  assert.deepEqual(
    await readFile(tree.duplicates.copy),
    await readFile(tree.duplicates.original),
    "the bytes under the replaced name are the bytes that were there",
  );

  const undone = disktop(home, ["undo", applied.data.result.journalId, "--yes", "--json"]);
  assert.equal(undone.status, 2, "an irreversible action has nothing to put back");
});

test("a hardlink replacement refuses two files that do not hold the same bytes", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  const decoy = join(tree.duplicates.root, "other.bin");

  const planned = envelope(
    disktop(home, [
      "clean",
      "plan",
      "--path",
      tree.duplicates.original,
      "--replace",
      decoy,
      "--operation",
      "hardlink",
      "--json",
    ]),
    "plan",
  );

  const applied = disktop(home, [
    "clean",
    "apply",
    planned.data.plan.id,
    "--yes",
    "--permanent",
    "--json",
  ]);

  assert.equal(applied.status, 3, "a refused item makes the action incomplete");
  const document = JSON.parse(applied.stdout);
  assert.equal(document.data.result.failed, "1");
  assert.equal(document.data.result.completed, "0");

  const keep = await stat(tree.duplicates.original);
  const other = await stat(decoy);
  assert.notEqual(keep.ino, other.ino, "the file nobody proved identical is untouched");
  assert.equal((await readFile(decoy)).length, 200_000);
});

test("a hardlink replacement refuses a file whose permissions differ", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  await chmod(tree.duplicates.copy, 0o600);
  await chmod(tree.duplicates.original, 0o644);

  const planned = envelope(
    disktop(home, [
      "clean",
      "plan",
      "--path",
      tree.duplicates.original,
      "--replace",
      tree.duplicates.copy,
      "--operation",
      "hardlink",
      "--json",
    ]),
    "plan",
  );

  const applied = disktop(home, [
    "clean",
    "apply",
    planned.data.plan.id,
    "--yes",
    "--permanent",
    "--json",
  ]);

  assert.equal(applied.status, 3);
  const keep = await stat(tree.duplicates.original);
  const copy = await stat(tree.duplicates.copy);
  assert.notEqual(keep.ino, copy.ino);
});

test("a hardlink plan applied without acknowledging its irreversibility is refused", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const planned = envelope(
    disktop(home, [
      "clean",
      "plan",
      "--path",
      tree.duplicates.original,
      "--replace",
      tree.duplicates.copy,
      "--operation",
      "hardlink",
      "--json",
    ]),
    "plan",
  );

  const applied = disktop(home, ["clean", "apply", planned.data.plan.id, "--yes", "--json"]);

  assert.equal(applied.status, 2);
  const keep = await stat(tree.duplicates.original);
  const copy = await stat(tree.duplicates.copy);
  assert.notEqual(keep.ino, copy.ino, "nothing was replaced");
});

async function otherFilesystem(home) {
  const named = process.env.DISKTOP_TEST_DESTINATION_FS;
  if (named === undefined) {
    return undefined;
  }
  const here = await stat(home);
  const there = await stat(named);
  if (here.dev === there.dev) {
    return undefined;
  }
  return temporaryDirectory("move", named);
}

test("a move across filesystems copies, verifies, publishes, and trashes the source", async (t) => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  const destination = await otherFilesystem(home);
  if (destination === undefined) {
    t.skip(
      "no second filesystem is available; set DISKTOP_TEST_DESTINATION_FS to a writable directory on one",
    );
    return;
  }

  const planned = envelope(
    disktop(home, [
      "clean",
      "plan",
      "--path",
      tree.artifacts,
      "--operation",
      "move",
      "--destination",
      destination,
      "--source",
      "trash",
      "--json",
    ]),
    "plan",
  );
  assert.equal(planned.data.plan.operation, "move");

  const applied = envelope(
    disktop(home, ["clean", "apply", planned.data.plan.id, "--yes", "--json"]),
    "apply",
  );

  assert.equal(applied.data.result.completed, "1");
  assert.ok(existsSync(join(destination, "node_modules")), "the copy arrived");
  assert.ok(!existsSync(tree.artifacts), "the source was trashed");
  assert.equal(applied.data.result.undoAvailable, true);
  assert.notEqual(
    applied.data.result.bytesMovedToTrash,
    "0",
    "the source went to Trash, so its bytes are reported as moved there",
  );
});

test("a move refuses to publish over something already at the destination", async (t) => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  const destination = await otherFilesystem(home);
  if (destination === undefined) {
    t.skip("no second filesystem is available; set DISKTOP_TEST_DESTINATION_FS");
    return;
  }
  await mkdir(join(destination, "node_modules"), { recursive: true });
  await writeFile(join(destination, "node_modules", "mine.txt"), "do not overwrite me");

  const planned = envelope(
    disktop(home, [
      "clean",
      "plan",
      "--path",
      tree.artifacts,
      "--operation",
      "move",
      "--destination",
      destination,
      "--source",
      "trash",
      "--json",
    ]),
    "plan",
  );
  const applied = disktop(home, ["clean", "apply", planned.data.plan.id, "--yes", "--json"]);

  assert.equal(applied.status, 3);
  assert.equal(
    await readFile(join(destination, "node_modules", "mine.txt"), "utf8"),
    "do not overwrite me",
  );
  assert.ok(existsSync(tree.artifacts), "the source is preserved when the copy cannot publish");
});
