import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { release } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { disktop, encode, engine, envelope, temporaryDirectory } from "../support/binary.mjs";

const PATTERNS = {
  "apt.clean": /^[A-Za-z0-9][A-Za-z0-9+._~%:-]{0,254}\.deb$/,
  "dnf.clean-packages": /^[A-Za-z0-9][A-Za-z0-9+._~:-]{0,254}\.rpm$/,
  "pacman.clean-uninstalled": /^[A-Za-z0-9@_+][A-Za-z0-9@._+:-]{0,254}\.pkg\.tar(\.[a-z0-9]+)?$/,
  "docker.remove-stopped-containers": /^[0-9a-f]{64}$/,
  "docker.remove-anonymous-volumes": /^[0-9a-f]{64}$/,
};

test("a manager action the engine journalled is read back whole by history", async () => {
  const home = temporaryDirectory("managers");
  const ids = ["a".repeat(64), "b".repeat(64)];
  const journalDirectory = encode(join(home, "state", "disktop"));
  const session = engine();
  const { actionId } = await session.complete("manager-begin", {
    planId: "plan-0123456789abcd", journalDirectory, adapter: "docker", action: "docker.remove-stopped-containers", privilege: "user",
    commands: ids.map((id) => ({ tool: "docker", arguments: ["container", "rm", "--", id] })), items: ids.map((id) => ({ id })), freeBytesBefore: "1000",
  });
  for (const command of ["0", "1"]) {
    await session.complete("manager-append", { journalDirectory, actionId, command, phase: "started" });
    await session.complete("manager-append", { journalDirectory, actionId, command, phase: "finished", exitCode: "0" });
  }
  await session.complete("manager-finish", {
    journalDirectory, actionId, items: ids.map((_, position) => ({ position: String(position), outcome: "completed" })), freeBytesAfter: "2000",
  });
  await session.close();

  const { records } = envelope(disktop(home, ["history", "--json"]), "history").data;
  assert.equal(records.length, 1);
  assert.equal(records[0].id, actionId);
  assert.equal(records[0].operation, "manager");
  assert.equal(records[0].state, "complete");
  assert.deepEqual(records[0].manager.commands.map((command) => command.state), ["finished", "finished"]);
  assert.deepEqual(records[0].items.map((item) => item.path.display), ids);
});

test("this host's managers are only listed and planned: items are well formed and nothing runs", async (t) => {
  const home = temporaryDirectory("managers");
  const clean = envelope(disktop(home, ["clean", "--no-sizes", "--json"]), "clean");
  assert.ok(clean.data.providers.some((provider) => provider.providerId === "managers"));
  const findings = clean.data.findings.filter((entry) => entry.providerId === "managers");
  for (const finding of findings) {
    assert.deepEqual(finding.paths, []);
    assert.ok(finding.managerAction);
  }
  assert.equal(findings.some((entry) => entry.id.endsWith(".named-volumes") && entry.availableActionIds.length > 0), false, "a named volume is never offered");

  const offered = findings.filter((entry) => entry.availableActionIds.includes("manager"));
  if (offered.length === 0) {
    t.skip("no manager on this host has anything to offer");
    return;
  }
  const volumes = spawnSync("docker", ["volume", "ls", "--format", "{{.Name}}\t{{.Labels}}"], { encoding: "utf8" });
  const named = new Set((volumes.stdout ?? "").split("\n").filter((line) => line !== "" && !line.includes("com.docker.volume.anonymous=")).map((line) => line.split("\t")[0]));
  for (const finding of offered) {
    const { plan } = envelope(disktop(home, ["clean", "plan", finding.id, "--json"]), "plan").data;
    assert.equal(plan.operation, "manager");
    assert.equal(plan.reversibility, "irreversible");
    assert.ok(plan.manager.commands.length >= 1);
    assert.equal(new Set(plan.manager.items.map((item) => item.id)).size, plan.manager.items.length);
    for (const { id } of plan.manager.items) {
      if (PATTERNS[finding.managerAction]) assert.match(id, PATTERNS[finding.managerAction]);
      assert.equal(id.endsWith(release()), false, `${id} belongs to the running kernel`);
      assert.equal(named.has(id), false, `${id} is a named volume`);
    }
  }
  assert.deepEqual(envelope(disktop(home, ["history", "--json"]), "history").data.records, [], "planning journalled nothing because nothing ran");
});
