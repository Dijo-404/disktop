export const MEBIBYTE = 1024 * 1024;
export const LARGE = Number(process.env.DISKTOP_BENCH_ENTRIES ?? 40_000);
export const OUTLASTS_PROGRESS_INTERVAL = 400_000;
export const PATIENCE = 30 * 60_000;
export const timingsAreBinding = process.env.DISKTOP_REQUIRE_RELEASE_BENCHMARK === "1";
