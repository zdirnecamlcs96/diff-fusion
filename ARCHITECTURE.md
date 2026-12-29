# diff-fusion architecture

> This document describes the Rust crate. File paths are relative to
> `core/` (e.g. `src/domain/…` means `core/src/domain/…`).

This file tells you where things live and how they fit together.

---

## Table of contents

- [§ 01 — The layer stack](#-01--the-layer-stack)
- [§ 02 — Module map](#-02--module-map)
- [§ 03 — The dependency rule](#-03--the-dependency-rule)
- [§ 04 — Data flow · the sync cycle](#-04--data-flow--the-sync-cycle)
- [§ 05 — Data flow · three-way diff](#-05--data-flow--three-way-diff)
- [§ 06 — Data flow · policy resolution](#-06--data-flow--policy-resolution)
- [§ 07 — The tiered policy stack](#-07--the-tiered-policy-stack)
- [§ 08 — Extension points](#-08--extension-points)
- [§ 09 — Non-negotiable invariants](#-09--non-negotiable-invariants)
- [§ 10 — Vocabulary](#-10--vocabulary)
- [§ 11 — Scaling: multiple systems and atomicity](#-11--scaling-multiple-systems-and-atomicity)

---

## § 01 — The layer stack

Clean Architecture in five concentric rings. Dependencies point inward.
Only the outermost ring changes per external system.

```mermaid
flowchart TB
  subgraph L1["Layer i · Domain (pure, no I/O)"]
    direction LR
    D1[error<br/>SyncError categories]
    D2[idempotency<br/>blake3 key function]
    D3[diff<br/>two-way + three-way]
    D4[json_path<br/>dotted paths]
  end

  subgraph L2["Layer ii · Application (use cases)"]
    direction LR
    A1[policy<br/>MergePolicy, PolicyMap, resolve]
    A2[batch_orchestrator<br/>many records per run]
    A3[orchestrator<br/>the 7-step cycle]
    A4[transform<br/>schema-driven CIF mapping]
  end

  subgraph L3["Layer iii · Ports (interfaces at the boundary)"]
    direction LR
    P1[port::SystemPort]
    P2[ancestor::AncestorStore]
    P3[escalation::EscalationQueue]
  end

  subgraph L4["Layer iv · Adapters (concrete implementations)"]
    direction LR
    AD1[adapters::test_memory]
    AD2[in-memory AncestorStore]
    AD3[in-memory EscalationQueue]
    AD4[(future: SQLite / Postgres / REST / SAP / ...)]
  end

  subgraph L5["Layer v · Drivers (entry points)"]
    direction LR
    DR1[facade<br/>Tier-0 detection API]
    DR2[cli / main<br/>binary]
  end

  L2 --> L1
  L2 --> L3
  L4 --> L3
  L4 --> L1
  L5 --> L2
  L5 --> L4
```

**The key architectural property:** `orchestrator` never imports from
`adapters`. The same cycle runs against `TestMemoryAdapter` (tests), a
future `SqliteAdapter`, or a real REST adapter — swapping backends does
not touch any application-layer code.

---

## § 02 — Module map

The directory mirrors the architecture. Each layer is its own
subdirectory; the `mod.rs` files document the layer's responsibility and
what it may depend on.

```
src/
├─ domain/              Pure computation, no I/O, no async
│  ├─ error.rs          SyncError { Transient, StaleWrite, Conflict }
│  ├─ idempotency.rs    hash(id + target + op + expect_version + payload) → [u8; 32]
│  ├─ compare.rs        Two-way JSON diff (inner primitive)
│  ├─ diff/
│  │  ├─ mod.rs
│  │  └─ three_way.rs   Changelog with per-field source: A|B|Both
│  └─ json_path.rs      Dotted path escaping
│
├─ application/         Use cases; depends on domain + ports
│  ├─ orchestrator.rs   Orchestrator, run_cycle_at, run_shadow
│  ├─ policy/
│  │  ├─ mod.rs         MergePolicy trait, PolicyMap, resolve()
│  │  ├─ owned_by.rs    Tier 1 · authoritative side
│  │  ├─ additive.rs    Tier 1 · counters
│  │  ├─ append.rs      Tier 1 · array concat
│  │  ├─ state_machine.rs   Tier 1 · enum transitions
│  │  ├─ escape_hatch.rs    LastWriteWins (mandatory reason)
│  │  ├─ invariants.rs  Tier 2 · post-merge predicates
│  │  ├─ structural.rs  Tier 3 · SetByKey collection merges
│  │  └─ declaration.rs Serde-ready policy declarations
│  ├─ batch_orchestrator.rs  Batch runs
│  ├─ decide.rs         Per-record and batch decisions
│  ├─ capture.rs        Snapshot for observers
│  └─ transform.rs      Schema-driven JSON → CIF
│
├─ ports/               Abstract interfaces at the boundary
│  ├─ system.rs         SystemPort, ExternalRef, Capabilities
│  ├─ ancestor.rs       AncestorStore trait + SyncState / Pending types
│  ├─ escalation.rs     EscalationQueue trait + item type
│  ├─ batch_system.rs   BatchSystemPort trait
│  ├─ conformance.rs    Contract checks for port implementations
│  ├─ observer.rs       Observer trait + Capture payload
│  └─ policy_store.rs   PolicyStore trait
│
├─ adapters/            Concrete port implementations
│  ├─ test_memory.rs          Reference SystemPort for tests
│  ├─ in_memory_ancestor.rs   InMemoryAncestorStore
│  ├─ in_memory_escalation.rs InMemoryEscalationQueue
│  ├─ in_memory_policy_store.rs InMemoryPolicyStore
│  ├─ filesystem_ancestor.rs  FilesystemAncestorStore (durable; JSON, or Ion via `Format`)
│  └─ ion_codec.rs            JSON ↔ Ion, typed by a CIF schema (feature `ion`)
│
├─ drivers/             User-facing entry points
│  ├─ sync_engine.rs    SyncEngine facade (Tier-1 API)
│  ├─ facade.rs         DiffFusion (Tier-0 detection-only API)
│  ├─ cli.rs            Clap argument parsing
│  ├─ wasm.rs           WASM kernel boundary driver
│  ├─ wasip1.rs         wasip1 kernel boundary driver
│  └─ wire.rs           JSON wire functions shared by both
│
├─ lib.rs               Module tree + crate-root re-exports
└─ main.rs              Binary entry point
```

The split between trait and in-memory implementation for `ancestor`
and `escalation` is deliberate: it keeps `ports/` a pure-interface
layer and relocates the reference impls to `adapters/` alongside any
future durable backends (SQLite, Postgres, SQS, etc.).

The crate-root `lib.rs` re-exports the most common symbols so users
can write `diff_fusion::SyncEngine` instead of
`diff_fusion::drivers::sync_engine::SyncEngine`. Full layer paths
remain the authoritative source of truth — the re-exports are
ergonomics, not canonical API.

`ports/policy_store.rs` and `application/policy/declaration.rs`
together own the policy-config format and its storage contract.
Extraction candidate: if a first real database adapter for
`PolicyStore` lands, or a second consumer needs the declaration
format, split this pair into its own workspace crate — same pattern
as `crates/observe` (one-way dependency, pulled back into `core` only
as a dev-dependency). Until that trigger, it stays in `core`; traits
cost nothing to keep close.

### Tests

```
tests/integration/
├─ transform_tests.rs            Schema-driven transformation
├─ compare_tests.rs              Two-way diff primitive
├─ end_to_end_tests.rs           Transform + compare facade flow
├─ contract_tests.rs             Shared SystemPort contract suite
├─ sync_cycle_tests.rs           Full orchestrator cycle
├─ sync_engine_facade_tests.rs   Public SyncEngine API (no internal types leak)
├─ partial_push_failure_tests.rs Self-healing under partial write failure
└─ filesystem_ancestor_tests.rs  Durable ancestor store (atomic writes, hashed paths)
```

The full suite (lib unit tests, the files in `tests/`, and doctests) must
report **0 failed, 0 ignored**. An ignored test is dead code — either fix
it or delete it.

---

## § 03 — The dependency rule

One rule, enforced by code review and by grep. **Inner layers never
import from outer layers.**

```mermaid
flowchart LR
  Drivers["drivers/<br/>sync_engine · facade · cli"]
  Adapters["adapters/<br/>test_memory · in_memory_ancestor · in_memory_escalation"]
  Ports["ports/<br/>system · ancestor · escalation"]
  App["application/<br/>policy · orchestrator · batch_orchestrator · decide · transform"]
  Domain["domain/<br/>error · idempotency · diff · compare · json_path"]

  Drivers --> App
  Drivers --> Adapters
  App --> Ports
  App --> Domain
  Adapters --> Ports
  Adapters --> Domain
  Ports --> Domain

  classDef inner fill:#c8e6c9,stroke:#2e7d32
  classDef app fill:#bbdefb,stroke:#1565c0
  classDef port fill:#ffe0b2,stroke:#e65100
  classDef outer fill:#f8bbd0,stroke:#ad1457
  class Domain inner
  class App app
  class Ports port
  class Adapters,Drivers outer
```

**The forbidden arrow:** any line from the domain or application rings
into an adapter module. If you see `use crate::adapters::…` inside
`src/application/orchestrator.rs` or `src/application/policy/…`, that is a bug — the port
abstraction exists precisely so the caller does not need that import.

**Current audit:** no forbidden imports. `orchestrator` reaches the
outside only through `Arc<dyn AncestorStore>`, `Arc<dyn EscalationQueue>`,
and the `SystemPort` trait bound.

---

## § 04 — Data flow · the sync cycle

One pass of `Orchestrator::run_cycle_at`.

```mermaid
flowchart TB
  Start([run_cycle_at]) --> S0

  subgraph S0["1 · ReadState (FIRST)"]
    L0[ancestor.get<br/>missing → bootstrap from side_a]
  end

  S0 --> S1

  subgraph S1["2 · ReadA / ReadB"]
    direction TB
    L1A[side_a.find_by_canonical_id] --> L1F[side_a.fetch]
    L1B[side_b.find_by_canonical_id] --> L1G[side_b.fetch]
  end

  S1 --> S2

  subgraph S2["3 · EchoCheck per pending write"]
    L2[was_applied key?<br/>None → value compare, best effort<br/>landed → base = value · dead → drop]
  end

  S2 --> S3

  subgraph S3["4 · Split diff + resolve"]
    L3[three_way_diff_split<br/>agreed, base_a, a, base_b, b]
    L3 --> L4[policy::resolve + invariants]
  end

  S3 --> C2{Conflicts?}
  C2 -->|yes| ESC[escalation.upsert<br/>→ Escalated]
  ESC --> StopNoWrite([return — state UNCHANGED])

  C2 -->|no| S5

  subgraph S5["5 · CommitDecision"]
    L5[agreed = merged · bases = read<br/>pending_x for each side ≠ merged<br/>unchanged → NoOp (a first cycle still stores the state)<br/>compare_and_put on seq · lost → StaleWrite]
  end

  S5 --> S6

  subgraph S6["6 · PushA / PushB"]
    L6[upsert pending value<br/>w/ expect_version + idempotency_key<br/>failure keeps pending_x]
  end

  S6 --> S7

  subgraph S7["7 · Confirm"]
    L7[base_x = saved value: confirmed or normalize·sent<br/>clear pending_x · compare_and_put<br/>skipped if seq moved]
  end

  S7 --> Synced([Synced { pushed_to }])

  classDef danger fill:#ffcdd2,stroke:#c62828
  class StopNoWrite,ESC danger
  classDef ok fill:#c8e6c9,stroke:#2e7d32
  class Synced,NoOp ok
```

**Ordering:**

1. Read the sync state, **then** both sides (reading the state last lets
   a concurrent commit slip in — `spec/tla`, `SyncCycle_StateLast`).
2. **Echo check.** For each pending write, ask the side whether its
   idempotency key was applied (`SystemPort::was_applied`). If the side
   cannot tell, compare its current value with the pushed value — best
   effort: a user edit equal to the pushed value is mistaken for the
   write. A landed write moves that side's base to the pushed value; a
   write whose asserted version is gone is dropped.
3. Split diff (`three_way_diff_split`) and resolve.
4. **Commit the decision** before pushing: `agreed` = result, bases = what
   was read, and a pending write for every side that differs from it.
5. Push each pending side. A failed push leaves its pending write.
6. On a confirmed push: that side's base = the value it **saved**
   (`UpsertOutcome::confirmed`, else `SystemPort::normalize` of the sent
   value), its pending write is cleared.

A push sends only the changed paths (`UpsertPayload::Patch`),
unless the adapter sets `wants_full_document`.

Bulk-capable adapters implement `BatchSystemPort`: positional
per-item results, a cursor taken at the start of each read, and
`RateLimited` for vendor-wide throttling. `Batched(port)` gives any
adapter one-call-per-record defaults. `TestMemoryAdapter` simulates batch
limits, latency and a rate limit on a virtual clock and counts API calls
for the benchmarks.

`decide_batch` is the kernel's batch entry point: one JSON
array in, one out, positional, with per-record errors. It equals the
single-record path (split diff → resolve → apply), checked by a proptest
and by `spec/vectors/decide-batch-vectors.json` in Rust, TS and Go.

Unresolved conflicts go to the escalation queue, one item per path,
deduplicated by a hash of the conflicting values.
`ConflictMode::BlockEntity` (default) blocks the entity;
`ConflictMode::BlockField` syncs the clean paths and leaves conflicted
paths at `agreed`. `resolve_escalation` applies a reviewer's choice on the
next cycle.

Each change is merged exactly once: a side's change is measured against
its own base, and a base moves only when that side is known to hold the
value. The cycle is model-checked in `spec/tla/SyncCycle.tla`; each step
in both orchestrators is tagged `// TLA+: <Action>`.

---

### Batch runs

`application/batchOrchestrator.ts` runs the same per-record rules over many
records: lease → collect → echo check → split diff + resolve per record →
one fenced
`compareAndPutMany` → chunked `upsertMany` → fenced confirm → checkpoint.
Each step carries a `// TLA+:` comment naming its action in
`SyncCycle.tla` or `BatchLease.tla`. The store gains `getMany`,
`compareAndPutMany(entries, fence)`, the lease methods
(`acquireLease`/`renewLease`/`releaseLease`, increasing fencing tokens) and
checkpoints. All of them are checked by `assertBatchStoreContract`.
`RateLimiter` is a port; `TokenBucketRateLimiter` is the default. Create,
link and delete add a link table (`getLinks`,
`compareAndPutLinks`, `assertLinkStoreContract`), `deleted` on listed
records, optional `BatchSystemPort.deleteMany` and `DeletePolicy`. The
create protocol is model-checked in `spec/tla/CreateLink.tla`. The Rust
port is `core/src/application/batch_orchestrator.rs`. The same store
methods are on the `AncestorStore` trait (with defaults that loop or
return `Unsupported`) and are checked by `assert_batch_store_contract` and
`assert_link_store_contract`. `spec/scenarios/*.json` runs in both
runtimes.


### Benchmarks

- `core/benches/kernel.rs` (criterion) and `sdk/golang/kernel/kernel_bench_test.go`
  time the kernel. `core/benches/data.rs` and `sdk/typescript/tests/bench/data.ts`
  generate the same seeded data.
- `core/examples/bench_batch.rs` and `sdk/typescript/tests/bench/e2e.ts` run
  e2e-steady, e2e-burst and e2e-flaky on `TestMemoryAdapter`'s virtual clock;
  `tests/bench/kernel.ts` runs the kernel scenarios and the decide-batch gate.
  Each writes `bench-results/<runtime>/<scenario>.json` with the commit and
  the machine. `tests/bench/profile.ts` and `core/examples/profile_decide.rs`
  give the stage breakdown in `docs/performance.md`.
- `.github/workflows/bench.yml` runs the TS kernel and both e2e runners on
  the PR and its base (criterion and Go benches stay local) and applies
  `scripts/bench-gate.mjs`. Numbers live in the artifact, not in
  code comments.

## § 05 — Data flow · three-way diff

`diff::three_way_diff(ancestor, a, b)` produces a `Changelog` where every
entry carries `source: A | B | Both`. This is the signal that makes
policy-based resolution possible; without it, reconciliation degrades to
timestamp tie-breaking.

```mermaid
flowchart LR
  A[ancestor]
  VA[view_a]
  VB[view_b]

  A --> D1[compare_json<br/>ancestor → a]
  VA --> D1
  A --> D2[compare_json<br/>ancestor → b]
  VB --> D2

  D1 --> MA[a_changes<br/>path → new_val]
  D2 --> MB[b_changes<br/>path → new_val]

  MA --> U[union of paths<br/>sorted<br/>inner changes may fold into<br/>an enclosing field]
  MB --> U

  U --> CLS{does the entry hold<br/>a change of a?<br/>of b?}
  CLS -->|a only| FC1[FieldChange<br/>source = A<br/>new_from_a = Some, new_from_b = None]
  CLS -->|b only| FC2[FieldChange<br/>source = B<br/>new_from_a = None, new_from_b = Some]
  CLS -->|both| FC3[FieldChange<br/>source = Both<br/>both new_from fields populated]

  FC1 --> CL[(Changelog)]
  FC2 --> CL
  FC3 --> CL
```

**Key property:** "Both" does *not* mean conflict. It means both sides
moved from the ancestor. The resolver decides whether the two values
happen to agree, or whether the change escalates.

**Implementation:** composes two existing `compare_json` calls. No
rewrite of the leaf-level comparison logic — the two-way primitive from
v0.1 is the inner step of the three-way operation.

---

## § 06 — Data flow · policy resolution

`policy::resolve(changelog, policy_map, ctx)` walks every `FieldChange`
and dispatches to the policy that applies to that path.

```mermaid
flowchart TB
  CL[(Changelog)] --> LOOP[for each FieldChange]

  LOOP --> LK{lookup: exact,<br/>else longest wildcard,<br/>else default}
  LK -->|none found| UNREG[no_policy conflict]
  LK -->|found| POL[policy.merge<br/>change, ctx]

  POL --> OUT{MergeOutcome}
  OUT -->|Resolved v| RES[resolved.push path, v]
  OUT -->|Conflict reason| CONF[conflicts.push UnresolvedConflict]

  UNREG --> CONF

  RES --> AGG[(Resolution)]
  CONF --> AGG

  AGG --> CHK{clean?}
  CHK -->|yes| APPLY[apply_resolution<br/>overlay onto ancestor]
  CHK -->|no| ESC[return unresolved → orchestrator<br/>routes to escalation queue]

  APPLY --> MERGED[(merged canonical)]
```

**Per-tier dispatch:**

- **Tier 1** policies (`OwnedBy`, `Additive`, `Append`, `StateMachine`)
  handle ~85% of field changes on their own. Most never return
  `Conflict`.
- **Tier 2** invariants run *after* Tier 1 produces a merged candidate.
  They check the result against rules about valid entity state ("closed
  POs don't accept more receipts"). A violation transforms the value
  or rejects it.
- **Tier 3** structural merges (`SetByKey`) apply at paths that are
  collections rather than scalars.
- **Escape hatch:** `LastWriteWins` is a Tier 1 policy structurally, but
  it lives in a separate `escape_hatch` module because it requires
  per-cycle timestamps and carries a mandatory `reason` field that
  surfaces in logs. It exists, but you have to spell out why you used it.

---

## § 07 — The tiered policy stack

```mermaid
flowchart TB
  subgraph T1["Tier 1 · Per-field strategies (~85% of fields)"]
    direction LR
    OB[OwnedBy<br/>authoritative side]
    AD[Additive<br/>numeric deltas]
    AP[Append<br/>array concat]
    SM[StateMachine<br/>allowed transitions]
  end

  subgraph T2["Tier 2 · Invariants (~10%)"]
    IV[Post-merge predicates<br/>e.g. 'closed → no-receive'<br/>Pass / Transform / Reject]
  end

  subgraph T3["Tier 3 · Structural (~3%)"]
    SK[SetByKey<br/>collection merges by identity<br/>onAdded / onRemoved / onBothChanged]
  end

  subgraph T4["Tier 4 · Custom (~2%)"]
    CR[Impl MergePolicy<br/>for your domain type]
  end

  subgraph ESC["Escape hatch"]
    LWW[LastWriteWins<br/>mandatory reason field<br/>— known anti-pattern at scale —]
  end

  T1 --> Cand[Candidate merged value]
  Cand --> T2
  T2 --> Cand2[Validated merged value]

  T3 --- T1
  T4 --- T1
```

**The discipline** — if you reach for Tier 4 (custom resolver) for more
than 5% of fields, stop and ask whether a new Tier 1 strategy should be
promoted. If a policy needs conditional logic, ask whether the canonical
model should be restructured so the rule becomes trivial.

**Growth guardrail** — `application/policy/` is already about a third
of the kernel by line count. A new merge-policy tier means: a new file
under `application/policy/`, golden vectors in `spec/vectors/`, and a
conformance vector-count bump in all three runtimes (Rust, TS, Go). If
any single policy file grows past ~700 lines (`structural.rs`, at about 950,
is already past it), split it into a submodule directory instead
of letting it keep growing.

---

## § 08 — Extension points

Three common "how do I add ___?" answers.

### Add a new external system (adapter)

1. Create `src/adapters/my_system.rs`.
2. Implement `SystemPort` — at minimum `system_type`, `capabilities`,
   `fetch`, `find_by_canonical_id`, `upsert`.
3. Declare `capabilities()` honestly: `Strong` only when the system
   rejects a stale version atomically with the write; a read-before-write
   check in the adapter is `Weak` (best effort); no check is `None`.
4. Implement bidirectional transformation (external ↔ canonical) inside
   the adapter — nothing above the port sees the external shape.
5. Wire it into `tests/integration/contract_tests.rs` by adding a driver:

   ```rust
   #[tokio::test]
   async fn my_adapter_passes_contract() {
       let adapter = MySystemAdapter::new(...);
       run_contract_suite(&adapter).await;
   }
   ```

   If the suite passes, the adapter is done. If not, the adapter is not
   done — fix the adapter, do not skip the test.

### Add a new merge policy

1. If a single field needs it → implement `MergePolicy` inline next to
   the schema (Tier 4). No new module.
2. If three or more fields need it → add `src/application/policy/my_strategy.rs` as
   a Tier 1 strategy. Re-export from `policy/mod.rs`.
3. Add a `MergePolicyRef` variant in `application/policy/declaration.rs` so the
   strategy can be declared in schema JSON.
4. Property-based tests for any declared properties (commutativity,
   idempotency).

### Add a persistent ancestor store or escalation queue

1. Create `src/adapters/my_store.rs` (adapters, not ports — the trait
   stays in `src/ports/`).
2. Implement `AncestorStore` or `EscalationQueue`.

### Capture a snapshot for analysis

The `Observer` trait in `ports::observer` accepts a single `Capture`
payload — both sides' canonical views (plus system names, version, and
the `(entity_type, canonical_id)` keys) for one entity at one point in
time. The trait carries no transport dependencies, so implementations
are free to log, ship over HTTP, or write to disk.

The capture path is decoupled from the reconciliation pipeline:
`application::capture::capture` snapshots both sides via `SystemPort`
without running diff/resolve/push. The orchestrator runs the pipeline
when called explicitly and is no longer involved in observation.

The `diff_fusion_observe` companion crate ships an `HttpObserver` that
POSTs the capture to any HTTP endpoint:

```rust
let observer: Arc<dyn Observer> = Arc::new(
    HttpObserver::new("http://localhost:3000", "demo-1"),
);
diff_fusion::application::capture::capture(&side_a, &side_b, "po", "PO-1", &*observer).await?;
```

See `examples/observe_demo.rs` for a full end-to-end run.

---

## § 09 — Non-negotiable invariants

These are load-bearing. If a PR breaks any of them, flag it.

The sync cycle and the batch lease are also model-checked with TLA+ in
[`spec/tla/`](spec/tla/README.md). Any change to the cycle, the
compare-and-swap commit or the lease updates those models in the same PR,
and the `TLA+` CI job must pass.

1. **The canonical core never imports from an adapter.** `orchestrator`,
   `policy`, `diff`, `idempotency`, `port`, `ancestor`, `escalation` do
   not import from `crate::adapters` outside tests.
2. **Nothing above the port layer branches on system identity.** A
   comparison like `if system_type == "netsuite"` outside
   `adapters/netsuite/` is an architectural leak — the caller should be
   asking the port a capability question instead.
3. **Last-write-wins is not a default.** It lives in
   `policy::escape_hatch` and requires a written `reason` at construction.
   Prefer `OwnedBy` (natural owner exists), `Additive` (counter),
   `StateMachine` (enum with transitions), or escalate. Reach for LWW
   only with explicit justification.
4. **A side's base moves only when that side is known to hold the
   value.** The decision is committed before pushing, with a pending
   write per stale side; the base moves on a confirmed push or a later
   echo check. Moving a base early makes the next cycle miss a change;
   never moving it makes the next cycle merge a change twice.
5. **Every push carries a deterministic idempotency key.**
   `hash(canonical_id + target_system + op + expect_version + payload)`.
   Non-deterministic keys (timestamps, random IDs) reintroduce the
   duplicate-record class of bug; leaving out the target or version makes
   an X → Y → X flip reuse a key and lose the third write.
6. **Every push uses optimistic concurrency.** `upsert` asserts the
   previous external version; mismatch → `StaleWrite` → restart cycle.
   Only a check the system makes atomically with the write is safe
   (`ConditionalWrites::Strong`). A read-before-write check in the adapter
   is best effort (`Weak`), and the orchestrator refuses shared fields on
   such a side unless `allow_best_effort_shared_fields` is set.

### Conflict taxonomy

Every [`UnresolvedConflict`][conflict] carries a `class` field classifying
its cause. Users can branch disposition per class (reject / escalate /
preserve-both — the Dropbox/Synology pattern):

| Class | Trigger |
|---|---|
| `NoPolicy` | No merge policy declared for the path — caller misconfiguration. |
| `PolicyConflict` | A Tier-1 policy ran and returned `MergeOutcome::Conflict` (illegal state transition, divergent `SetByKey` element, non-numeric Additive input). |
| `InvariantViolation` | Tier-1 produced a candidate, but a Tier-2 invariant rejected it. Tagged by the orchestrator, not the resolver. |

`FacadeConflict` (the user-facing summary) carries the same class so
code using `SyncEngine` can route conflicts without reaching into
internal types.

[conflict]: core/src/application/policy/mod.rs

### Partial failure

Pushes are not two-phase. If B's push fails after A accepted, the
decision is already committed with B's write pending and B's base
unchanged, so the retry merges each change once — for `Additive` and
`Append` too (`partial_push_failure_tests::*`). A lost
response (write landed, error returned) is caught by the echo check.

**Best-effort limit:** when a side cannot answer `was_applied`, the echo
check compares values. A user edit that equals the pushed value is then
taken for the write (`spec/tla`, `SyncCycle_EchoValue`). Adapters that can
look up idempotency keys should implement `was_applied`.

---

## § 10 — Vocabulary

These words are used consistently in code, tests, logs, and docs. When
writing code, prefer these over synonyms.

| Word | What it means | Not |
|---|---|---|
| **System** | An external source-of-truth (ERP, internal service) | "provider", "backend" |
| **Port** | The `SystemPort` trait (or `AncestorStore`, `EscalationQueue`) | "connector", "driver" |
| **Adapter** | A per-system implementation of the port | |
| **Canonical** | The library's internal representation — CIF | "normalized", "common", "unified" |
| **Sync state** | Per entity: `agreed`, `base_a`/`base_b`, pending writes per side (§ 04) | "ancestor" (pre-0.2), "baseline", "snapshot" |
| **Changelog** | The list of per-field changes after a three-way diff | "delta", "diff" |
| **Resolver** | `policy::resolve` — applies policies to a changelog | "merger" |
| **Escalation** | Routing unresolved conflicts to human review | "manual intervention", "fallback" |
| **Cycle** | One pass of read state → pull → echo check → diff → resolve → commit decision → push → confirm | |
| **Shadow mode** | Running a cycle without pushing or writing the sync state | "dry run" |

---

## § 11 — Scaling: multiple systems and atomicity

Two questions that come up repeatedly — "how many systems can this handle?"
and "what about concurrency?" — share one answer: **the library stays
pure, infrastructure does the rest**. This section documents the split so
it is reviewable, not just folklore.

### 11.1 More than two systems — hub-and-spoke through the CIF

A single `SyncEngine` cycle reconciles **two parties plus their shared
ancestor** (the "three" in three-way diff is `ancestor + A + B`, not three
systems). That is the unit of work, not a cap on total system count.

The CIF is a *canonical* format — every system's data converges there and
nowhere else. That means N-system topologies are hub-and-spoke, not mesh:

```
  System A ─┐
  System B ─┼─► CIF hub (ancestor store) ◄─── System D
  System C ─┘                             ◄─── System E
```

Each spoke is one `SyncEngine::builder(spoke_adapter, hub_adapter)` running
pairwise against the hub. Systems never meet each other directly.

**Cost of adding a system:**

| Change | Where |
|---|---|
| One `transformations.<name>` block mapping raw shape to CIF | Schema JSON (data, no code) |
| One `SystemPort` impl if the I/O shape is new (otherwise reuse) | `src/adapters/<name>.rs` |
| One more `SyncEngine` instance wiring the spoke to the hub | Composition root |
| **Nothing else** | Domain, policies, diff, orchestrator untouched |

Growth is O(1) per system. The N² pairwise-transformer explosion that would
come from systems talking to each other directly is what the CIF choice
averts.

### 11.2 What hub-and-spoke does NOT give you

The library cannot, today, atomically reconcile edits from three or more
systems in a single merge step. Concretely: the core types assume two new
sides and one ancestor.

```rust
MergeContext { system_a, system_b, first_sync }        // two labels
FieldChange  { old_value, new_from_a, new_from_b }     // two new values
SetByKey     { a_anchor, b_anchor,
               on_added_in_a, on_added_in_b,
               on_removed_in_a, on_removed_in_b, ... } // two-sided everywhere
three_way_diff(ancestor, a, b)                         // base + two sides
```

You resolve three systems by running three pairwise cycles against the
hub, not by merging three sides in one atomic shot. For "majority wins
across systems" semantics or "all must converge before commit," you would
have to generalise `FieldChange` to carry N new values and rewrite the
resolver. That work is **not scoped** today; see ROADMAP.md if it becomes
needed.

### 11.3 The library vs. infrastructure split

Concurrency — distributed locks, transactions, ordered queues — is a
deployment concern and is **deliberately outside the library**. Baking it
in would force one concurrency primitive on every user and fight any
infra that already provides serialisation guarantees.

**What the library owns (correctness, not concurrency):**

- Pure three-way diff, policy resolution, and push ordering.
- **Deterministic idempotency keys** (`src/domain/idempotency.rs`) —
  `hash(canonical_id + target_system + op + expect_version + payload)` — so
  infrastructure can dedupe
  replays without the library knowing how.
- **Decision-first commit order**: compute → commit the decision with
  pending writes → push to stale sides → move each base on confirmation.
  See § 09 invariant #4.
- **Port traits** (`SystemPort`, `AncestorStore`, `EscalationQueue`) that
  expose exactly the surface infrastructure needs to serialise correctly.

**What infrastructure owns:**

| Concern | Typical deployment solution |
|---|---|
| Only one sync cycle per entity at a time | Redis `SET NX` lock keyed by `entity:id`, or per-entity queue consumer (Kafka partition key, SQS FIFO group) |
| Stale-ancestor writes (two cycles race both push) | Optimistic concurrency inside `AncestorStore` — version column, CAS, `UPDATE ... WHERE version = ?` |
| Duplicate retries after network blips | Dedup on the library-provided idempotency key at the queue or the `SystemPort` |
| Cross-system atomicity on push | Saga / outbox pattern inside the `SystemPort` adapter |
| Rate limits, backoff, circuit breaking | `SystemPort` adapter wrapper |

### 11.4 The one concurrency rule the library does enforce

`AncestorStore::compare_and_put` **must be a serialisation point**: two successful
puts against the same `(entity_type, canonical_id)` with the same
"expected previous" version must not both win. The *implementation* (CAS,
lock, transaction, conditional write — whichever the backing store
offers) is the adapter's job.

In-memory and filesystem adapters satisfy this trivially on a single
node. A real multi-node deployment backs `AncestorStore` with
Postgres-with-version-column, DynamoDB conditional writes, or Redis with
CAS, and gets correctness for free.

### 11.5 Mental model

> **Library:** "Here is a pure merge and a stable idempotency key. You
> serialise the writes."
>
> **Infrastructure:** "Lock / version / queue / transaction — whichever
> matches my stack."

This is the same split the hexagonal design enforces throughout:
behaviour that varies per deployment (I/O, concurrency, persistence) sits
behind a port; behaviour that is invariant to deployment (diff semantics,
policy rules, idempotency derivation) sits in the core. Reviewers should
reject any PR that puts a distributed lock, a database transaction, or a
retry loop inside `domain/` or `application/`.

---

*Read `ROADMAP.md` for scope and `CONTRIBUTING.md` for the rules of the road
when working in the code.*
