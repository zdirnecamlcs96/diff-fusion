# Issues found (not fixed inline)

Bugs noticed while working on one plan PR that belong to another task.
Each entry names the PR or plan item expected to fix it.

## Rust orchestrator compares side views with `serde_json::Value` equality

- **Found in:** PR 2 (plan 1.2).
- **Where:** `core/src/application/orchestrator.rs`: `views.x != merged`
  (should we push?) and the echo check's value fallback (`*view == p.value`).
- **Problem:** `Value` equality treats `15` (integer) and `15.0` (float)
  as different. `Additive` returns floats, so the Rust cycle pushes a value
  that already matches, and the best-effort echo check misses a write that
  landed. The TS cycle does not have this problem, because JSON parsing
  drops the int/float tag. So the two runtimes can behave differently.
- **Status:** the orchestrator part is fixed in PR 6 (plan 1.6): it now
  compares with `compare_json`, because patches made the mismatch break
  `replayed_cycle_is_idempotent`. **Resolved in PR 9 (plan 1.9):**
  `compare_json` now compares numbers exactly (`5` = `5.0`, no epsilon).

## Rust e2e benchmark peaks at 3–4 GB of memory

- **Found in:** PR 15 (plan 5.2).
- **Where:** `cargo run --release --example bench_batch` (10,000 records of
  50 fields). `/usr/bin/time -l` confirms a 3.4 GB peak RSS for e2e-steady.
  The TS runner peaks at 0.5–1 GB on the same data.
- **Problem:** something in the Rust batch path or the in-memory adapters
  holds or copies far more than the records need (likely full clones per
  page in `TestMemoryAdapter::list_changed_since`, or per-run copies of
  every sync state). Not yet profiled.
- **Not fixed here:** PR 15 adds the measurement only. A memory task
  should profile it and add a memory gate.

## TS package root does not export the adapter-author API

- **Found in:** PR 10 (plan 2.1).
- **Where:** `sdk/typescript/src/index.ts` and `package.json` `exports`.
- **Problem:** the package root exports only `DiffFusion` and `SyncEngine`.
  `SystemPort`, `BatchSystemPort`, `Batched`, `ExternalRef`, `SyncError`, the
  conformance suites and `TestMemoryAdapter` are not reachable from
  `import ... from "diff-fusion"`. A third-party adapter cannot implement or
  test against the port without deep imports, which `exports` blocks.
- **Not fixed here:** out of scope for 2.1; it needs a decision on the
  public surface (a `./ports` subpath, or root exports).
