import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { test } from "node:test";
import { BINARY, disktop as run, isolated, temporaryDirectory, validated } from "../support/binary.mjs";

const home = temporaryDirectory();
const disktop = (args) => run(home, args);

function envelopeFrom(result) {
  assert.notEqual(result.stdout.trim(), "", `no stdout; stderr was: ${result.stderr}`);
  return JSON.parse(result.stdout);
}

const validate = (schema, document) => validated(document, schema);

test("a refused command still emits a schema-valid error envelope on stdout", () => {
  const result = disktop(["report", "--format", "json", "--json"]);
  const envelope = envelopeFrom(result);
  validate("error", envelope);
  validate("report", envelope);
  assert.equal(result.status, 2);
  assert.equal(envelope.error.code, "invalid-input");
});

test("disktop report describes this machine as a document that validates", () => {
  const result = disktop(["report", "--format", "json"]);
  assert.ok([0, 3].includes(result.status), `unexpected exit ${result.status}: ${result.stderr}`);
  const document = JSON.parse(result.stdout);
  validate("report-document", document);
  assert.deepEqual(document.sections, ["capacity"]);
  assert.equal(document.status === "complete", result.status === 0);
  assert.ok(document.capacity.filesystems.length > 0);
});

test("disktop completion prints a script its shell accepts", () => {
  const result = disktop(["completion", "bash"]);
  assert.equal(result.status, 0);
  assert.equal(result.stderr, "");
  const check = spawnSync("bash", ["-n"], { input: result.stdout, encoding: "utf8" });
  assert.equal(check.status, 0, check.stderr);
});

test("text output stays usable when stdout is a pipe rather than a terminal", () => {
  const result = disktop([]);
  assert.ok([0, 3].includes(result.status));
  assert.match(result.stdout, /Mount\s+Type/);
});

test("disktop clean plan refuses a protected path without touching it", () => {
  const result = disktop(["clean", "plan", "--path", "/etc/passwd", "--json"]);
  const envelope = envelopeFrom(result);

  assert.equal(result.status, 2);
  assert.equal(envelope.error.code, "protected-path");
  assert.ok(existsSync("/etc/passwd"), "nothing was changed");
});

test("disktop clean apply refuses a plan nobody reviewed", () => {
  const result = disktop(["clean", "apply", "plan-does-not-exist", "--yes", "--json"]);
  const envelope = envelopeFrom(result);

  assert.equal(result.status, 2);
  assert.equal(envelope.error.code, "invalid-plan");
});

function withClosedStdout(args) {
  return new Promise((resolve, reject) => {
    const child = spawn(BINARY, args, {
      stdio: ["ignore", "pipe", "pipe"],
      env: isolated(home),
    });
    child.stdout.destroy();
    let stderr = "";
    child.stderr.setEncoding("utf8").on("data", (chunk) => {
      stderr += chunk;
    });
    child.on("error", reject);
    child.on("close", (status, signal) => resolve({ status, signal, stderr }));
  });
}

test("a reader that leaves early gets no stack trace and no alert-reached status", async () => {
  for (const [args, statuses] of [
    [["--help"], [0]],
    [["devices"], [0, 3]],
    [["history", "--json"], [0]],
  ]) {
    const result = await withClosedStdout(args);
    assert.equal(result.signal, null, `${args.join(" ")} was killed by ${result.signal}`);
    assert.ok(statuses.includes(result.status), `${args.join(" ")} exited ${result.status}: ${result.stderr}`);
    assert.doesNotMatch(result.stderr, /EPIPE|Broken pipe|panicked/, `${args.join(" ")} printed a trace`);
  }
});

test("a real `| head -1` pipeline reports no broken-pipe error", () => {
  const result = spawnSync("sh", ["-c", `'${BINARY}' devices | head -1 >/dev/null; '${BINARY}' --help | head -1 >/dev/null`], {
    encoding: "utf8",
    env: isolated(home),
  });
  assert.equal(result.error, undefined);
  assert.equal(result.status, 0);
  assert.doesNotMatch(result.stderr, /EPIPE|Broken pipe|panicked/);
  assert.equal(result.stderr.replace(/^warning: [a-z0-9-]+: .*\n/gm, ""), "", "only inventory warnings may reach stderr");
});

test("help and version answer without building any service", () => {
  const env = { ...process.env, HOME: "relative-home", NO_COLOR: "1" };
  for (const args of [["--help"], ["--version"], ["scan", "--help"]]) {
    const result = spawnSync(BINARY, args, { encoding: "utf8", env });
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stderr, "");
  }
  for (const HOME of ["relative-home", ""]) {
    const refused = spawnSync(BINARY, ["devices"], { encoding: "utf8", env: { ...env, HOME } });
    assert.equal(refused.status, 2, "a real command still refuses, which is what makes the check above meaningful");
    assert.match(refused.stderr, /absolute home directory/);
  }
});

test("an invalid argument exits 2 with the reason on stderr and nothing on stdout", () => {
  for (const args of [["devices", "--bogus"], ["wipe-everything"], ["history", "--limit"], ["devices", "--units", "furlongs"]]) {
    const result = disktop(args);
    assert.equal(result.status, 2, args.join(" "));
    assert.equal(result.stdout, "", args.join(" "));
    assert.notEqual(result.stderr.trim(), "", args.join(" "));
    assert.doesNotMatch(result.stderr, /panicked/);
  }
  const json = disktop(["devices", "--bogus", "--json"]);
  assert.equal(json.status, 2);
  validate("error", JSON.parse(json.stdout));
});

test("an argument that is not UTF-8 is refused before anything is scanned or planned", () => {
  const result = spawnSync("sh", ["-c", `'${BINARY}' scan "$(printf 'dir\\377')"`], {
    encoding: "utf8",
    env: isolated(home),
  });
  assert.equal(result.status, 2, result.stderr);
  assert.equal(result.stdout, "");
  assert.match(result.stderr, /not valid UTF-8/);
});
