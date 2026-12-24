import { chmod, link, mkdir, mkdtemp, open, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

const PREFIX = "disktop-fixture-";
const SPARSE_BYTES = 1024 * 1024;

const removed = new WeakSet();

function assertSandbox(root) {
  const resolved = resolve(root);
  if (dirname(resolved) !== resolve(tmpdir()) || !basenameOf(resolved).startsWith(PREFIX)) {
    throw new Error(`${root} is not a Disktop fixture sandbox`);
  }
  return resolved;
}

function basenameOf(path) {
  return path.slice(path.lastIndexOf("/") + 1);
}

function sandboxCleanup(fixture, restoreUnreadable = false) {
  const originalRoot = fixture.root;
  return async () => {
    if (removed.has(fixture)) {
      throw new Error(`Fixture ${fixture.root} was already removed`);
    }
    if (fixture.root !== originalRoot) {
      throw new Error(`${fixture.root} is not a Disktop fixture sandbox created by this fixture`);
    }
    const resolved = assertSandbox(originalRoot);
    if (restoreUnreadable) {
      await chmod(join(resolved, "unreadable-directory"), 0o700).catch((error) => {
        if (error.code !== "ENOENT") throw error;
      });
    }
    await rm(resolved, { recursive: true, force: true });
    removed.add(fixture);
  };
}

async function sandbox() {
  return mkdtemp(join(tmpdir(), PREFIX));
}

function bytePath(root, nameBytes) {
  return Buffer.concat([Buffer.from(`${root}/`), Buffer.from(nameBytes)]);
}

export async function createStandardFixture() {
  const root = await sandbox();
  try {
    return await buildStandardFixture(root);
  } catch (error) {
    await restoreAndRemove(root);
    throw error;
  }
}

export async function restoreAndRemove(root) {
  await chmod(join(assertSandbox(root), "unreadable-directory"), 0o700).catch(() => undefined);
  await rm(assertSandbox(root), { recursive: true, force: true });
}

async function buildStandardFixture(root) {
  const manifest = [];
  const record = (name, path, extra = {}) => {
    manifest.push({ name, path, ...extra });
    return path;
  };

  const plain = join(root, "plain.txt");
  await writeFile(plain, "x".repeat(1024));
  record("plain-file", plain, { apparentBytes: 1024 });

  const sparse = join(root, "sparse.bin");
  const handle = await open(sparse, "w");
  try {
    await handle.truncate(SPARSE_BYTES);
  } finally {
    await handle.close();
  }
  record("sparse-file", sparse, { apparentBytes: SPARSE_BYTES });

  const original = join(root, "hardlink-original.bin");
  await writeFile(original, "shared bytes");
  const copy = join(root, "hardlink-copy.bin");
  await link(original, copy);
  record("hardlink-original", original, { linkCount: 2 });
  record("hardlink-copy", copy, { linkCount: 2 });

  await symlink(plain, join(root, "symlink-to-file"));
  record("symlink-to-file", join(root, "symlink-to-file"));
  await symlink(join(root, "does-not-exist"), join(root, "broken-symlink"));
  record("broken-symlink", join(root, "broken-symlink"));
  await symlink(join(root, "symlink-loop"), join(root, "symlink-loop"));
  record("symlink-loop", join(root, "symlink-loop"));

  await mkdir(join(root, "empty-directory"));
  record("empty-directory", join(root, "empty-directory"));

  const oddNames = [
    ["invalid-utf8-name", Buffer.from([0x62, 0x61, 0x64, 0x2d, 0xff, 0xfe, 0x2e, 0x62, 0x69, 0x6e])],
    ["newline-name", Buffer.from("first\nsecond.txt")],
    ["control-character-name", Buffer.from("escape\u001b[2Kname.txt")],
    ["emoji-name", Buffer.from("report \u{1F4C4}.txt")],
    ["long-name", Buffer.from("l".repeat(255))],
  ];
  for (const [name, nameBytes] of oddNames) {
    const path = bytePath(root, nameBytes);
    await writeFile(path, name);
    record(name, path);
  }

  let deep = root;
  for (let depth = 0; depth < 12; depth += 1) {
    deep = join(deep, `level-${depth}`);
    await mkdir(deep);
  }
  const leaf = join(deep, "leaf.txt");
  await writeFile(leaf, "bottom");
  record("deep-leaf", leaf, { depth: 12 });

  const unreadable = join(root, "unreadable-directory");
  await mkdir(unreadable);
  await writeFile(join(unreadable, "hidden.txt"), "unreachable");
  await chmod(unreadable, 0o000);
  record("unreadable-directory", unreadable, { enforced: process.getuid?.() !== 0 });

  const changing = join(root, "changing.txt");
  await writeFile(changing, "before");
  record("changing-file", changing);

  const fixture = { root, manifest };
  fixture.cleanup = sandboxCleanup(fixture, true);
  return fixture;
}

export const HOSTILE_NAMES = [
  ["formula", Buffer.from("=cmd|' /C calc'!A0")],
  ["formula-at", Buffer.from("@SUM(1+1)")],
  ["formula-plus", Buffer.from("+1+1")],
  ["formula-minus", Buffer.from("-2+3")],
  ["script", Buffer.from("<script>alert(1)</script>")],
  ["quoted", Buffer.from('"quoted", with a comma')],
  ["ampersand", Buffer.from("a&b<c>d'e&amp;")],
  ["newline", Buffer.from("first\nsecond\r\nthird")],
  ["escape", Buffer.from("\u001b[31mred\u001b[0m")],
  ["tab", Buffer.from("\t=1+1")],
  ["bidi", Buffer.concat([Buffer.from("invoice"), Buffer.from([0xe2, 0x80, 0xae]), Buffer.from("txt.exe")])],
  ["invalid-utf8", Buffer.from([0x62, 0x61, 0x64, 0x2d, 0xff, 0xfe, 0x2e, 0x62, 0x69, 0x6e])],
  ["emoji", Buffer.from("report \u{1F4C4}.txt")],
  ["formula-extension", Buffer.from("data.=1+1")],
  ["long", Buffer.from("l".repeat(255))],
];

export async function createHostileNameFixture() {
  const root = await sandbox();
  try {
    const manifest = [];
    const parent = bytePath(root, Buffer.from("<b>=HYPERLINK(\"x\")"));
    await mkdir(parent);
    for (const [index, [name, nameBytes]] of HOSTILE_NAMES.entries()) {
      const path = bytePath(root, nameBytes);
      await mkdir(path.subarray(0, path.lastIndexOf(0x2f)), { recursive: true });
      await writeFile(path, "x".repeat(4096 * (index + 1)));
      manifest.push({ name, path, bytes: Buffer.from(path) });
    }
    const nested = Buffer.concat([parent, Buffer.from("/"), Buffer.from("inner <i>&amp;<i>.log")]);
    await writeFile(nested, "y".repeat(8192));
    manifest.push({ name: "nested", path: nested, bytes: Buffer.from(nested) });
    manifest.push({ name: "hostile-directory", path: parent, bytes: Buffer.from(parent) });

    const fixture = { root, manifest };
    fixture.cleanup = sandboxCleanup(fixture);
    return fixture;
  } catch (error) {
    await rm(assertSandbox(root), { recursive: true, force: true });
    throw error;
  }
}

export async function createLargeFixture({ entries, fanOut = 256, bytesPerFile = 0 }) {
  if (!Number.isSafeInteger(entries) || entries < 1) {
    throw new RangeError("entries must be a positive integer");
  }
  if (!Number.isSafeInteger(fanOut) || fanOut < 1) {
    throw new RangeError("fanOut must be a positive integer");
  }
  if (!Number.isSafeInteger(bytesPerFile) || bytesPerFile < 0) {
    throw new RangeError("bytesPerFile must be a nonnegative integer");
  }
  const payload = bytesPerFile === 0 ? "" : "d".repeat(bytesPerFile);
  const root = await sandbox();
  try {
    let created = 0;
    for (let bucket = 0; created < entries; bucket += 1) {
      const directory = join(root, `bucket-${bucket}`);
      await mkdir(directory);
      const batch = Math.min(fanOut, entries - created);
      for (let index = 0; index < batch; index += 1) {
        await writeFile(join(directory, `file-${index}.bin`), payload);
        created += 1;
      }
    }
    const fixture = { root, entryCount: created, bytesPerFile };
    fixture.cleanup = sandboxCleanup(fixture);
    return fixture;
  } catch (error) {
    await rm(assertSandbox(root), { recursive: true, force: true });
    throw error;
  }
}

async function sizedFile(path, bytes) {
  await mkdir(dirname(path), { recursive: true });
  await writeFile(path, "c".repeat(bytes));
}

export async function createActionTree(home) {
  const resolved = resolve(home);
  if (dirname(resolved) !== resolve(tmpdir())) {
    throw new Error(`${home} is not a throwaway home directory`);
  }

  const cache = join(resolved, ".cache", "pip");
  await sizedFile(join(cache, "wheel.bin"), 4096);
  await sizedFile(join(cache, "http", "deep", "entry.bin"), 2048);

  const artifacts = join(resolved, "projects", "api", "node_modules");
  await sizedFile(join(artifacts, "left-pad", "index.js"), 512);

  const single = join(resolved, "projects", "notes.log");
  await sizedFile(single, 8192);

  const oddName = Buffer.from([0x6f, 0x64, 0x64, 0xff, 0xfe, 0x2e, 0x62, 0x69, 0x6e]);
  const odd = Buffer.concat([Buffer.from(`${join(resolved, "projects")}/`), oddName]);
  await writeFile(odd, "x".repeat(1024));

  const linked = join(resolved, "keep-me.bin");
  await sizedFile(linked, 256);
  const holder = join(resolved, "projects", "holder");
  await mkdir(holder, { recursive: true });
  await symlink(linked, join(holder, "alias"));

  await mkdir(join(resolved, "projects", "empty"), { recursive: true });
  await symlink(join(resolved, "projects", "nowhere"), join(resolved, "projects", "dangling"));

  const pictures = join(resolved, "pictures");
  const copies = join(resolved, "pictures", "copies");
  await mkdir(copies, { recursive: true });
  const content = Buffer.alloc(200_000, 0x41);
  const decoy = Buffer.alloc(200_000, 0x42);
  const original = join(pictures, "trip.bin");
  const copy = join(copies, "trip.bin");
  await writeFile(original, content);
  await writeFile(copy, content);
  await writeFile(join(pictures, "other.bin"), decoy);
  const secondName = join(pictures, "trip-again.bin");
  await link(original, secondName);

  return {
    home: resolved,
    cache,
    artifacts,
    single,
    odd,
    holder,
    linked,
    duplicates: { root: pictures, original, copy, secondName },
  };
}
