import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { disktop, envelope, temporaryDirectory, validated } from "../support/binary.mjs";
import { schemaFiles } from "../support/schemas.mjs";

test("every document the binary writes has the published shape", async () => {
  const home = temporaryDirectory();
  const tree = join(home, "projects");
  await mkdir(join(tree, "empty"), { recursive: true });
  for (const name of ["one.log", "two.log"]) await writeFile(join(tree, name), "same bytes\n".repeat(1000));
  const seen = new Set();
  const run = (schema, ...args) => {
    seen.add(schema);
    return envelope(disktop(home, [...args, "--json"]), schema);
  };

  run("dashboard");
  run("devices", "devices");
  run("alerts", "alerts", "check", "--threshold", "0");
  run("scan", "scan", tree);
  await writeFile(join(tree, "three.log"), "new");
  run("scan", "scan", tree);
  run("explore", "explore", tree, "--type-totals", "--owners");
  for (const kind of ["duplicates", "stale", "empty", "broken"]) run("find", "find", kind, "--path", tree);
  const [later, earlier] = run("snapshots", "snapshots", "list").data.snapshots;
  run("snapshots", "snapshots", "diff", "--from", earlier.id, "--to", later.id);
  run("clean", "clean", "--no-sizes");
  const { plan } = run("plan", "clean", "plan", "--path", join(tree, "one.log")).data;
  const { result } = run("apply", "clean", "apply", plan.id, "--yes").data;
  run("history", "history");
  run("undo", "undo", result.journalId, "--yes");
  run("error", "clean", "apply", "plan-does-not-exist", "--yes");
  run("report", "report", "--format", "json", "--path", tree, "--output", join(home, "report.json"));
  seen.add("report-document");
  validated(JSON.parse(disktop(home, ["report", "--format", "json", "--path", tree]).stdout), "report-document");

  const required = schemaFiles("schemas/cli/v1").map((file) => file.name).filter((name) => !["common", "envelope", "timer"].includes(name));
  assert.deepEqual([...seen].sort(), required.sort());
});
