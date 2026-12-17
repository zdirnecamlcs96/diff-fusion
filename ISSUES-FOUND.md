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
