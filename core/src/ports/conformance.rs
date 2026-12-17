//! Conformance harness for [`SystemPort`] implementations.
//!
//! `core/tests/integration/contract_tests.rs` already exercises the
//! reference adapter, but a `tests/` file isn't part of the published
//! crate — an out-of-tree adapter crate can't call into it. This module is
//! library code so any `SystemPort` implementor can assert the same
//! contract from its own test suite.
//!
//! The trait speaks CIF only (see the [`crate::ports::system`] module
//! docs' "Canonical-only" section): `upsert` receives a document
//! containing just the fields the two systems share. Fields the CIF
//! mapping never sees are per-system local state, and `upsert` must
//! read-modify-write the shared paths onto the existing native record
//! rather than replace it wholesale — otherwise a push silently deletes
//! native-only data. Checking that needs a peek at the adapter's native
//! storage that the port itself never exposes, hence [`RawAccess`]: a tiny
//! side door the adapter's own test supplies.

use crate::domain::error::SyncError;
use crate::domain::idempotency::idempotency_key;
use crate::ports::batch_system::{BatchSystemPort, Cursor, UpsertItem};
use crate::ports::system::{ConditionalWrites, ExternalRef, SystemPort, UpsertPayload};
use async_trait::async_trait;
use serde_json::{Value, json};

/// Adapter-supplied side door into native storage, bypassing the CIF-only
/// `SystemPort` surface. Only needed for the preservation check (C1) —
/// the other checks drive the port directly.
#[async_trait]
pub trait RawAccess {
    /// Seed a raw native record directly in the adapter's backing store,
    /// bypassing `upsert`. `native` may contain fields the CIF mapping
    /// never touches — the harness uses that to prove a push doesn't
    /// clobber them.
    async fn seed_raw(&self, entity_type: &str, canonical_id: &str, native: Value) -> ExternalRef;

    /// Read the native record back, bypassing whatever CIF projection the
    /// port applies on `fetch`.
    async fn read_raw(&self, entity_type: &str, canonical_id: &str) -> Value;
}

/// Assert a [`SystemPort`] implementation honors the trait's documented
/// contract. Panics (with a message naming the violated rule) on the first
/// failing check.
pub async fn assert_system_port_contract<P: SystemPort, R: RawAccess>(port: &P, raw: &R) {
    assert_c1_preservation(port, raw).await;
    assert_c2_version_guard(port).await;
    assert_c3_idempotency(port).await;
}

/// C1 — preservation. `upsert` must update the shared CIF paths on the
/// existing native record and leave everything else alone (read-modify-
/// write, not replace) — see this module's doc comment.
async fn assert_c1_preservation<P: SystemPort, R: RawAccess>(port: &P, raw: &R) {
    let entity_type = "conformance_entity";
    let canonical_id = "conformance-c1";
    let seeded = raw
        .seed_raw(
            entity_type,
            canonical_id,
            json!({"shared": "old", "native_only": "keep-me"}),
        )
        .await;

    let cif = json!({"shared": "new"});
    let ik = idempotency_key(canonical_id, port.system_type(), "upsert", None, &cif);
    port.upsert(entity_type, canonical_id, &UpsertPayload::Full(cif.clone()), seeded.version.as_deref(), &ik)
        .await
        .expect("C1 preservation: upsert of a shared-only CIF document must succeed");

    let after = raw.read_raw(entity_type, canonical_id).await;
    assert_eq!(
        after.get("shared"),
        Some(&json!("new")),
        "C1 preservation violated: upsert must update the shared path it was given"
    );
    assert_eq!(
        after.get("native_only"),
        Some(&json!("keep-me")),
        "C1 preservation violated: upsert must read-modify-write the native record, \
         not replace it — a native-only field vanished after a push"
    );
}

/// C2 — version guard. The trait's "Optimistic concurrency" docs promise a
/// mismatched `expect_version` returns [`SyncError::StaleWrite`] rather
/// than silently overwriting, so every `SystemPort` must honor it — this
/// check always runs (no skip condition).
async fn assert_c2_version_guard<P: SystemPort>(port: &P) {
    let entity_type = "conformance_entity";
    let canonical_id = "conformance-c2";
    let cif = json!({"shared": "v1"});
    let ik1 = idempotency_key(canonical_id, port.system_type(), "upsert", None, &cif);
    let created = port
        .upsert(entity_type, canonical_id, &UpsertPayload::Full(cif.clone()), None, &ik1)
        .await
        .expect("C2 version guard: initial upsert must succeed");

    let stale = format!("stale-{}", created.ext_ref.version.as_deref().unwrap_or("none"));
    let cif2 = json!({"shared": "v2"});
    let ik2 = idempotency_key(canonical_id, port.system_type(), "upsert", None, &cif2);
    let err = port
        .upsert(entity_type, canonical_id, &UpsertPayload::Full(cif2.clone()), Some(&stale), &ik2)
        .await
        .expect_err(
            "C2 version guard violated: upsert with a mismatched expect_version \
             must be rejected, not silently applied",
        );
    assert!(
        matches!(err, SyncError::StaleWrite { .. }),
        "C2 version guard violated: expected SyncError::StaleWrite on version mismatch, got {err:?}"
    );
}

/// C3 — idempotency. The trait's "Idempotency" docs require adapters to
/// dedup a repeated `idempotency_key` (via the external system's mechanism
/// or a table of their own), so every `SystemPort` must honor it — this
/// check always runs (no skip condition).
async fn assert_c3_idempotency<P: SystemPort>(port: &P) {
    let entity_type = "conformance_entity";
    let canonical_id = "conformance-c3";
    let cif = json!({"shared": "same"});
    let ik = idempotency_key(canonical_id, port.system_type(), "upsert", None, &cif);

    let r1 = port
        .upsert(entity_type, canonical_id, &UpsertPayload::Full(cif.clone()), None, &ik)
        .await
        .expect("C3 idempotency: first upsert must succeed");
    let r2 = port
        .upsert(entity_type, canonical_id, &UpsertPayload::Full(cif.clone()), None, &ik)
        .await
        .expect("C3 idempotency: repeat upsert with same idempotency key must succeed");

    assert_eq!(
        r1.ext_ref, r2.ext_ref,
        "C3 idempotency violated: a repeat upsert with the same idempotency key \
         must be a no-op, not create a new write"
    );
}

/// Assert an [`AncestorStore`](crate::ports::ancestor::AncestorStore)
/// honors the compare-and-swap contract (plan § 1.3). Panics with the
/// violated rule. `store` must be empty for the key `("conformance", "e1")`.
pub fn assert_ancestor_store_contract(store: &dyn crate::ports::ancestor::AncestorStore) {
    use crate::ports::ancestor::{AncestorKey, AncestorStoreError, SyncState};

    let key = AncestorKey::new("conformance", "e1");
    let state = |v: i64, seq: u64| {
        let mut s = SyncState::new(json!({ "v": v }), 1);
        s.seq = seq;
        s
    };
    let is_conflict = |r: Result<(), AncestorStoreError>| matches!(r, Err(AncestorStoreError::Conflict { .. }));

    assert!(store.get(&key).unwrap().is_none(), "S0: missing key reads as None");
    assert!(
        is_conflict(store.compare_and_put(key.clone(), Some(0), state(0, 1))),
        "S1: expecting a seq on a missing key is a Conflict"
    );
    store
        .compare_and_put(key.clone(), None, state(1, 1))
        .expect("S2: expected None creates a missing key");
    assert_eq!(store.get(&key).unwrap(), Some(state(1, 1)), "S2: created state reads back");
    assert!(
        is_conflict(store.compare_and_put(key.clone(), None, state(2, 1))),
        "S3: expected None on an existing key is a Conflict"
    );
    assert!(
        is_conflict(store.compare_and_put(key.clone(), Some(7), state(2, 8))),
        "S4: a wrong expected seq is a Conflict"
    );
    assert_eq!(store.get(&key).unwrap(), Some(state(1, 1)), "S4: a Conflict writes nothing");
    store
        .compare_and_put(key.clone(), Some(1), state(2, 2))
        .expect("S5: the current seq replaces the state");
    assert_eq!(store.get(&key).unwrap(), Some(state(2, 2)), "S5: replaced state reads back");

    // S6: racing writers that all expect the same seq — exactly one wins.
    let wins = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let key = key.clone();
                scope.spawn(move || store.compare_and_put(key, Some(2), state(100 + i, 3)).is_ok())
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).filter(|ok| *ok).count()
    });
    assert_eq!(wins, 1, "S6: exactly one of 8 racing writers wins");
    assert_eq!(store.get(&key).unwrap().unwrap().seq, 3, "S6: the winner's state is stored");
}

/// Batch rules every [`BatchSystemPort`] follows (plan § 2.2, § 6.1):
/// positional results, isolated per-item failures, and a listing cursor
/// that re-lists records changed during a read. A port whose
/// `list_changed_since` returns [`SyncError::Unsupported`] skips the
/// listing rules.
pub async fn assert_batch_port_contract<P: BatchSystemPort>(port: &P) {
    const ET: &str = "batch_contract";
    let item = |id: &str, n: i64, expect: Option<&str>| UpsertItem {
        canonical_id: id.into(),
        payload: UpsertPayload::Full(json!({ "n": n })),
        expect_version: expect.map(str::to_string),
        idempotency_key: idempotency_key(id, port.system_type(), "upsert", expect, &json!({ "n": n })),
    };

    // B1: upsert_many and find_many are positional.
    let written = port
        .upsert_many(ET, &[item("b1", 1, None), item("b2", 2, None), item("b3", 3, None)])
        .await;
    assert_eq!(written.len(), 3, "B1: one result per item");
    let refs: Vec<ExternalRef> = written
        .into_iter()
        .map(|r| r.expect("B1: fresh inserts succeed").ext_ref)
        .collect();
    let found = port
        .find_many_by_canonical_id(ET, &["b3".into(), "missing".into(), "b1".into()])
        .await;
    assert_eq!(found.len(), 3, "B1: one result per id");
    let ext = |r: &Result<Option<ExternalRef>, SyncError>| {
        r.as_ref().expect("B1: lookups succeed").as_ref().map(|x| x.external_id.clone())
    };
    assert_eq!(ext(&found[0]), Some(refs[2].external_id.clone()), "B1: position 0 is b3");
    assert_eq!(ext(&found[1]), None, "B1: an unknown id is None");
    assert_eq!(ext(&found[2]), Some(refs[0].external_id.clone()), "B1: position 2 is b1");

    // B2: one failed item does not fail the others.
    let bogus = ExternalRef::new(port.system_type(), "no-such-record", None);
    let fetched = port.fetch_many(ET, &[refs[0].clone(), bogus, refs[1].clone()]).await;
    assert_eq!(fetched.len(), 3, "B2: one result per ref");
    assert_eq!(fetched[0].as_ref().expect("B2: item 0 ok").canonical["n"], json!(1));
    assert!(fetched[1].is_err(), "B2: the missing record fails alone");
    assert_eq!(fetched[2].as_ref().expect("B2: item 2 ok").canonical["n"], json!(2));

    if port.capabilities().conditional_writes == ConditionalWrites::Strong {
        let mixed = port
            .upsert_many(ET, &[item("b4", 4, None), item("b1", 9, Some("stale-version")), item("b5", 5, None)])
            .await;
        assert!(mixed[0].is_ok() && mixed[2].is_ok(), "B2: the other writes land");
        assert!(
            matches!(mixed[1], Err(SyncError::StaleWrite { .. })),
            "B2: a Strong port rejects the stale item alone"
        );
    }

    // B3: listing. The cursor is taken at the start of a read.
    let first = match port.list_changed_since(ET, None, 1).await {
        Err(SyncError::Unsupported(_)) => return,
        other => other.expect("B3: listing succeeds"),
    };
    let changed = first.items[0].ext_ref.clone();
    let id = first.items[0].canonical_id.clone();
    // Modify the listed record during the read.
    port.upsert_many(ET, &[UpsertItem {
        canonical_id: id.clone().expect("B3: listed records carry their canonical id"),
        payload: UpsertPayload::Full(json!({ "n": 100 })),
        expect_version: None,
        idempotency_key: [0xB3; 32],
    }])
    .await
    .remove(0)
    .expect("B3: the mid-read write lands");
    let mut cursor: Option<Cursor> = first.next_cursor.clone();
    let mut has_more = first.has_more;
    let mut seen = vec![changed.external_id.clone()];
    while has_more {
        let page = port.list_changed_since(ET, cursor.as_ref(), 1).await.expect("B3: next page");
        seen.extend(page.items.iter().map(|r| r.ext_ref.external_id.clone()));
        cursor = page.next_cursor;
        has_more = page.has_more;
    }
    for r in &refs {
        assert!(seen.contains(&r.external_id), "B3: every record is listed");
    }
    let next = port
        .list_changed_since(ET, cursor.as_ref(), 1000)
        .await
        .expect("B3: listing from the resume cursor");
    assert!(
        next.items.iter().any(|r| r.ext_ref.external_id == changed.external_id),
        "B3: a record changed during the read is listed again"
    );
}

/// Batch store rules (plan § 6.2): `get_many` and `compare_and_put_many`
/// are positional, lease tokens increase, a stale fence is rejected
/// (`spec/tla/BatchLease.tla`), and only the lease holder saves a
/// checkpoint. Mirrors TS `assertBatchStoreContract`.
pub fn assert_batch_store_contract(store: &dyn crate::ports::ancestor::AncestorStore) {
    use crate::ports::ancestor::{AncestorKey, AncestorStoreError, CasEntry, Checkpoint, Fence, SyncState};

    let k = |id: &str| AncestorKey::new("batch_store_contract", id);
    let st = |v: i64, seq: u64| {
        let mut s = SyncState::new(json!({ "v": v }), 1);
        s.seq = seq;
        s
    };
    let fence = |token: u64, now_ms: u64| Fence { name: "L".into(), token, now_ms };
    let entry = |id: &str, expected_seq: Option<u64>, state: SyncState| CasEntry { key: k(id), expected_seq, state };
    store.compare_and_put(k("1"), None, st(1, 1)).unwrap();
    store.compare_and_put(k("2"), None, st(2, 1)).unwrap();

    // S7: get_many is positional.
    let got = store.get_many(&[k("2"), k("missing"), k("1")]).unwrap();
    assert_eq!(got.len(), 3, "S7: one result per key");
    assert_eq!(got[0].as_ref().map(|s| &s.agreed), Some(&json!({"v": 2})), "S7: position 0 is key 2");
    assert!(got[1].is_none(), "S7: a missing key is None");
    assert_eq!(got[2].as_ref().map(|s| &s.agreed), Some(&json!({"v": 1})), "S7: position 2 is key 1");

    // S8: compare_and_put_many is positional; one conflict fails alone.
    let res = store
        .compare_and_put_many(vec![entry("3", None, st(3, 1)), entry("1", Some(7), st(9, 8)), entry("2", Some(1), st(4, 2))], None)
        .unwrap();
    assert_eq!(res.len(), 3, "S8: one result per entry");
    assert!(res[0].is_ok() && res[2].is_ok(), "S8: the other entries are written");
    assert!(matches!(res[1], Err(AncestorStoreError::Conflict { .. })), "S8: the stale entry conflicts alone");
    assert_eq!(store.get(&k("1")).unwrap().unwrap().seq, 1, "S8: the stale entry wrote nothing");

    // S9: leases. Tokens increase; only the current, live token commits.
    let t1 = store.acquire_lease("L", 1000, 0).unwrap().expect("S9: a free lease is granted");
    assert_eq!(store.acquire_lease("L", 1000, 10).unwrap(), None, "S9: a held lease is refused");
    let fenced = store.compare_and_put_many(vec![entry("4", None, st(4, 1))], Some(&fence(t1, 20))).unwrap();
    assert!(fenced[0].is_ok(), "S9: the holder commits");
    assert!(store.renew_lease("L", t1, 1000, 500).unwrap(), "S9: the holder renews");
    let t2 = store.acquire_lease("L", 1000, 2000).unwrap().expect("S9: an expired lease is granted");
    assert!(t2 > t1, "S9: fencing tokens increase");
    let stale = store.compare_and_put_many(vec![entry("5", None, st(5, 1))], Some(&fence(t1, 2001)));
    assert!(matches!(stale, Err(AncestorStoreError::LeaseLost(_))), "S9: a stale token is rejected");
    assert!(store.get(&k("5")).unwrap().is_none(), "S9: a stale token writes nothing");
    assert!(!store.renew_lease("L", t1, 1000, 2002).unwrap(), "S9: a stale token cannot renew");
    store.release_lease("L", t2).unwrap();
    let t3 = store.acquire_lease("L", 1000, 2003).unwrap().expect("S9: a released lease is granted");
    assert!(t3 > t2, "S9: tokens keep increasing after a release");

    // S10: checkpoints round-trip, and only the lease holder saves one.
    let point = Checkpoint {
        a: Some(crate::ports::batch_system::Cursor { opaque: "x:1".into(), read_started_at_ms: 5 }),
        b: None,
        retry: vec!["r1".into()],
    };
    assert_eq!(store.get_checkpoint("C").unwrap(), None, "S10: no checkpoint yet");
    store.put_checkpoint("C", &point, &fence(t3, 2004)).unwrap();
    assert_eq!(store.get_checkpoint("C").unwrap(), Some(point.clone()), "S10: the checkpoint round-trips");
    let stale = store.put_checkpoint("C", &Checkpoint::default(), &fence(t2, 2005));
    assert!(matches!(stale, Err(AncestorStoreError::LeaseLost(_))), "S10: a stale token cannot save a checkpoint");
}

/// Link table rules (plan § 3.3): `get_links` and `compare_and_put_links`
/// are positional, compare-and-swap on `seq`, and refuse a stale fence.
/// Mirrors TS `assertLinkStoreContract`.
pub fn assert_link_store_contract(store: &dyn crate::ports::ancestor::AncestorStore) {
    use crate::ports::ancestor::{AncestorKey, AncestorStoreError, Fence, Link, LinkEntry, LinkStatus};

    let k = |id: &str| AncestorKey::new("link_contract", id);
    let token = store.acquire_lease("LL", 1000, 0).unwrap().expect("L1: lease granted");
    let fence = Fence { name: "LL".into(), token, now_ms: 1 };
    let pending = Link { a_id: Some("A-1".into()), b_id: None, status: LinkStatus::PendingCreateB, seq: 1 };
    let put = |key: AncestorKey, expected_seq: Option<u64>, link: Link| LinkEntry { key, expected_seq, link };
    let r = store.compare_and_put_links(vec![put(k("1"), None, pending.clone())], &fence).unwrap();
    assert!(r[0].is_ok(), "L1: a new link is written");
    let got = store.get_links(&[k("missing"), k("1")]).unwrap();
    assert_eq!(got, vec![None, Some(pending.clone())], "L1: positional; the link round-trips");

    let linked = Link { a_id: Some("A-1".into()), b_id: Some("B-7".into()), status: LinkStatus::Linked, seq: 2 };
    let res = store
        .compare_and_put_links(vec![put(k("1"), None, linked.clone()), put(k("1"), Some(1), linked.clone())], &fence)
        .unwrap();
    assert!(matches!(res[0], Err(AncestorStoreError::Conflict { .. })), "L2: a stale seq conflicts");
    assert!(res[1].is_ok(), "L2: the current seq writes");
    assert_eq!(store.get_links(&[k("1")]).unwrap()[0], Some(linked), "L2: the write is kept");

    let stale = Fence { name: "LL".into(), token: token + 1, now_ms: 2 };
    let r = store.compare_and_put_links(vec![put(k("2"), None, pending)], &stale);
    assert!(matches!(r, Err(AncestorStoreError::LeaseLost(_))), "L3: a stale token is rejected");
}
