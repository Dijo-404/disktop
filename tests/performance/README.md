# Performance tests

They measure the budget recorded in
[ADR 0002](../../docs/adr/0002-native-helper-and-index.md). `npm run test:performance` uses
a 40,000-entry tree; `npm run bench` uses a release build and a million entries
(`DISKTOP_BENCH_ENTRIES=1000000`). Timings are binding only there.

- `scan-memory`: the command's own peak memory stays under 64 MiB and does not grow with the
  tree, one `explore` page is timed end to end, and the engine reports progress early and
  stays under its own memory budget.
- `browse`: one directory with half the entries is paged in every order; the median page
  stays under 50 ms and the engine's memory does not grow with pages.
- `duplicates`: one size class of up to 100,000 files is hashed and reviewed repeatedly in
  bounded memory and descriptors.
- `tui-memory`: 30,000 keys over a long listing leave the full-screen session's memory where
  it was.

Record the machine, its filesystem, and the entry count beside any figure you quote.
