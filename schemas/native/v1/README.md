# Engine protocol schemas, version 1

These files are the normative wire contract between `disktop` and its engine, the same
executable started as `disktop __engine`. `request.json` is one line of the engine's stdin,
`event.json` one line of its stdout, `common.json` the shared definitions, and each
`*-result.json` the completion shape of one operation. "Helper" in a description means the
engine.

- Wherever a path argument is specified, it is base64 raw bytes. A display string is not
  a valid value for one, so a target can never be reconstructed from sanitized text.
- Device and inode numbers, byte sizes, and nanosecond timestamps are base-10 strings,
  outside the range where a JSON number would round.
- A mutation carries the reviewed `planId` and, per target, the
  `{device, inode, mountId, kind, apparentBytes, modifiedNanoseconds}` the plan observed;
  there is no valid shape without both.
- `scan` has no option to follow symlinks, because it never does. A result with
  `complete: false` is invalid unless it carries at least one warning, so a partial scan
  cannot be read as a short one.
- `administrator` on a scan request and its result says whether that scan had
  administrator access; absent means it did not. Such a scan runs in an engine started
  with `--reader`, which can read every directory, writes as the ordinary user, and
  accepts only `hello`, `scan`, and `cancel`. Only a client that already runs as root
  sends the field, because the engine it starts is not a reader.
- `query-index` returns one bounded page of index rows plus an optional opaque cursor and
  optional totals per extension and per owner, at most 64 of each. There is no request
  shape that asks for the whole tree.
- Requests and events are closed to unknown fields, and `requestId` is restricted to an
  alphabet that is safe to echo into logs. It is null only on an event the engine could
  not correlate.
- An operation outside the enum is refused with `unknown-operation`.

`tests/contract/native-schema.test.mjs` validates the examples and
`tests/integration/native.test.mjs` validates the real engine's output.
