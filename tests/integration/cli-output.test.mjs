import assert from "node:assert/strict";
import { test } from "node:test";
import { disktop as run, envelope as envelopeFrom, temporaryDirectory } from "../support/binary.mjs";

const home = temporaryDirectory();
const disktop = (args) => run(home, args);

test("disktop --json describes this machine and validates against the dashboard schema", () => {
  const result = disktop(["--json"]);
  const envelope = envelopeFrom(result, "dashboard");

  assert.equal(envelope.command, "dashboard");
  assert.ok([0, 3].includes(result.status), `unexpected exit ${result.status}`);
  assert.equal(result.status, envelope.exitCode);
  assert.ok(Array.isArray(envelope.data.filesystems));
  assert.ok(envelope.data.filesystems.length > 0, "no filesystem was reported on a running Linux host");
});

test("disktop devices --json validates and counts each physical disk once", () => {
  const result = disktop(["devices", "--json"]);
  const envelope = envelopeFrom(result, "devices");

  const ids = envelope.data.devices.map((device) => device.id);
  assert.equal(new Set(ids).size, ids.length, "a device was reported more than once");
  for (const device of envelope.data.devices) {
    assert.match(device.sizeBytes, /^(0|[1-9][0-9]*)$/, "a byte count must be an exact decimal string");
    assert.ok(["ssd", "hdd", "unknown"].includes(device.kind));
  }
});

test("every filesystem reports a mount point as bytes as well as display text", () => {
  const envelope = envelopeFrom(disktop(["devices", "--json"]), "devices");
  for (const filesystem of envelope.data.filesystems) {
    assert.ok(filesystem.mounts.length > 0);
    for (const mount of filesystem.mounts) {
      const decoded = Buffer.from(mount.bytesBase64, "base64").toString("binary");
      assert.ok(decoded.startsWith("/"), `mount point is not absolute: ${mount.display}`);
      assert.doesNotMatch(mount.display, /[\u0000-\u001F\u007F-\u009F]/);
    }
  }
});

test("a filesystem is never listed twice under one identity", () => {
  const envelope = envelopeFrom(disktop(["devices", "--json"]), "devices");
  const ids = envelope.data.filesystems.map((filesystem) => filesystem.id);
  assert.equal(new Set(ids).size, ids.length);
});

test("alerts check validates and reports 0, 1, or 3 and nothing else", () => {
  const result = disktop(["alerts", "check", "--threshold", "90", "--json"]);
  const envelope = envelopeFrom(result, "alerts");
  assert.ok([0, 1, 3].includes(result.status), `unexpected exit ${result.status}`);
  assert.equal(result.status, envelope.exitCode);

  const certain = disktop(["alerts", "check", "--threshold", "0", "--json"]);
  const certainEnvelope = envelopeFrom(certain, "alerts");
  if (certainEnvelope.status === "complete") {
    assert.equal(certain.status, 1);
    assert.ok(certainEnvelope.data.alerts.length > 0);
  }
});

test("structured output goes to stdout and diagnostics stay on stderr", () => {
  const result = disktop(["--json"]);
  assert.doesNotThrow(() => JSON.parse(result.stdout), "stdout must hold only the envelope");
  if (JSON.parse(result.stdout).status === "incomplete") {
    assert.ok(JSON.parse(result.stdout).warnings.length > 0);
  }
});

test("disktop clean lists detectors on this host and applies nothing", () => {
  const result = disktop(["clean", "--no-sizes", "--json"]);
  const envelope = envelopeFrom(result, "clean");

  assert.equal(envelope.command, "clean");
  assert.ok([0, 3].includes(result.status), `unexpected exit ${result.status}`);
  assert.equal(result.status, envelope.exitCode);
  assert.equal(envelope.data.measured, false, "--no-sizes measures nothing");
  for (const finding of envelope.data.findings) {
    assert.ok(typeof finding.size.basis === "string");
    assert.equal(finding.size.basis === "unknown", finding.size.bytes === undefined);
  }
});

test("disktop history reads the journal and validates against its schema", () => {
  const result = disktop(["history", "--json"]);
  const envelope = envelopeFrom(result, "history");

  assert.equal(result.status, 0);
  assert.ok(Array.isArray(envelope.data.records));
});
