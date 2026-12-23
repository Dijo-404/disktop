import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { configure, disktop, envelope, temporaryDirectory } from "../support/binary.mjs";

async function sizedDirectory(home, path, files, bytes) {
  const directory = join(home, path);
  await mkdir(directory, { recursive: true });
  for (let index = 0; index < files; index += 1) {
    await writeFile(join(directory, `file-${index}.bin`), "d".repeat(bytes));
  }
}

function sizeOf(clean, id) {
  const finding = clean.data.findings.find((entry) => entry.id === id);
  assert.ok(finding, `${id} was not found`);
  return finding.size;
}

test("two caches are measured in one pass, in proportion to what they hold", async () => {
  const home = temporaryDirectory();
  await sizedDirectory(home, ".cache/pip", 4, 4096);
  await sizedDirectory(home, ".cache/yarn", 64, 4096);
  const clean = envelope(disktop(home, ["clean", "--json"]), "clean");
  const small = sizeOf(clean, "cache.language:pip");
  const large = sizeOf(clean, "cache.language:yarn-classic");
  assert.deepEqual([small.basis, large.basis], ["measured-allocated", "measured-allocated"]);
  assert.ok(BigInt(small.bytes) > 0n);
  assert.ok(BigInt(large.bytes) > BigInt(small.bytes) * 8n, `${large.bytes} should dwarf ${small.bytes}`);
});

test("a directory of hundreds of empty files is measured, however its row ties with theirs", async () => {
  const home = temporaryDirectory();
  await sizedDirectory(home, ".cache/pip", 300, 0);
  const size = sizeOf(envelope(disktop(home, ["clean", "--json"]), "clean"), "cache.language:pip");
  assert.equal(size.basis, "measured-allocated", size.explanation);
  assert.match(size.bytes, /^\d+$/);
});

test("a cache holding names that are not UTF-8 is measured from its bytes", async () => {
  const home = temporaryDirectory();
  await sizedDirectory(home, ".cache/pip", 1, 1024);
  const odd = Buffer.concat([Buffer.from(join(home, ".cache/pip/ca")), Buffer.from([0xff, 0xfe])]);
  await mkdir(odd);
  await writeFile(Buffer.concat([odd, Buffer.from("/payload.bin")]), "p".repeat(1024 * 1024));
  const size = sizeOf(envelope(disktop(home, ["clean", "--json"]), "clean"), "cache.language:pip");
  assert.equal(size.basis, "measured-allocated", size.explanation);
  assert.ok(BigInt(size.bytes) >= 1024n * 1024n, size.bytes);
});

test("measuring findings never pushes a person's own scan out of the index", async () => {
  const home = temporaryDirectory();
  const cache = join(home, ".cache");
  await sizedDirectory(home, ".cache/pip/http", 1, 100_000);
  configure(home, "[scan]\nkeep_scans = 1\n");
  const scanned = envelope(disktop(home, ["scan", cache, "--json"]), "scan");
  assert.equal(scanned.status, "complete", JSON.stringify(scanned.error ?? scanned.warnings));

  for (let round = 0; round < 2; round += 1) {
    const clean = envelope(disktop(home, ["clean", "--json"]), "clean");
    assert.equal(sizeOf(clean, "cache.language:pip").basis, "measured-allocated");
  }

  const explored = envelope(disktop(home, ["explore", cache, "--json"]), "explore");
  assert.equal(explored.data.scanId, scanned.data.scanId);
});
