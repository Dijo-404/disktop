import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { userInfo } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { disktop, envelope, temporaryDirectory } from "../support/binary.mjs";

test("explore --owners over a real scan attributes the tree to the user who wrote it", async () => {
  const root = temporaryDirectory("owners");
  const tree = join(root, "tree");
  await mkdir(join(tree, "inner"), { recursive: true });
  await writeFile(join(tree, "a.bin"), "x".repeat(8192));
  await writeFile(join(tree, "inner", "b.bin"), "y".repeat(4096));

  assert.equal(disktop(root, ["scan", tree, "--json"]).status, 0);
  const explored = disktop(root, ["explore", tree, "--owners", "--json"]);
  const document = envelope(explored, "explore");
  assert.equal(explored.status, 0);
  const [owner] = document.data.owners;
  assert.equal(owner.ownerId, String(process.getuid()));
  assert.equal(owner.name, userInfo().username);
  assert.equal(owner.entries, "2");
});
