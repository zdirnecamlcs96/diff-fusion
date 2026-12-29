---
layout: default
title: Concepts
nav_order: 3
---

# Concepts

The domain model, end to end — what each term means and where it lives in
the code.

## Vocabulary

These words are used consistently in code, tests, logs, and docs. Prefer
them over synonyms when talking about the library.

| Word | What it means | Not |
|---|---|---|
| **System** | An external source-of-truth (ERP, internal service) | "provider", "backend" |
| **Port** | The `SystemPort` trait (or `AncestorStore`, `EscalationQueue`) | "connector", "driver" |
| **Adapter** | A per-system implementation of the port | |
| **Canonical** | The library's internal representation — CIF | "normalized", "common", "unified" |
| **Sync state** | Per entity: `agreed` (last decision), `base_a`/`base_b` (each side's value already in `agreed`), pending writes per side | "ancestor" (pre-0.2), "baseline", "snapshot" |
| **Changelog** | The list of per-field changes after a three-way diff | "delta", "diff" |
| **Resolver** | `policy::resolve` — applies policies to a changelog | "merger" |
| **Escalation** | Routing unresolved conflicts to human review | "manual intervention", "fallback" |
| **Cycle** | One pass of read state → pull → echo check → diff → resolve → commit decision → push → confirm | |
| **Shadow mode** | Running a cycle without pushing or writing the sync state | "dry run" |

## CIF

Integrating *n* systems pairwise needs n(n-1)/2 transformers, and every
new system means touching every existing one. Transforming each system to
a Common Intermediate Format (CIF) instead needs only *n* transformers —
one per system, in and out — and adding a system is one new transformer,
not a wave of edits across every pair. The CIF also isolates the merge
engine from source-system quirks entirely: nothing above the transform
step sees a system's native shape.

## Three-way diff

Every cycle compares three states, not two: the stored ancestor
(last-known-reconciled), side A's current view, and side B's current
view. `three_way_diff(ancestor, a, b)` (`core/src/domain/diff/three_way.rs`)
produces a `Changelog` where every entry is a `FieldChange` carrying a
`source: ChangeSource::A | B | Both`.

`source: Both` does **not** mean conflict — it means both sides moved from
the ancestor since the last cycle. The resolver decides whether the two
new values happen to agree or actually need a policy to reconcile. Without
the ancestor, there is no way to tell "A changed" from "both changed", and
reconciliation degrades to timestamp tie-breaking.

The orchestrator calls `three_way_diff_split(agreed, base_a, a, base_b,
b)`: each side is diffed against **its own base** (the last value of that
side already reflected in `agreed`). `old_value` is `agreed`; a
`FieldChange` also carries `base_from_a` / `base_from_b` when that side's
base differs from `agreed`, and every policy measures the side's change
from it (`Additive`: `agreed + (a − base_a) + (b − base_b)`). The classic
`three_way_diff(anc, a, b)` is `three_way_diff_split(anc, anc, a, anc, b)`.

## Sync state

The `AncestorStore` port (`core/src/ports/ancestor.rs`) holds one
`SyncState` per `(entity_type, canonical_id)`:

| Field | Meaning |
|---|---|
| `agreed` | The last merged decision |
| `base_a`, `base_b` | The last value of each side already reflected in `agreed` |
| `pending_a`, `pending_b` | Writes decided but not yet confirmed (value, idempotency key, expected version) |
| `version_a`, `version_b` | Side versions seen when the state was written |
| `seq` | Incremented on every write |

A single ancestor could not record that one side's change was merged while
the push to the other side failed, so a retry merged it again (an
`Additive` 10 → 15 became 18). Pre-0.2 entries read as a settled state
(`agreed = base_a = base_b = canonical`); `FilesystemAncestorStore::
migrate_legacy_files` rewrites old files. Two shipped implementations:
`InMemoryAncestorStore` (tests, ephemeral) and `FilesystemAncestorStore`
(durable, atomic JSON-file writes, `adapters::filesystem_ancestor`).

Writes go through `compare_and_put(key, expected_seq, state)`:
the write happens only if the stored `seq` still equals
`expected_seq` (`None` = must not exist), else `Conflict`. Two cycles on
one entity cannot both commit; the loser's cycle fails with `StaleWrite`
before pushing anything, and a retry converges. The in-memory store uses
a mutex; the filesystem store takes an exclusive `<file>.json.lock`, so it
is **single-host only**. `ports::conformance::assert_ancestor_store_contract`
checks any store against this contract.

**Ion files (optional).** The filesystem store can write Amazon
Ion text or binary instead of JSON: `with_format(Format::IonBinary)` in
Rust (feature `ion`), `FilesystemAncestorStore.open(dir, { format:
"IonBinary" })` in TypeScript (optional peer dependency `ion-js`). Ion
keeps exact decimals, timestamps and typed nulls in storage; the kernel,
the wasm boundary and the vectors stay JSON. With a CIF schema
(`with_cif_schema` / `cifSchemas`), record fields typed `decimal` or
`datetime` become Ion decimals and timestamps, and nulls become typed
nulls (`null.decimal`). A string converts only if Ion prints it back
unchanged (`-?digits.digits` decimals, timestamps with UTC as `Z`);
anything else stays a string, so no digits are lost and no date is
guessed. File names keep `.json`, and reads accept every format, so a
store can switch format safely; `convert_files` / `convertFiles` or
`diff-fusion store-convert <dir> --to ion-binary` rewrites the existing
files. Files written by either runtime read back the same in the other
(`spec/fixtures/ion-store`).

**First sync.** An entity with no stored state has no agreed document, so
the orchestrators use side A's document as `agreed` and as both bases, and
set `first_sync` in the merge context. A keyed array (`set_by_key`) then
merges the two sides with no agreed rows:

- Every row of either side is an addition, kept when `on_added_in_a` or
  `on_added_in_b` is `Include`. No row is read as removed. A side that does
  not hold the array holds no rows. If a side lacks the object around the
  array, the change is at that object and its policy decides.
- Rows of the two sides match by B's anchor field, else by the identity
  fields. A matched pair becomes one row: the fields of A's row, with each
  field that B's row holds taken from B. Nested keyed arrays merge the same
  way. A's rows come first, then the rows only B holds.
- `on_both_changed`, `on_removed_in_a`, `on_removed_in_b` and
  `field_owner` are not used. Missing or duplicate
  identities are a conflict.

A first cycle that ends without a conflict stores a state, also when it
changes nothing, so a row removed later is removed on the other side. With
`BlockEntity` a conflict stores nothing. With `BlockField` a conflict at a
keyed array, or at an object that holds one, also stores nothing and the
cycle is `Escalated`, so the next cycle is a first sync again; a conflict at
another field blocks only that field.

A missing array is not a conflict. An agreed document or a side's base that
does not hold the array (the key is missing or `null`) holds no rows, on a
first sync and later. When no side holds the array either, the result is
`null` and no array is written. A side that turns an existing array into `null`,
or drops its key, is a conflict.

## Merge policies

Per-field strategies, dispatched by path from a `Changelog` entry. Most
fields never need anything past Tier 1.

- **Tier 1 (~85% of fields)** — declarative strategies: `OwnedBy` (one
  side is authoritative), `Additive` (numeric deltas accumulate),
  `Append` (array concatenation), `StateMachine` (enum transitions,
  illegal moves rejected).
- **Tier 2 (~10%)** — invariants: post-merge predicates that validate or
  transform a Tier-1 candidate (e.g. "a closed PO can't accept more
  receipts").
- **Tier 3 (~3%)** — structural: `SetByKey` merges collections by a
  stable per-side identity key, with `OnAdded` / `OnRemoved` /
  `OnBothChanged` hooks.
- **Tier 4 (~2%)** — custom: implement `MergePolicy` directly for a field
  that doesn't fit the above. If more than 5% of fields land here, that's
  a signal a new Tier 1 strategy should be promoted instead.

**Keyed arrays.** `set_by_key` matches a row to the agreed row by the
side's anchor field, else by its identity fields.

- **`Union` merges field by field.** For a row that both sides changed in
  different ways, each field that is not named in `nested` is decided on
  its own against the agreed row. A side changed a field when it holds a
  value that differs from the agreed one. `null` is a value. If one side
  changed the field, its value is used. If both did, the value of the
  `field_owner` (`A` by default) wins. If neither did, the agreed value
  stays. A field that a side's row does not hold is not a change, so such
  a row keeps every field. If only one side changed the row, or both hold
  the same row, that row is taken whole, and a field it does not hold is
  removed. A side whose own base differs from `agreed` is first rebased:
  its changes since that base are applied to the agreed rows with the same
  policy, so a field that `agreed` and the side both changed since that
  base counts as changed by both, with `agreed` in the place of the other
  side.
  A nested array that a side's row does not hold is not a change either. A
  nested `null` where the agreed row holds nested rows, or a nested value of
  another type, is a conflict.
- **`OwnedByA` and `OwnedByB` name the owner of the row.** When both sides
  changed or added a row, the owner's whole row wins, with its nested rows and
  without a conflict: the other side's edits to it, and nested rows it added,
  are dropped. A row that only the other side added, changed or removed is
  still taken from that side. If one system owns the whole array, use
  `owned_by`: every change of the other side is then rejected.
- **`on_both_added` says whether `Union` may combine two added rows.** When both
  sides added a row with the same identity and different content, only you know
  whether that is one row. With a business key such as `sku` it is; with a
  position such as a line number it is two. `Escalate` (default) reports a
  conflict. `Merge` combines them. Rows that share an anchor value (other than
  `""`, `0` or an identity field), or that differ only in their anchor fields,
  are always one row. A nested policy has its own `on_both_added`. With
  `OwnedByA` and `OwnedByB` the owner's row wins, so the option is not used.
- **A replaced row matches by identity.** If B deletes the row on line 1 and
  adds another one there while A edits the old row, the two count as one row
  that both sides changed. `Escalate` reports a conflict and the owner's row
  wins, but `Union` mixes the two rows. If both sides replaced the row, `Union`
  keeps only one of the new rows, without a conflict. The same happens when rows have no
  anchor value of their own and one side inserts a row on top. If the identity
  is a position, use `Escalate` or an owner, not `Union`.
- **Identity is required.** When a side changed the array, each of its
  rows, and each row of its nested keyed arrays, must hold every identity
  field with a value other than `null`. Otherwise the change is a
  conflict.
- **Identities are unique.** Two rows with the same identity in one of
  those arrays are a conflict. So are two rows with one identity in the
  merged array, for example when B moves a row to line 3 and A adds a line 3.
- **The anchor decides first.** A row whose identity belongs to an agreed row
  that another row already matched by its anchor is a new row. So a row
  inserted on top, which renumbers the rows below it, is kept. Two rows of a
  side with the anchor of one agreed row are a conflict. An anchor value that
  several agreed rows share, such as `""`, matches none of them; those rows
  match by identity.
- **A field inside a row has no owner of its own.** The diff reports a
  keyed array as one change at the array's path, so only the entry for
  that path is looked up. An entry for a path inside a row is never used.
  The row merge above decides every field of a row: `on_both_changed`
  names the owner of the row, and `Union` with `field_owner`
  picks one side for every field that both changed. A field that one
  system must own belongs outside the array.

**`StateMachine` sees only the start and the end.** A side that made two
allowed moves between two syncs (`draft → open → closed`) shows up as
`draft → closed`, which is rejected unless that pair is declared too.
Declare every start/end pair one sync may observe.

**An exact entry applies to one field path.** An entry for `supplier`
decides only a change reported at `supplier` itself, which carries the
whole value. It does not decide a change at `supplier.name`. An entry
of the form `<path>.*` is a wildcard entry: `supplier.*` applies to
`supplier` and to every path inside it, at any depth, including fields
that are not known in advance.

**Lookup order.** The policy for a path that the diff reports is the
exact entry, else the wildcard entry with the longest prefix, else
`default`. If there is none, the change is a `NoPolicy` conflict that
names the path.

```text
supplier.*          -> erp        every other path inside supplier
supplier.name       -> inventory  an exact entry beats a wildcard
supplier.address.*  -> inventory  a longer wildcard beats a shorter one
```

**`*` is a wildcard only as the last segment, after a path that is not
empty.** `*` alone is an exact entry for a top-level field named `*`,
and `.*` is an exact entry too; use `default` to cover everything else.
A nested field that is really named `*` is written `supplier.\*` when it
is the last segment of the key. In any other position `*` is an ordinary
name and is written as it is (`supplier.*.code`).

**There is no wildcard in the middle of a path.** If you seem to need
one, you have two owners inside one entry of a map with dynamic keys, for
example `stock_by_location.<id>.on_hand` and
`stock_by_location.<id>.reorder_level`. Change the canonical schema so
that each owner has its own object (`on_hand_by_location.*`,
`reorder_level_by_location.*`).

**Changes can fold into one change at an enclosing field.** The diff
reports a change at a field only when the agreed value holds an object at
every field that encloses it, and the other side reports no change at any
of those fields. Otherwise it reports one change at the shallowest
enclosing field that breaks this rule, with the whole value of each side
that changed anything at or inside that field. The usual case: one side
sets `supplier` to `null` or removes it, and the other side edits
`supplier.name`; the diff reports one change at `supplier`, source
`both`. The policy found for that path decides the whole value. An entry
for a field inside does not protect that field then. If no exact entry,
wildcard entry or `default` applies to the path, the change is a
`NoPolicy` conflict there. A whole document that is replaced by a value
that is not an object is reported at the empty path and does not fold.
A top-level field whose name is the empty string is not supported: the
diff drops that path segment, so the paths of the fields under it are
wrong and this rule does not hold there.

**A rejected addition stays as `null`.** When `OwnedBy` decides a change
that only the non-owner made, reported at a field that the agreed value
lacks, it resolves the field to `null`. It does not remove the field:
the merged document holds it as `null`. A side that holds another value
gets `null` pushed. A side that lacks the field gets no write for it.

**Escape hatch:** `LastWriteWins` (`application/policy/escape_hatch.rs`)
is not a default and is not free to construct — it requires a written
`reason` at construction, because timestamp-based resolution fails at
scale (clock skew, batch windows) and the justification needs to be
visible in logs and conflict reports.

## Idempotency and optimistic concurrency

From `core/src/domain/idempotency.rs`:

> `idempotency_key(canonical_id, target_system, operation, expect_version,
> payload)` is a pure function of its inputs — no timestamps, no random IDs. When an adapter retries a
> push after a transient failure, the external system sees the same key
> and treats the second attempt as a no-op instead of a duplicate record.
>
> The payload is serialized via `serde_json::to_string`. `serde_json::Map`
> is `BTreeMap`-backed by default (no `preserve_order` feature enabled), so
> object keys are always sorted — two semantically-equal `Value`s hash
> identically.
>
> Each field is length-prefixed before hashing so `("a", "bc", ...)` and
> `("ab", "c", ...)` never collide. The expected version is preceded by a
> presence byte, so `None` and `Some("")` differ.

The target system and the expected version are inputs because a key built
only from the id, operation and payload repeats when a value flips
X → Y → X: a vendor that remembers keys would drop the legitimate third
write. The expected version moves after every write, so every real write
gets a fresh key, while a retry of the same write keeps its key.

The key is a 32-byte BLAKE3 hash. Every `SystemPort::upsert` also takes an
`expect_version: Option<&str>` (`core/src/ports/system.rs`) — the
orchestrator's assertion about the version it last observed. A mismatch
signals another actor moved first.

## Batch runs

`BatchOrchestrator.runBatch(entityType, input)` syncs many
records per run. It exists in TypeScript and in Rust
(`application::batch_orchestrator`, `run_batch`). `input` is `{ kind: "ChangedSince" }`, which
uses the stored cursors, or `{ kind: "Ids", ids }`.

1. **Lease.** The run takes the lease `batch:<entityType>` from the store.
   If another runner holds it, the run returns `lease: "Held"` and does
   nothing. Every store write carries the lease's fencing token. A write
   with an expired or superseded token is refused (`LeaseLost`). This is
   model-checked in `spec/tla/BatchLease.tla`.
2. **Collect.** Each side's changes are listed page by page. Records the
   last run left unfinished are added. Records that one side did not list
   are read with `findManyByCanonicalId` and `fetchMany`. Then the sync
   states are read with `getMany`.
3. **Decide.** The run does the echo check, then the split diff and
   resolve for each record, the same as a single cycle. It commits all
   decisions with one fenced `compareAndPutMany`. (TypeScript does not
   call `decideBatch`: the benchmark measured one batch call slower
   than per-record calls; see
   `bench-results/typescript/decide-batch.json`.) A record that loses its
   compare-and-swap is retried next run.
4. **Apply.** The run sends `upsertMany` chunks of `maxBatchSize` records,
   at most 4 chunks at a time on each side. Before each request it calls
   the `RateLimiter` (default `TokenBucketRateLimiter`, configured per
   system). A `RateLimited` or transient error is retried with exponential
   backoff and jitter: 3 attempts, base 500 ms, cap 30 s, and at least the
   vendor's retry-after.
5. **Confirm.** For each write that succeeded, the base becomes the saved
   value and the pending write is removed (fenced compare-and-swap). A
   failed write stays pending.
6. **Checkpoint.** The run saves the cursors and the ids it did not
   finish. A run that crashes saves nothing, so the next run lists the same
   changes again and finishes the pending writes once.

`BatchReport` gives `seen`, `noop`, `synced`, `escalated`, `failed` (ids),
`apiCalls` per side and `durationMs`.

**Create, link and delete.** The store keeps a link per
record: `{ aId, bId, status }`. `status` is one of `PendingCreateA`,
`PendingCreateB`, `Linked` or `Deleted`. Listings report deleted records
with `deleted: true`.
- **On both sides, no link:** the run links the record and writes its
  sync state.
- **On one side only, never linked:** the run writes `PendingCreateX`
  (fenced compare-and-swap) before it calls the vendor. Then it creates
  the record with `upsertMany` and links it. A create is retried only on
  `RateLimited`. After a timeout the link stays pending, and the next
  run's lookup by canonical id finds the record if it landed. This relies
  on the adapter storing the canonical id in a unique external-id field:
  then a late create updates the record and does not add a second one
  (`spec/tla/CreateLink.tla`, including the counterexample without that
  field).
- **`dependsOn(entityType, id, value)`:** a create waits until each record
  it returns is `Linked`. Parents created in the same run count. A child
  whose parent failed waits for a later run.
- **Linked, now missing on one side:** `DeletePolicy` decides (default
  `Escalate`). `Propagate` deletes the record on the other side
  (`deleteMany`), then writes the tombstone. `Ignore` and `Escalate`
  write the tombstone and keep the survivor; `Escalate` also counts it in
  `escalated`. A `Deleted` record is never re-created.

Both runtimes run the shared scenarios in `spec/scenarios/` and must
produce the same report counts. Differences in the Rust version:
- Chunks run one at a time; TypeScript runs up to 4 per side.
- `SystemClock::sleep` blocks the thread. Under an async runtime, pass a
  `BatchClock` that uses the runtime's sleep.
- A stale fence fails the whole `compare_and_put_many` call with
  `LeaseLost`. TypeScript returns `LeaseLost` for each entry.

The headline cost of a run is API calls per record per side. The
benchmarks (`.github/workflows/bench.yml`) measure it on 10,000 records
with 200 ms simulated latency and 10 requests per second, and fail a PR
that raises it, creates a duplicate, or leaves a record unconverged after
two runs.

Limits in this version:
- Unresolved conflicts block the record and are counted in `escalated`.
  They are not written to the escalation queue. A blocked record is read
  and counted again on every `ChangedSince` run until its conflict is gone.
- The lease makes the batch runner the only writer of its entity type's
  sync states. Do not run single-record `Orchestrator` cycles on the same
  entity type at the same time.

## Escalation queue

Anything a policy can't decide — or explicitly rejects — routes to the
`EscalationQueue` port with full provenance: the path, the reason, the
underlying change, and a `class` tag so a caller can branch disposition
per category:

| Class | Trigger |
|---|---|
| `NoPolicy` | No policy applies to the path (no exact entry, wildcard entry or default) — caller misconfiguration. |
| `PolicyConflict` | A Tier-1 policy ran and returned `MergeOutcome::Conflict` (illegal state transition, divergent `SetByKey` element, non-numeric `Additive` input). |
| `InvariantViolation` | Tier-1 produced a candidate, but a Tier-2 invariant rejected it. |

## Error categories

From `core/src/domain/error.rs`:

> Every error that flows through the orchestrator falls into exactly one
> of three categories. Each category drives a different recovery path:
>
> - `SyncError::Transient` — retry with backoff (network, rate limit, 5xx).
> - `SyncError::StaleWrite` — restart the cycle; another actor moved first.
> - `SyncError::Conflict` — the resolver cannot decide; route to escalation.
>
> The categories are the interface. Never construct a bare error — pick one.

## Cycle ordering

The sequence for one pass of `Orchestrator::run_cycle_at`:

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
   was read, and a pending write for every side that does not already hold
   it (see **Patches** below).
5. Push each pending side. A failed push leaves its pending write.
6. On a confirmed push: that side's base = the value it **saved**, its
   pending write is cleared. `upsert` returns
   `UpsertOutcome { ext_ref, confirmed }`; when `confirmed` is `None` the
   orchestrator uses `SystemPort::normalize(sent)` (default: identity). A
   system that trims or rounds what it receives is therefore not seen as
   a user edit, and a side that already holds the decision in its own
   form (`holds_agreed_a/b`) is not pushed again.

**Patches.** A push sends `UpsertPayload::Patch`: only the
paths where that side, as read, differs from the decision. Fields it does
not name are left alone, so an owner's concurrent edit to another field
survives even on a system without conditional writes. An adapter that can
only write whole documents returns `true` from `wants_full_document` and
gets `UpsertPayload::Full`; so does a side that differs at the root.
No write (patch or `push_a` / `push_b`) names a path where one document
lacks the key and the other holds `null`, because a write of `null` cannot
tell "remove" from "set to null". A side that differs only in this way
gets no write. One effect: a system that fills a default for a missing
field when it saves another field can end with its default where the
decision holds `null`.

**Conditional-write strength.** Each adapter declares
`capabilities().conditional_writes`: `Strong` (the system rejects a stale
version atomically), `Weak` (read-before-write in the adapter, best
effort) or `None` (the default). A shared field (any policy but `OwnedBy`)
can lose a concurrent write on a side that is not `Strong`, so
construction fails with `CapabilityError` unless the caller sets
`allow_best_effort_shared_fields`. `OwnedBy` fields need nothing: a push
never names a field the target side owns.

**Batch port.** `BatchSystemPort` extends `SystemPort` with
`list_changed_since` (paged, cursor-based), `fetch_many`,
`find_many_by_canonical_id`, `upsert_many` and `max_batch_size`. Results
are positional (`results[i]` belongs to `inputs[i]`). One item's failure
is that item's `Err`; a vendor-wide error (auth, 429) is the same `Err` for
every item, `RateLimited { retry_after_ms }` when the vendor says when to
retry. A listing cursor is taken at the start of a read, so a record
changed during the read is listed again next time. `Page::has_more` tells
whether the read continues; after the last page `next_cursor` is the
resume point to store for the next run. Wrap any `SystemPort` in
`Batched(..)` to get one-call-per-record defaults; its
`list_changed_since` returns `Unsupported`, and callers then pass an
explicit id list.

**Batch decisions.** `application::decide::decide_batch`
runs the per-record decision (split diff, resolve, apply) over many
records in one pure call. Each output holds the changelog, the
resolution, `agreed_new` (absent while a conflict is unresolved) and
`push_a` / `push_b`: the paths where each side must change. The wire
entry `decide_batch` (TS `kernelDecideBatch`, Go `DecideBatch`) takes
one JSON array and returns one, positionally; a malformed record gets
its own `error` and never fails the batch. The TS and Go SDKs therefore
cross the WebAssembly boundary once per batch.

**Exact comparison.** The diff reports a missing key and a
key set to `null` as different (`{}` vs `{"x": null}` is a change).
Numbers are equal only when they have the same value: `5` equals `5.0`,
while `0.1 + 0.2` differs from `0.3`. Numbers are read as 64-bit floats,
so send money and other decimals that need every digit as strings.

**Escalation.** The queue holds one item per
`(entity_type, canonical_id, path)`. Each item has a hash of the
conflicting values, so the same conflict seen on every cycle stays one
item; new values replace it. `ConflictMode::BlockEntity` (the default)
commits nothing for the entity while a conflict is open.
`ConflictMode::BlockField` syncs the clean paths: a conflicted path keeps
`agreed`, each side keeps its own value there, and that side's base keeps
the old value, so the conflict stays visible. `resolve_escalation(key,
value)` records a reviewer's choice. The next cycle uses that choice in
place of the path's policy, writes it to both sides and removes the item.

Each change is merged exactly once: a side's change is measured against
its own base, and a base moves only when that side is known to hold the
value. The cycle is model-checked in `spec/tla/SyncCycle.tla`; each step
in both orchestrators is tagged `// TLA+: <Action>`.
{: .warning }
