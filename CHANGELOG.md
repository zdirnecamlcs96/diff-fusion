# Changelog

## 0.4.0

Ownership in keyed arrays (`set_by_key`), and two fixes for silent row loss.

**Before you upgrade,** rename the options below in every stored policy. A
policy with an old name is an error, it is never read with another meaning.

### Breaking

- **`on_both_changed`: `PreferA` and `PreferB` are now `OwnedByA` and
  `OwnedByB`.** The result is the same: when both sides changed a row, the
  owner's row wins.
- **`prefer_a_on_field_conflict` is now `field_owner`.** It still applies to
  `Union` only.

  *Migrate:* write `"field_owner": "A"` for `true` (the default) and
  `"field_owner": "B"` for `false`. In TypeScript, `preferAOnFieldConflict` is
  `fieldOwner`; in Rust, the field is `field_owner: FieldOwner`.
- **An unknown key in a policy declaration is an error**, also in `nested`.
  Before, it was ignored. (For `additive` and `append`, which have no options,
  only TypeScript reports it. Inside `transitions` it is still ignored.)
  TypeScript's `build` and `buildPolicyDocument` now check a declaration too.

  *Migrate:* remove keys that the policy does not have, such as `kind` inside
  `nested`.
- **`Union` no longer combines two different rows that both sides added with
  one identity.** It reports `added divergently on both sides`. This includes
  a row whose push landed, when the response was lost and a side then edited
  the row before the retry, unless the two rows share an ID.

  *Migrate:* if the identity is a business key such as `sku`, set
  `"on_both_added": "Merge"` to keep the old result, also in each nested
  policy: it is not inherited. Do not set it when the
  identity is a position such as a line number.
- **Rust:** `SetByKey` and `SetByKeyRef` have the new field `on_both_added`.
  Struct literals need `on_both_added: OnBothAdded::Escalate`.

### Added

- `set_by_key` option `on_both_added` (`Escalate` by default, `Merge`), also
  for nested policies.

### Fixed

- **`Union` keeps nested rows that a side's row does not hold.** Before, a row
  without the nested array deleted the nested rows on both sides.
- **`Union` reports a nested value that is not an array as a conflict**, also
  `null` when the agreed row holds nested rows. Before, the nested rows were
  deleted.
- **Two sides that hold the same rows never conflict.**

### Known limits

- With `Union`, a row that one side replaced while the other side changed the
  old one is still mixed with it, and if both sides replaced the row, one of
  the two new rows is dropped without a conflict, as in 0.3.1. Use `Escalate` or an owner when the identity
  is a position. See Keyed arrays in `docs/concepts.md`.

### Tests

- Random syncs check what each side holds after every push, and Go runs with
  the race detector.

## 0.3.1

Hotfix for silent row loss in keyed arrays (`set_by_key`). Upgrade if an
identity field can change, such as a line number.

### Fixed

- **A row inserted above other rows is kept.** When one side inserts a row on
  top and every line number moves down, the new row has the old identity of a
  row that moved. Both got one key, and the new row disappeared from both
  sides with no conflict. A row whose identity belongs to a row matched by its
  anchor is now a new row.
- **Two rows with the anchor of one agreed row are a conflict**
  (`duplicate element key`), as on a first sync. Before, one of them
  disappeared with no conflict.
- **An anchor value that several agreed rows share matches none of them.**
  Those rows, for example with the anchor `""`, now match by identity. Before,
  each of them matched the last one.

### Changed

- **A merged array with two rows of one identity is a conflict**
  (`duplicate element key`), as on a first sync. Before, both rows were
  written. Example: A adds a line 3 while B moves a row to line 3.

### Tests

- Every small `set_by_key` case is checked for lost rows, and the TLA+ model
  `RowMatch` checks how rows are matched.

## 0.3.0

First stable release of the 0.3 line: batch sync, one owner for a whole
object, keyed arrays that keep the edits of both sides, a Go kernel that is
safe to share between goroutines, and an optional Ion store format.

**Before you upgrade,** read Breaking, Migration (Rust) and Changed. Fixes
to `set_by_key`, to replaced objects and to first syncs also change merge
results: see Fixed.

### Breaking

- **`SyncError` gains `RateLimited { retry_after_ms }` and `Unsupported`**,
  and derives `Clone` (TS: kinds `"RateLimited"` with
  `retryAfterMs`, and `"Unsupported"`).

  *Migrate:* exhaustive `match`es on `SyncError` add the two arms.
  `RateLimited` means "wait `retry_after_ms`, else back off".
- **A policy key `<path>.*` is a wildcard entry.** Before, it was an exact
  entry for a field named `*`.

  *Migrate:* write `<path>.\*` for a field named `*`. (#7)

### Migration (Rust)

- `AncestorStoreError` has two new variants, `LeaseLost(String)` and
  `Unsupported(String)`. Exhaustive `match`es need an arm for them.
- `FetchedRecord` has a new field, `deleted: bool`. Struct literals need
  `deleted: false` (a listing sets `true` for a deleted record).
- `MergeContext` has a new public field, `first_sync: bool`. Struct literals
  need `first_sync: false`; `MergeContext::new` sets it. `MergePolicy` has a
  new method, `first_sync_aware`, with a default of `false`. (#11)

### Added

- **Rust batch orchestrator.**
  `application::batch_orchestrator::BatchOrchestrator::run_batch`, with
  `BatchClock`, `RateLimiter` / `TokenBucketRateLimiter`, `RetryPolicy`,
  `DeletePolicy`, `with_depends_on` and a `BatchReport`. `AncestorStore`
  gains `get_many`, `compare_and_put_many`, leases, checkpoints and links
  (default methods), implemented by both bundled stores and checked by
  `assert_batch_store_contract` / `assert_link_store_contract`.
  `BatchSystemPort::delete_many` (default: unsupported).
  `TestMemoryAdapter::{timeout_upserts_for, clear_injected_failures,
  delete_record}`.
- **Shared scenarios.** `spec/scenarios/*.json` (partial failures,
  concurrent cycles, batch failures, e2e-flaky at small scale), run by `core/tests/scenario_tests.rs`
  and `tests/integration/scenarios.test.ts`.
- **Create, link and delete in batch runs.** Link table on the
  store (`getLinks`, `compareAndPutLinks`; filesystem: `__links/`),
  checked by `assertLinkStoreContract`. `FetchedRecord.deleted`, optional
  `BatchSystemPort.deleteMany`, `DeletePolicy` (`Escalate` default,
  `Propagate`, `Ignore`) and `dependsOn` in `BatchOrchestratorConfig`.
  `TestMemoryAdapter.deleteRecord` and `timeoutUpsertsFor`. TLA+:
  `spec/tla/CreateLink.tla`.
- **Batch orchestrator, TypeScript.**
  `BatchOrchestrator.runBatch(entityType, ChangedSince | Ids)` returns a
  `BatchReport`. New `RateLimiter` port with a default
  `TokenBucketRateLimiter`. Retries use exponential backoff with jitter.
  Optional `AncestorStore` methods: `getMany`, `compareAndPutMany(entries,
  fence?)`, `acquireLease` / `renewLease` / `releaseLease` (fencing
  tokens, as in `spec/tla/BatchLease.tla`) and `getCheckpoint` /
  `putCheckpoint`. Both bundled stores implement them, checked by the new
  `assertBatchStoreContract`. The filesystem store keeps leases in
  `__leases/` and checkpoints in `__checkpoints/`.
  `TestMemoryAdapter.clearInjectedFailures()`.
- **`decide_batch`.** New pure
  `application::decide::{decide, decide_batch}` (in `application`, not
  `domain`, because it uses the policy resolver). Wire
  entry `decide_batch` / wasip1 `df_decide_batch`, TS `kernelDecideBatch`
  / `kernelDecideBatchRaw`, Go `Kernel.DecideBatch`. Schemas are
  `spec/schema/decide-batch-{input,output}.schema.json` (one record
  each; the wire format is an array), with generated TS zod types.
  Vectors: `spec/vectors/decide-batch-vectors.json`
  (`core/examples/gen_decide_batch_vectors.rs`).
- **`BatchSystemPort`.** New `ports::batch_system`
  (TS `ports/batchSystem`): `list_changed_since`, `fetch_many`,
  `find_many_by_canonical_id`, `upsert_many`, `max_batch_size`, with
  default implementations and the `Batched(port)` wrapper.
  `Page::has_more` lets a caller tell
  "more pages" from "resume cursor for the next run".
  `TestMemoryAdapter` implements it natively with `with_max_batch_size`,
  `with_latency_ms`, `with_rate_limit` (virtual clock: `clock_ms`,
  `advance_clock`), `fail_upserts_for` and `api_calls`. Its single-record
  calls also count as API calls and pass the rate limit.
  `assert_batch_port_contract` / `assertBatchPortContract` check the batch
  rules.
- **Wildcard policy entries.** A key `<path>.*` in `fields` applies to
  `<path>` and to every path inside it, at any depth. Lookup order: the exact
  entry, else the wildcard entry with the longest prefix, else `default`.
  `*` is a wildcard only as the last segment; there is no wildcard in the
  middle of a path. (#7)
- **`first_sync` in the merge context**: `MergeContext.first_sync` (Rust),
  `firstSync` (TypeScript), an optional boolean `ctx.first_sync` on the wire,
  and `ResolveInput.FirstSync` in the Go `jobs` example. The orchestrators set
  it for an entity with no stored state. A kernel caller that seeds the
  ancestor with one side's document sets it itself. (#11)
- Go: `*kernel.Error` (`Op`, `Message`) for an input the kernel rejects, so
  `errors.As` tells it from a host or runtime failure. The message text is
  unchanged. `Kernel.IdempotencyKeyHex` is exported. (#6)
- TLA+ models `BlockedRecord`, `Transitions`, `Ownership`, `ElementMerge` and
  `FirstCycle`, each with a config for the rejected design that must show its
  violation. (#6, #7, #9, #11)
- `AGENTS.md` (repository map, commands, what to regenerate after a change)
  and `docs/llms.txt` (link index of the documentation). (#8)
- Docs: how to read a rejected edit from the `DecideBatch` output
  (`docs/sdks/go.md`), and that a field inside a `set_by_key` row has no owner
  of its own (`docs/concepts.md`). (#12)
- **One version for every SDK.** A version tag releases Rust, TypeScript and Go
  together, and CI fails when their versions differ. The TypeScript package is
  attached to each GitHub release.
- **Optional Ion store format.** `FilesystemAncestorStore` can
  write Amazon Ion text or binary: Rust `with_format(Format::IonText |
  IonBinary)` behind the new `ion` feature (`ion-rs`), TS
  `FilesystemAncestorStore.open(dir, { format })` with `ion-js` as an
  optional peer dependency. `with_cif_schema` / `cifSchemas` map
  `decimal` and `datetime` fields to Ion decimals and timestamps and nulls
  to typed nulls. Reads accept every format; `convert_files` /
  `convertFiles` and `diff-fusion store-convert <dir> --to …` rewrite a
  store. ion-js round-trips all 768 vector documents
  in text and binary, so Ion ships for both runtimes. Default stays JSON;
  nothing changes for existing stores.
- `cargo test --features ion` runs in CI.
- **TypeScript package root exports.** Policies, orchestrators, ports,
  contract checks and the bundled adapters can be imported from the package
  root, so an adapter can be written without deep imports.
- **Performance page.** `docs/performance.md` compares one-at-a-time and
  batch syncs and breaks `decideBatch` down by stage. `npm run
  bench:profile` and `examples/profile_decide.rs` reproduce it.
- **Benchmarks.** Criterion kernel benches
  (`core/benches/kernel.rs`), Go `testing.B` benches, and end-to-end
  runners in Rust (`examples/bench_batch.rs`) and TS (`npm run
  bench:e2e`, `npm run bench:kernel`) writing
  `bench-results/<runtime>/<scenario>.json`. `.github/workflows/bench.yml`
  uploads them and gates PRs with `scripts/bench-gate.mjs`.
- `TestMemoryAdapter.userEdit` / `user_edit` (a user edit with no API
  call) and `records` (live records, for duplicate counts).

### Changed

- **TS batch runs keep the single-record decision.** The
  gate needs `decideBatch` on 1,000 records × 50 fields to be at least
  3× faster than 1,000 single calls. It is slower (about 0.65×), because
  it parses the same input and returns far more output; see
  `docs/performance.md`. `BatchOrchestrator` now runs
  split diff + resolve per record. `decide_batch` stays exported, and its
  vectors pass in Rust, TS and Go. `tests/bench/kernel.ts` re-measures it
  into `bench-results/typescript/decide-batch.json`.
- `decide_batch` no longer copies each parsed record twice: about 25% less
  kernel time.
- Rust batch runs use 34–46% less peak memory in the benchmarks.
- `npm run lint` passes and runs in CI.
- **A first cycle stores a state** when it ends without a conflict, also when
  it changes nothing. Its outcome is still `NoOp`. Of two first cycles of one
  idle entity at the same time, one now ends with `StaleWrite`. (#11)
- **First sync with `BlockField`.** A conflict at a `set_by_key` array, or at
  an object that holds one, ends the first cycle as `Escalated` and stores
  nothing, so the next cycle is a first sync again. A conflict at another
  field behaves as before. (#11)
- **A missing or `null` `set_by_key` array holds no rows.** It no longer
  gives `ancestor is not an array`, `base_a is not an array` or `base_b is
  not an array`. A side that turns an existing array into `null`, or drops
  its key, is still a conflict. (#11)
- Go: calls on one `Kernel` run one at a time. Use one `Kernel` per worker
  for parallel work. (#6)

### Fixed

- **A batch run forgot a record blocked by a conflict.** It was reported
  once and read again only after another edit. It now stays on the
  checkpoint's retry list and is counted in `seen` and `escalated` on every
  `ChangedSince` run until the conflict is gone. (#6)
- Go: a `Kernel` shared between goroutines crashed the process, and
  `kernel.New` raced when called from several goroutines. Both are safe
  now. (#6)
- **An object that one side replaces is no longer rebuilt from the other
  side's edit of a field inside it.** When one side changes a field and the
  other side changes something inside it, the diff reports one change at the
  enclosing field, with the whole value of each side, and the policy for that
  path decides it. An entry for a field inside no longer applies to that
  case. (#7)
- **`set_by_key` with `Union` keeps the edits of both sides.** A field that
  the preferred side did not change no longer overwrites the other side's
  edit of it. (#9)
- **`set_by_key` reports a conflict for a row without an identity** (missing
  or `null`, also in a nested array, also when the row's anchor matches) and
  for two rows with one identity. Before, such rows were merged under a wrong
  key or dropped. A side whose array already holds such a row gets a conflict
  on every change it makes to that array, until it repairs the row. (#9)
- `set_by_key` compares rows by value, so `5` and `5.0` are equal. (#9)
- **A side is no longer written `null` for a field it does not hold**
  (`push_a` / `push_b` of `decide_batch`, and the patches of both
  orchestrators). A system that does not store `null` now settles instead of
  being written on every cycle, and a side that removes a field gets no write
  back for it. A cycle can end as `Synced` with an empty `pushed_to`. A
  system that fills a default for a missing field when it saves can keep that
  default where the agreed document holds `null`. (#10)
- **The first sync of an entity no longer reads a `set_by_key` row that only
  one side holds as removed.** It is an addition, kept unless
  `on_added_in_a` / `on_added_in_b` is `Exclude`. Rows match by B's anchor,
  else by identity; a matched pair becomes one row with A's fields and B's
  fields laid over them. A first sync can therefore write rows to side A
  too. (#11)
- Docs: the README files, guides, SDK pages, `ARCHITECTURE.md`, `ROADMAP.md`
  and `CONTRIBUTING.md` match the code. The Rust samples handle the `Result`
  of `build()`, and the sync cycle is described in its real order: commit the
  decision, then push. (#8, #15)
- The rebuilt wasm is in the TypeScript and Go SDKs.
- `migrateLegacyFiles` / `migrate_legacy_files` skip the `__leases`,
  `__checkpoints` and `__links` directories. In TS the migration
  failed once a batch run had written a lease. Entity types whose
  sanitized name starts with `__` are skipped too.
- `decide_batch` gives a record the JSON parser rejects (a number out of
  range, nesting beyond the recursion limit) its own `invalid record` error.
  Before, one such record failed the whole call. The rebuilt wasm is in the
  TypeScript and Go SDKs. (#3)

## 0.2.0

Breaking release: correctness fixes.

### Breaking

- **Conditional-write strength.** New
  `SystemPort::capabilities() -> Capabilities { conditional_writes:
  Strong | Weak | None }`, default `None` (TS optional `capabilities?()`).
  `Orchestrator::new` now returns `Result<Self, CapabilityError>`, and so
  does `SyncEngineBuilder::build` (TS: the constructor and `build()`
  throw `CapabilityError`). Construction fails when a shared field (any
  policy but `OwnedBy`, including the default policy) meets a side that
  is not `Strong`. Opt in with `Orchestrator::with_options(..,
  OrchestratorOptions { allow_best_effort_shared_fields: true })`,
  `SyncEngineBuilder::allow_best_effort_shared_fields()` or TS
  `{ allowBestEffortSharedFields: true }`. `TestMemoryAdapter` declares
  `Strong`, and `with_conditional_writes` changes the declaration.

  *Why:* a read-before-write check is not atomic, so a shared field
  could lose a concurrent write while the docs said it was safe.

  *Migrate:* declare `capabilities()` in each adapter: `Strong` only for
  an atomic version check. Handle the new `Result` (`?` / `.unwrap()`).
  Wrappers that forward to an inner adapter forward `capabilities()` as
  well. Policy maps loaded from a `PolicyStore` at run time are not
  checked.

- **Idempotency key inputs.** `idempotency_key` /
  `idempotencyKey` now take `(canonical_id, target_system, operation,
  expect_version, payload)`. Every key value changes, and
  `spec/vectors/idempotency-vectors.json` is regenerated.

  *Why:* the old key repeated when a value flipped X → Y → X, so a vendor
  that remembers keys dropped the third write.

  *Migrate:* pass the target adapter's `system_type()` and the version you
  send as `expect_version` (`None` / `undefined` when you send none).
  Keys stored by a vendor before the upgrade will not match new ones; a
  write in flight across the upgrade may be applied once more by vendors
  that dedupe only by key.

- **Per-side sync state.** `AncestorEntry` is replaced by
  `SyncState { agreed, base_a, base_b, pending_a, pending_b, version_a,
  version_b, seq, updated_at_ms }` (TS: `SyncState`, camelCase).
  `AncestorStore::get/put` take and return `SyncState`. `FieldChange`
  gains optional `base_from_a` / `base_from_b`; the wire changelog and
  JSON schema gain the same keys. New kernel export
  `three_way_diff_split` (Rust, wasm, wasip1, TS `threeWayDiffSplit`, Go
  `ThreeWayDiffSplit`). New optional `SystemPort::was_applied` (TS
  `wasApplied?`), default "cannot tell".

  *Why:* one ancestor could not record that a side's change was merged
  while the push to the other side failed, so the retry merged it again
  (Additive 10 → 15 became 18; Append items appeared twice).

  *Behaviour change:* the cycle now commits the decision **before**
  pushing. When a push fails, the stored state already holds the new
  `agreed` with that side's write pending and its base unchanged (it used
  to stay frozen). The test `partial_failure_leaves_ancestor_unchanged`
  (Rust + TS) is now `partial_failure_commits_decision_and_keeps_b_pending`.

  *Migrate:*
  - Replace `AncestorEntry::new(canonical, ts)` with
    `SyncState::new(agreed, ts)` and `.canonical` with `.agreed`.
  - Stored data needs no action: pre-0.2 entries read as
    `agreed = base_a = base_b = canonical`, no pending, `seq = 0`.
    `FilesystemAncestorStore::migrate_legacy_files()` (TS
    `migrateLegacyFiles()`) rewrites old files in the new format.
  - Custom `AncestorStore` implementations must persist every field.
  - Adapters that can look up idempotency keys should implement
    `was_applied`; without it, the echo check compares values (best
    effort).

- **Compare-and-swap store writes.** `AncestorStore::put` is
  replaced by `compare_and_put(key, expected_seq, state)` (TS
  `compareAndPut`). It writes only when the stored `seq` equals
  `expected_seq` (`None` / `undefined` = must not exist); otherwise it
  returns `AncestorStoreError::Conflict` (TS `AncestorStoreConflict`).

  *Why:* two cycles on one entity could overwrite each other's state.

  *Behaviour change:* a cycle that loses the race fails with `StaleWrite`
  (system `sync_state`) before pushing; retry it. The filesystem store
  takes an exclusive `<file>.json.lock` and is single-host only.

  *Migrate:* replace `store.put(key, s)` with
  `store.compare_and_put(key, None, s)` for a new key, or pass the `seq`
  you read. Custom stores must implement the check atomically; verify with
  `ports::conformance::assert_ancestor_store_contract` (TS
  `assertAncestorStoreContract`).

- **`upsert` returns `UpsertOutcome`.** `SystemPort::upsert`
  now returns `UpsertOutcome { ext_ref, confirmed: Option<Value> }` (TS
  `{ extRef, confirmed? }`) instead of `ExternalRef`. New optional
  `SystemPort::normalize(&Value) -> Value` (TS `normalize?`), default
  identity. `SyncState` gains `holds_agreed_a` / `holds_agreed_b`.

  *Why:* a system that reformats what it receives (trims strings, rounds
  decimals) produced a false diff on every cycle.

  *Migrate:* wrap the ref you returned: `Ok(UpsertOutcome::new(ext_ref))`
  (TS `return { extRef }`). Return the saved record as `confirmed` when the
  API gives it; otherwise implement `normalize` if the system reformats
  values. Callers of `upsert` read `.ext_ref` (TS `.extRef`). Stored states
  without the new fields read them as `false`, which costs at most one
  extra push per entity.

- **`upsert` takes an `UpsertPayload`.** The third argument is
  now `UpsertPayload::Patch(Vec<(path, Value)>)` with only the paths where
  the side differs from the decision, or `UpsertPayload::Full(Value)` for
  adapters that return `true` from the new `wants_full_document` (TS
  `{ kind: "Patch", changes }` / `{ kind: "Full", value }`,
  `wantsFullDocument?()`).

  *Why:* writing the whole merged document could overwrite a concurrent
  edit by the owner of another field on systems without conditional writes.

  *Migrate:* apply a patch with `UpsertPayload::apply_to(&current)` (TS
  `applyUpsertPayload(payload, current)`), or send each path as a partial
  update if the API supports it. An adapter that can only write whole
  documents overrides `wants_full_document` to return `true`. Direct
  callers wrap the document: `&UpsertPayload::Full(doc)`.

- **Exact comparison.** `compare_json` (and so the three-way
  diff) reports a missing key against `null` as a change, and compares
  numbers without an epsilon: `0.1 + 0.2` vs `0.3` is now a change, while
  `5` vs `5.0` (also inside arrays) is still equal. New
  `domain::compare::json_equal`. Three kernel vectors are added; the
  existing ones are unchanged.

  *Why:* the f64 epsilon is unsafe for money, and adding a key set to
  `null` was not seen as an edit.

  *Migrate:* nothing for most users. Send decimals that need every digit
  as strings at the boundary.

- **Escalation queue: one item per conflicted path.**
  `EscalationQueue::push` is replaced by `upsert`, plus `open_for`,
  `resolve` and `remove` (TS: `upsert`, `openFor`, `resolve`, `remove`).
  `EscalationItem` now holds one `conflict` (was `conflicts: Vec`), a
  `values_hash` and an optional `resolution`. Build it with
  `EscalationItem::new` and get its key with `.key()`. New:
  `ConflictMode::{BlockEntity, BlockField}` via `with_conflict_mode`
  (default `BlockEntity`, the old behaviour), and
  `Orchestrator::resolve_escalation(key, value)`.

  *Why:* every cycle enqueued the same conflict again, and one conflict
  blocked every field of the entity.

  *Migrate:* a custom queue implements the new methods. `upsert` keeps an
  existing item with the same key and the same `values_hash`, and replaces
  it when the hash differs. Readers of `item.conflicts[0]` read
  `item.conflict`.
