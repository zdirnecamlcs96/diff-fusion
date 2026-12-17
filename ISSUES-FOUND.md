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
- **Expected fix:** plan 1.9 (exact comparison, "`5` vs `5.0` is not a
  change"). Use the kernel's comparison for both checks.
