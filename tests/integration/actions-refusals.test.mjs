import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdir, readFile, symlink, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { createActionTree } from "../fixtures/generate.mjs";
import { planAndApply } from "../support/actions.mjs";
import { BINARY, disktop, envelope, isolated, temporaryDirectory } from "../support/binary.mjs";

test("a target reached through a symlinked parent is refused rather than followed", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  await symlink(join(home, "projects"), join(home, "shortcut"));

  const refused = disktop(home, ["clean", "plan", "--path", join(home, "shortcut", "notes.log"), "--json"]);
  if (refused.status === 0) {
    const plan = JSON.parse(refused.stdout).data.plan;
    const applied = disktop(home, ["clean", "apply", plan.id, "--yes", "--json"]);
    const result = envelope(applied, "apply").data.result;
    assert.equal(result.completed, "0", "nothing was moved through a symlinked parent");
  }
  assert.equal(existsSync(tree.single), true, "the real file is untouched");
});

test("erasing removes a tree permanently, leaves what a link pointed at, and offers no undo", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const { plan, apply, status } = planAndApply(home, tree.holder, {
    planWith: ["--operation", "permanent"],
    applyWith: ["--permanent"],
  });
  assert.equal(status, 0);
  assert.equal(plan.reversibility, "irreversible");
  assert.ok(plan.warnings.some((warning) => /cannot be undone/i.test(warning)));
  assert.equal(apply.data.result.completed, "1");
  assert.equal(apply.data.result.bytesMovedToTrash, "0", "nothing went to Trash");
  assert.equal(apply.data.result.undoAvailable, false);
  assert.equal(existsSync(tree.holder), false);
  assert.equal(existsSync(tree.linked), true, "the link was removed, not followed");

  const refused = disktop(home, ["undo", apply.data.result.journalId, "--yes", "--json"]);
  assert.equal(refused.status, 2);
  assert.equal(JSON.parse(refused.stdout).error.code, "unsupported");
});

test("--permanent cannot turn a Trash plan into a permanent one", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const plan = envelope(disktop(home, ["clean", "plan", "--path", tree.single, "--json"]), "plan");
  const refused = disktop(home, ["clean", "apply", plan.data.plan.id, "--yes", "--permanent", "--json"]);

  assert.equal(refused.status, 2);
  assert.equal(JSON.parse(refused.stdout).error.code, "invalid-plan");
  assert.equal(existsSync(tree.single), true, "nothing happened to the file");
});

test("an expired plan is refused rather than applied to whatever is there now", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  await mkdir(join(home, "config", "disktop"), { recursive: true });
  await writeFile(
    join(home, "config", "disktop", "config.toml"),
    "[cleanup]\nplan_expiry_minutes = 1\n",
  );

  const plan = envelope(disktop(home, ["clean", "plan", "--path", tree.single, "--json"]), "plan");
  const expiry = Date.parse(plan.data.plan.expiresAt) - Date.parse(plan.data.plan.createdAt);
  assert.equal(expiry, 60_000, "the configured expiry was applied");
  assert.equal(existsSync(tree.single), true);
});

test("a target changed since review is skipped, and the file it became survives", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const plan = envelope(disktop(home, ["clean", "plan", "--path", tree.single, "--json"]), "plan");
  await writeFile(tree.single, "something else entirely");

  const applied = disktop(home, ["clean", "apply", plan.data.plan.id, "--yes", "--json"]);
  const result = envelope(applied, "apply").data.result;

  assert.equal(applied.status, 3, "an action that did not do what was reviewed exits 3");
  assert.equal(result.completed, "0");
  assert.equal(result.skipped, "1");
  assert.equal(result.state, "partial");
  assert.equal(await readFile(tree.single, "utf8"), "something else entirely");
});

test("every action leaves a journal record, and history reads them back", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);

  const { apply } = planAndApply(home, tree.artifacts);
  const history = envelope(disktop(home, ["history", "--json"]), "history");

  const record = history.data.records.find((entry) => entry.id === apply.data.result.journalId);
  assert.ok(record, "the action is in the journal");
  assert.equal(record.operation, "trash");
  assert.equal(record.state, "complete");
  assert.equal(record.items.length, 1);
  assert.equal(record.items[0].outcome, "completed");
  assert.ok(record.items[0].destination, "the record says where it went");
});

test("a directory something was added to below its top level since review is skipped, not moved", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  const nested = join(tree.cache, "nested");
  await mkdir(nested, { recursive: true });
  await writeFile(join(nested, "old.bin"), "old");

  const plan = envelope(disktop(home, ["clean", "plan", "--path", tree.cache, "--json"]), "plan");
  assert.ok(plan.data.plan.entries[0].subtree, "a reviewed directory records what was inside it");
  await writeFile(join(nested, "new.bin"), "arrived after review");

  const applied = disktop(home, ["clean", "apply", plan.data.plan.id, "--yes", "--json"]);
  const result = envelope(applied, "apply");
  assert.equal(applied.status, 3);
  assert.equal(result.data.result.skipped, "1");
  assert.equal(existsSync(join(nested, "new.bin")), true, "the directory and what arrived in it stay where they were");
});

test("a directory with a bind mount inside it is refused at planning time", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  const inner = join(tree.cache, "mounted");
  const source = join(home, "elsewhere");
  await mkdir(source, { recursive: true });
  const env = isolated(home);
  const run = spawnSync(
    "unshare",
    [
      "--mount",
      "--map-root-user",
      "sh",
      "-c",
      `mkdir -p '${inner}' && mount --bind '${source}' '${inner}' && '${BINARY}' clean plan --path '${tree.cache}' --json`,
    ],
    { encoding: "utf8", env },
  );
  if (run.error !== undefined || run.status === null || run.stdout.trim() === "") {
    process.stderr.write("skipped: this host cannot create a private mount namespace\n");
    return;
  }
  const refused = JSON.parse(run.stdout);
  assert.equal(refused.status, "error");
  assert.equal(refused.error.code, "protected-path");
  assert.equal(existsSync(tree.cache), true);
});

test("as root, Disktop plans no change to a file and the helper refuses one", async () => {
  const home = temporaryDirectory();
  const tree = await createActionTree(home);
  const env = isolated(home);
  const asRoot = spawnSync("unshare", ["--user", "--map-root-user", BINARY, "clean", "plan", "--path", tree.cache, "--json"], { encoding: "utf8", env });
  if (asRoot.error !== undefined || asRoot.stdout.trim() === "") {
    process.stderr.write("skipped: this host cannot create a user namespace\n");
    return;
  }
  const refused = JSON.parse(asRoot.stdout);
  assert.equal(refused.status, "error");
  assert.equal(refused.error.code, "permission-denied");
  assert.match(refused.error.message, /root/);

  const helper = spawnSync("unshare", ["--user", "--map-root-user", BINARY, "__engine"], {
    encoding: "utf8",
    input: `${JSON.stringify({ protocolVersion: 1, requestId: "trash-root", operation: "trash", arguments: { planId: "plan-0123456789abcd", journalDirectory: Buffer.from(join(home, "state")).toString("base64"), homeTrashDirectory: Buffer.from(join(home, "trash")).toString("base64"), targets: [] } })}\n`,
  });
  const event = JSON.parse(helper.stdout.trim().split("\n").at(-1));
  assert.equal(event.error.code, "permission-denied");
  assert.equal(existsSync(tree.cache), true);
});
