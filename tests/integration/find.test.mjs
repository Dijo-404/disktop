import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { utimes } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { createActionTree } from "../fixtures/generate.mjs";
import { disktop, envelope, temporaryDirectory } from "../support/binary.mjs";

test("find reads empty directories and dangling links out of a stored scan", async () => {
  const home = temporaryDirectory();
  await createActionTree(home);
  disktop(home, ["scan", home, "--json"]);

  const empty = envelope(disktop(home, ["find", "empty", "--path", home, "--json"]), "find");
  assert.ok(
    empty.data.entries.some((entry) => entry.path.display.endsWith("/projects/empty")),
    `empty directories were ${JSON.stringify(empty.data.entries.map((entry) => entry.path.display))}`,
  );
  for (const entry of empty.data.entries) {
    assert.equal(entry.childEntries, "0");
    assert.equal(entry.kind, "directory");
  }

  const broken = envelope(disktop(home, ["find", "broken", "--path", home, "--json"]), "find");
  assert.ok(
    broken.data.entries.some((entry) => entry.path.display.endsWith("/projects/dangling")),
    `broken links were ${JSON.stringify(broken.data.entries.map((entry) => entry.path.display))}`,
  );
  assert.equal(
    broken.data.entries.some((entry) => entry.path.display.endsWith("/holder/alias")),
    false,
    "a link to a file that exists is not broken",
  );
});

test("find duplicates groups real copies, skips a second hardlink, and keeps the copy the rule names", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  disktop(home, ["scan", home, "--json"]);

  const found = envelope(
    disktop(home, [
      "find",
      "duplicates",
      "--path",
      tree.duplicates.root,
      "--min-size",
      "1024",
      "--keep",
      "oldest",
      "--json",
    ]),
    "find",
  );

  const paths = (group) => group.files.map((file) => file.path.display).sort();
  assert.equal(
    found.data.groups.length,
    1,
    `groups were ${JSON.stringify(found.data.groups.map(paths))}`,
  );

  const group = found.data.groups[0];
  assert.deepEqual(paths(group), [tree.duplicates.copy, tree.duplicates.secondName].sort(), "of two names for one inode the bytewise smallest is reported");
  assert.equal(
    group.files.some((file) => file.path.display === tree.duplicates.original),
    false,
    "a second name for an inode already in the group is not a third copy",
  );
  assert.equal(
    group.files.some((file) => file.path.display.endsWith("/other.bin")),
    false,
    "a file of the same size holding different bytes is not a duplicate",
  );

  assert.equal(group.apparentBytes, "200000");
  assert.equal(group.reclaimableBytes, "200000");
  assert.equal(found.data.reclaimableBytes, "200000");
  assert.ok(
    BigInt(found.data.filesHashed) <= BigInt(found.data.candidatesRead),
    "nothing was hashed that was not a candidate",
  );

  assert.equal(group.decision.kind, "decided");
  assert.ok(
    group.files.some((file) => file.path.display === group.decision.keep.display),
    "the kept copy is one of the group's own files",
  );
  assert.doesNotMatch(group.decision.basis, /access|opened|atime/i);
});

test("find duplicates leaves every file where it is", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  disktop(home, ["scan", home, "--json"]);

  disktop(home, ["find", "duplicates", "--path", tree.duplicates.root, "--json"]);

  for (const path of [tree.duplicates.original, tree.duplicates.copy, tree.duplicates.secondName]) {
    assert.ok(existsSync(path), `${path} was removed by a search that only reads`);
  }
});

test("find duplicates with --keep in-path and no match reports the group as undecided", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  disktop(home, ["scan", home, "--json"]);

  const found = envelope(
    disktop(home, [
      "find",
      "duplicates",
      "--path",
      tree.duplicates.root,
      "--min-size",
      "1024",
      "--keep",
      "in-path",
      "--keep-under",
      join(home, "nowhere-in-particular"),
      "--json",
    ]),
    "find",
  );

  assert.equal(found.data.groups.length, 1);
  assert.equal(found.data.groups[0].decision.kind, "undecidable");
  assert.equal(
    found.data.reclaimableBytes,
    "0",
    "a group with no chosen keeper reclaims nothing",
  );
});

test("find duplicates with --keep in-path and no directory refuses rather than guessing", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  disktop(home, ["scan", home, "--json"]);

  const result = disktop(home, [
    "find",
    "duplicates",
    "--path",
    tree.duplicates.root,
    "--keep",
    "in-path",
    "--json",
  ]);

  assert.equal(result.status, 2);
  const document = JSON.parse(result.stdout);
  assert.equal(document.status, "error");
  assert.match(document.error.message, /--keep-under/);
});

test("find stale lists files by modification time and says that is what it measured", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  const old = new Date(Date.now() - 400 * 86_400_000);
  await utimes(tree.single, old, old);
  disktop(home, ["scan", home, "--json"]);

  const found = envelope(
    disktop(home, ["find", "stale", "--path", home, "--older-than", "365", "--json"]),
    "find",
  );

  assert.equal(found.data.kind, "stale");
  assert.ok(
    found.data.entries.some((entry) => entry.path.display === tree.single),
    `stale files were ${JSON.stringify(found.data.entries.map((entry) => entry.path.display))}`,
  );
  for (const entry of found.data.entries) {
    assert.equal(entry.kind, "file", "a stale listing is about files, not directories");
  }

  assert.equal(found.data.basis.field, "modified");
  assert.ok(["maintained", "coarse", "absent", "unknown"].includes(found.data.basis.confidence));
  assert.match(found.data.basis.label, /not modified since/i);
  assert.doesNotMatch(found.data.basis.label, /not opened|last opened/i);
});

test("find stale leaves recently modified files out", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  disktop(home, ["scan", home, "--json"]);

  const found = envelope(
    disktop(home, ["find", "stale", "--path", home, "--older-than", "365", "--json"]),
    "find",
  );

  assert.equal(
    found.data.entries.some((entry) => entry.path.display === tree.linked),
    false,
    "a file written moments ago is not six months stale",
  );
});

test("find stale text output leads with what the dates mean", async () => {
  const home = temporaryDirectory();
  await createActionTree(home);
  disktop(home, ["scan", home, "--json"]);

  const result = disktop(home, ["find", "stale", "--path", home, "--older-than", "1"]);

  assert.match(result.stdout, /not modified since/i);
  assert.doesNotMatch(result.stdout, /not opened|last opened/i);
});
