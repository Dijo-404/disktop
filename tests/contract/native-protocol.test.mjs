import assert from "node:assert/strict";
import { test } from "node:test";
import { engine, request } from "../support/binary.mjs";
import { compileBundle } from "../support/schemas.mjs";

const schemas = compileBundle("schemas/native/v1");

test("the engine answers a handshake in the published shape and refuses unsafe request IDs", async () => {
  const session = engine();
  const unsafe = ["", "with space", "../../other", "a".repeat(129)];
  for (const id of unsafe) session.send(request("hello", id));
  session.send({ ...request("hello", "old-client"), protocolVersion: 2 });
  const hello = await session.complete("hello");
  const { code } = await session.close();
  assert.equal(code, 0);

  for (const event of session.events) {
    assert.ok(schemas.get("event")(event), `${JSON.stringify(event)}: ${JSON.stringify(schemas.get("event").errors)}`);
  }
  const refused = session.events.slice(0, unsafe.length);
  assert.deepEqual(refused.map((event) => event.error?.code), unsafe.map(() => "invalid-request-id"));
  assert.deepEqual(refused.map((event) => event.requestId), unsafe.map(() => null));
  assert.equal(session.events[unsafe.length].error.code, "unsupported-protocol-version");
  assert.ok(schemas.get("hello-result")(session.events.at(-1)), JSON.stringify(schemas.get("hello-result").errors));
  assert.equal(hello.platform, "linux");
});
