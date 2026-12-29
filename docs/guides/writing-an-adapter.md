---
layout: default
title: Writing an adapter
parent: Guides
nav_order: 2
---

# Writing an adapter

An adapter connects one external system to the reconciliation pipeline by implementing `SystemPort` (`core/src/ports/system.rs`). The orchestrator never branches on which system it's talking to — every per-system quirk (auth, pagination, native vs. faked optimistic concurrency) stays inside the adapter.

The trait:

```rust
#[async_trait]
pub trait SystemPort: Send + Sync {
    fn system_type(&self) -> &str;

    async fn fetch(
        &self,
        entity_type: &str,
        ext: &ExternalRef,
    ) -> Result<(Value, ExternalRef), SyncError>;

    async fn find_by_canonical_id(
        &self,
        entity_type: &str,
        canonical_id: &str,
    ) -> Result<Option<ExternalRef>, SyncError>;

    async fn upsert(
        &self,
        entity_type: &str,
        canonical_id: &str,
        payload: &UpsertPayload,
        expect_version: Option<&str>,
        idempotency_key: &[u8; 32],
    ) -> Result<UpsertOutcome, SyncError>;
}
```

Four more methods have a default: `capabilities` (no conditional writes), `wants_full_document` (`false`), `normalize` (returns the value unchanged) and `was_applied` (`None`: the system cannot tell).

`core/src/adapters/test_memory.rs`'s `TestMemoryAdapter` is the reference implementation — small enough to read in full, but it exercises every contract point below. It backs the two-way sync example in the [previous guide]({{ site.baseurl }}/guides/two-way-sync).

## The methods

- **`system_type`** — a stable label (`"erp"`, `"netsuite"`, …) used in logs, policy contexts (`OwnedBy` matches against it), and `ExternalRef::system`.
- **`fetch`** — given an `ExternalRef`, return the current canonical JSON view plus a fresh `ExternalRef` reflecting whatever version the system reports *now*. The trait deals exclusively in canonical values — mapping the external system's native shape to canonical JSON is the adapter's private concern, so the orchestrator stays format-agnostic.
- **`find_by_canonical_id`** — reverse lookup from your domain's stable id to this system's `ExternalRef`, or `None` if the entity doesn't exist there yet. This is the method whose absence causes most duplicate-record bugs: without it, a webhook firing mid-cycle can't be told apart from "entity doesn't exist yet", and the adapter creates a second record instead of finding the first.
- **`upsert`** — write the payload and return an `UpsertOutcome`: the new `ExternalRef` (with the post-write version) and, when the system reports it, the saved record in canonical form (`confirmed`). The payload is `UpsertPayload::Patch`, the dotted paths to set with their new values, or `UpsertPayload::Full`, the whole canonical document. Handle both: `Full` is sent when `wants_full_document` returns `true`, on a batch create, and when the difference is at the document root. Two obligations come with this call — see below. A patch does not write `null` for a field your system does not hold. If your system fills a default for a missing field when it saves, it can keep that default where the agreed document holds `null`.

## `ExternalRef`

```rust
pub struct ExternalRef {
    pub system: String,
    pub external_id: String,
    pub version: Option<String>,
}
```

`version` is whatever the external system uses to detect concurrent writes — a revision counter, an HTTP ETag, a commit hash. It's opaque to the orchestrator; only the adapter that produced it knows how to compare two of them. `TestMemoryAdapter` uses a monotonic decimal counter (`"1"`, `"2"`, …).

## Optimistic concurrency: honour `expect_version`

`upsert`'s `expect_version` is the orchestrator's assertion about the version it last saw. If the external system moved since then, the adapter **must** return `SyncError::StaleWrite` rather than silently overwriting — the orchestrator restarts the cycle on that error rather than clobbering a concurrent change. `TestMemoryAdapter` enforces this with a plain equality check against its stored version:

```rust
if let Some(ext_id) = existing_ext_id.clone() {
    let ent_key = (entity_type.to_string(), ext_id.clone());
    let existing = inner
        .entities
        .get(&ent_key)
        .expect("index points to live entity");

    // OCC: if caller supplied an expected version, it must match.
    if let Some(expect) = expect_version
        && expect != existing.version.to_string()
    {
        return Err(SyncError::stale(
            &self.system_type,
            Some(existing.version.to_string()),
            format!(
                "version mismatch: caller expected {expect}, current {}",
                existing.version
            ),
        ));
    }
} else if expect_version.is_some() {
    // Caller expected an existing record but none exists.
    return Err(SyncError::stale(
        &self.system_type,
        None,
        "caller supplied expect_version but no existing record",
    ));
}
```

If your target system has native OCC (an ETag, a `rev` field, `If-Match`), forward `expect_version` to it, translate its concurrency error into `SyncError::StaleWrite`, and declare `ConditionalWrites::Strong` in `capabilities()`. If it doesn't, a read-before-write check in the adapter is only best effort: another writer can land between the read and the write. Declare that as `ConditionalWrites::Weak` (or `None` without any check). The orchestrator then refuses shared (non-`OwnedBy`) fields on that side unless the caller sets `allow_best_effort_shared_fields`. `TestMemoryAdapter` is `Strong` because its check and write run under one lock in one process.

## Idempotency: dedup on `idempotency_key`

Every `upsert` carries a deterministic 32-byte key (`idempotency_key(canonical_id, target_system, operation, expect_version, &canonical)`, from `crate::domain::idempotency`; the last argument is the canonical document the orchestrator decided on, not the `UpsertPayload`). A repeat call with the **same key** must not double-apply — the orchestrator relies on this to make retries safe after a crash or timeout between "push succeeded" and "orchestrator found out". `TestMemoryAdapter` tracks the last key it saw per entity and short-circuits before touching state:

```rust
// Idempotency: repeat upsert with the same key is a no-op.
if existing.last_idempotency_key.as_ref() == Some(idempotency_key) {
    return Ok(UpsertOutcome::new(self.make_ref(&existing.external_id, existing.version)));
}
```

If the target system has a native idempotency mechanism (Stripe-style `Idempotency-Key` header, a dedup table keyed by request id), forward the key to it. If not, maintain your own dedup table the way `TestMemoryAdapter` does. The last key per entity is enough to drop an immediate retry, since keys are derived from `(canonical_id, target_system, operation, expect_version, canonical document)` and change whenever that document does. If you implement `was_applied`, keep every applied key.

Both checks matter together: idempotency is checked *before* the version check in `TestMemoryAdapter::upsert`, so a safe retry with a stale-looking `expect_version` (because the retry is replaying a write the caller already believes succeeded) still returns cleanly instead of erroring.

## Other ports you may want to implement

`SystemPort` is the only port every sync needs two of. Three more ports round out a deployment. `AncestorStore` and `EscalationQueue` have in-memory defaults, so you only implement your own when you need durability or a real destination. `Observer` is optional and the library has no default for it.

- **`AncestorStore`** (`core/src/ports/ancestor.rs`) — `get`/`compare_and_put` for the last-synced canonical view, keyed by `(entity_type, canonical_id)`; the other methods default to looping over these two or to `Unsupported`; `BatchOrchestrator` needs the lease, checkpoint, link and fenced batch-write methods. `SyncEngine` defaults to an in-memory store; `core/src/adapters/filesystem_ancestor.rs`'s `FilesystemAncestorStore` ships as a durable example — one JSON file per entity under a root directory, written via temp-file-then-rename so a crash mid-write can't leave a half-written ancestor on disk.
- **`EscalationQueue`** (`core/src/ports/escalation.rs`) — `upsert`/`len`/`open_for`/`resolve`/`remove` for conflicts that survive resolution. `SyncEngine` defaults to an in-memory queue; a real deployment usually wants this backed by something a reviewer can see (a database table, a ticket queue).
- **`Observer`** (`core/src/ports/observer.rs`) — a passive sink that receives a `Capture` (both sides' canonical views for one entity) for logging or visualization. It has no transport dependencies and doesn't participate in the merge pipeline — implement it to ship snapshots to your own tooling.
