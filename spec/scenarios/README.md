# Shared scenarios (plan § 6.4)

Each `*.json` file is one scenario, written once and run by both
orchestrators' runtimes:

- Rust: `core/tests/scenario_tests.rs`
- TypeScript: `sdk/typescript/tests/integration/scenarios.test.ts`

Both use `TestMemoryAdapter` (`sys_a`, `sys_b`) and the in-memory store.

| Field | Meaning |
| --- | --- |
| `orchestrator` | `cycle` (single-record `Orchestrator`) or `batch` (`BatchOrchestrator`) |
| `policies` | A policy document (`spec/schema/policy-document.schema.json`) |
| `batchSize` | `maxBatchSize` of both sides (default 1) |
| `seed[]` | `{ id, a?, b?, state? }`: the record on each side, and the sync state's `agreed` |
| `steps[]` | Run in order (see below) |
| `final` | Per id: `a` / `b` (`null` = absent), `agreed`, `settled` (both sides equal `agreed`, nothing pending). `"*"` applies to every seeded id. |

Steps:

| `op` | Fields | Does |
| --- | --- | --- |
| `edit` | `side`, `id`, `set` | A user patch on one side |
| `failUpserts` / `timeoutUpserts` | `side`, `ids` | Inject a failure, or a write that lands and then times out |
| `clearFailures` | `side` | Remove injected failures |
| `delete` | `side`, `id` | A user deletes the record |
| `cycle` | `id`, `expect?` | One cycle; `expect` is `Synced`, `NoOp`, `Escalated` or `Error` |
| `concurrentCycles` | `id`, `expectSynced` | Two cycles at once; how many report `Synced` |
| `batch` | `expect?` | One `runBatch(ChangedSince)`; `expect` is a subset of the report (`seen`, `noop`, `synced`, `escalated`, `failed`) |

The `batch` expectations are the same in both runtimes, so the reports
match (plan § 3.5).
