import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { existsSync, readdirSync } from "node:fs";
import { mkdir, open, readFile, stat, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { createActionTree } from "../fixtures/generate.mjs";
import { planAndApply, trashFiles, trashInfo } from "../support/actions.mjs";
import { disktop, envelope, temporaryDirectory } from "../support/binary.mjs";

test("a reviewed directory moves to Trash, with metadata, and comes back on undo", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const { plan, apply, status } = planAndApply(home, tree.cache);
  assert.equal(status, 0);
  assert.equal(plan.operation, "trash");
  assert.equal(plan.reversibility, "undo-from-trash");
  assert.equal(apply.data.result.completed, "1");
  assert.equal(existsSync(tree.cache), false, "the reviewed directory left its original path");
  assert.equal(existsSync(join(trashFiles(home), "pip", "wheel.bin")), true);

  const info = await readFile(join(trashInfo(home), "pip.trashinfo"), "utf8");
  assert.match(info, /^\[Trash Info\]\n/);
  assert.match(info, /\nPath=/);
  assert.match(info, /\nDeletionDate=\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\n/);

  const undone = disktop(home, ["undo", apply.data.result.journalId, "--yes", "--json"]);
  const restored = envelope(undone, "undo");
  assert.equal(undone.status, 0);
  assert.equal(restored.data.result.completed, "1");
  assert.equal(existsSync(join(tree.cache, "wheel.bin")), true, "the whole subtree came back");
  assert.equal(existsSync(join(trashFiles(home), "pip")), false);
  assert.equal(existsSync(join(trashInfo(home), "pip.trashinfo")), false);
});

test("a hostile name survives Trash and comes back byte for byte", async () => {
  const home = temporaryDirectory();
  await createActionTree(home);
  const hostile = join(home, "projects", "two\nlines \u001b[31m red \u{1f600}.log");
  await writeFile(hostile, "x".repeat(2048));
  const before = readdirSync(join(home, "projects"), { encoding: "buffer" }).map((name) =>
    name.toString("base64"),
  );

  const { plan, apply, status } = planAndApply(home, hostile);
  assert.equal(status, 0);
  assert.equal(apply.data.result.completed, "1");
  assert.doesNotMatch(plan.entries[0].path.display, /[\u0000-\u001f\u007f]/);

  disktop(home, ["undo", apply.data.result.journalId, "--yes", "--json"]);
  const after = readdirSync(join(home, "projects"), { encoding: "buffer" }).map((name) =>
    name.toString("base64"),
  );
  assert.deepEqual(after.sort(), before.sort(), "every byte of every name came back unchanged");
});

test("two files of the same name both survive in Trash", async () => {
  const home = temporaryDirectory();
  await createActionTree(home);
  const first = join(home, "projects", "a", "notes.log");
  const second = join(home, "projects", "b", "notes.log");
  for (const [path, bytes] of [[first, 16], [second, 999]]) {
    await mkdir(join(path, ".."), { recursive: true });
    await writeFile(path, "x".repeat(bytes));
  }

  assert.equal(planAndApply(home, first).status, 0);
  assert.equal(planAndApply(home, second).status, 0);

  const names = readdirSync(trashFiles(home));
  assert.equal(names.length, 2, `both files are in Trash: ${names.join(", ")}`);
  assert.equal((await stat(join(trashFiles(home), "notes.log"))).size, 16, "the first was not overwritten");
});

test("Trash moves nothing out of the way of free space, and emptying it does", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  const handle = await open(join(tree.cache, "large.bin"), "w");
  await handle.write(randomBytes(32 * 1024 * 1024));
  await handle.sync();
  await handle.close();

  const { apply } = planAndApply(home, tree.cache);
  const result = apply.data.result;

  assert.notEqual(result.bytesMovedToTrash, "0");
  assert.equal(result.selectedBytes, result.bytesMovedToTrash);
  const change = BigInt(result.observedFreeSpaceChange);
  assert.ok(
    (change < 0n ? -change : change) < BigInt(result.bytesMovedToTrash) / 2n,
    `a rename on one filesystem reclaims nothing, and the result says so: ${change} for ${result.bytesMovedToTrash} moved`,
  );
  assert.ok(result.notes.some((note) => /until Trash is emptied/i.test(note)));
});

test("emptying Trash releases the space a Trash move did not", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const trashed = planAndApply(home, tree.cache);
  assert.equal(trashed.status, 0);
  assert.equal(existsSync(join(trashFiles(home), "pip", "wheel.bin")), true);

  const emptied = planAndApply(home, join(home, "data", "Trash"), {
    planWith: ["--operation", "empty-trash"],
    applyWith: ["--permanent"],
  });
  assert.equal(emptied.status, 0);
  assert.equal(emptied.plan.operation, "empty-trash");
  assert.equal(emptied.plan.reversibility, "irreversible");
  assert.equal(emptied.apply.data.result.bytesMovedToTrash, "0", "nothing went into Trash");
  assert.equal(emptied.apply.data.result.undoAvailable, false);
  assert.equal(existsSync(join(trashFiles(home), "pip")), false);
  assert.equal(existsSync(join(trashInfo(home), "pip.trashinfo")), false);
  assert.equal(existsSync(trashFiles(home)), true, "the Trash itself stays");

  const refused = disktop(home, ["undo", trashed.apply.data.result.journalId, "--yes", "--json"]);
  assert.equal(refused.status, 3, "the undo found nothing left to put back");
});

test("empty-trash cannot be pointed at an ordinary directory", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const refused = disktop(home, [
    "clean", "plan", "--path", tree.artifacts, "--operation", "empty-trash", "--json",
  ]);
  assert.equal(refused.status, 2);
  assert.equal(JSON.parse(refused.stdout).error.code, "protected-path");
  assert.equal(existsSync(tree.artifacts), true);
});

test("a protected root is refused at planning time and never reaches the helper", async () => {
  const home = temporaryDirectory();
  await createActionTree(home);

  for (const path of ["/etc", "/usr/lib", home]) {
    const refused = disktop(home, ["clean", "plan", "--path", path, "--json"]);
    assert.equal(refused.status, 2, `${path} was not refused`);
    assert.equal(JSON.parse(refused.stdout).error.code, "protected-path");
    assert.equal(existsSync(path), true, `${path} still exists`);
  }
});
