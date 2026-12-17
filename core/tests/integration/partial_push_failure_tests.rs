//! Partial push failure — the ancestor must stay frozen when any push fails.
//!
//! These tests pin down the single most load-bearing ordering rule in the
//! library (App.md § 05, `New claude.md` invariant #4): the ancestor
//! advances only after **all** pushes confirm. If side A's push succeeds
//! but side B's fails mid-sequence, the ancestor must not move, so the
//! next cycle re-derives everything from current state.
//!
//! Side A will still carry its write — that's the honest consequence of
//! sequential (non-two-phase-commit) pushes. Replay is the recovery.

use async_trait::async_trait;
use diff_fusion::adapters::test_memory::TestMemoryAdapter;
use diff_fusion::adapters::in_memory_ancestor::InMemoryAncestorStore;
use diff_fusion::adapters::in_memory_escalation::InMemoryEscalationQueue;
use diff_fusion::application::orchestrator::{CycleOutcome, Orchestrator};
use diff_fusion::application::policy::{OwnedBy, PolicyMap};
use diff_fusion::domain::error::SyncError;
use diff_fusion::ports::ancestor::{SyncState, AncestorKey, AncestorStore};
use diff_fusion::ports::escalation::EscalationQueue;
use diff_fusion::ports::system::{ExternalRef, SystemPort};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const ENTITY: &str = "purchase_order";
const ID: &str = "PO-1";
const NOW: u64 = 1_700_000_000_000;

/// Test adapter that delegates to an inner `TestMemoryAdapter` for fetch
/// and find operations, but forces every `upsert` to fail with
/// [`SyncError::StaleWrite`]. Call `allow_upsert()` to flip it into a
/// passthrough (used to test recovery).
#[derive(Clone)]
struct FailingUpsertAdapter {
    inner: TestMemoryAdapter,
    fail: Arc<Mutex<bool>>,
}

impl FailingUpsertAdapter {
    fn new(inner: TestMemoryAdapter) -> Self {
        Self {
            inner,
            fail: Arc::new(Mutex::new(true)),
        }
    }

    fn allow_upsert(&self) {
        *self.fail.lock().unwrap() = false;
    }
}

#[async_trait]
impl SystemPort for FailingUpsertAdapter {
    fn system_type(&self) -> &str {
        self.inner.system_type()
    }

    fn capabilities(&self) -> diff_fusion::ports::system::Capabilities {
        self.inner.capabilities()
    }

    async fn fetch(
        &self,
        entity_type: &str,
        ext: &ExternalRef,
    ) -> Result<(Value, ExternalRef), SyncError> {
        self.inner.fetch(entity_type, ext).await
    }

    async fn find_by_canonical_id(
        &self,
        entity_type: &str,
        canonical_id: &str,
    ) -> Result<Option<ExternalRef>, SyncError> {
        self.inner.find_by_canonical_id(entity_type, canonical_id).await
    }

    async fn upsert(
        &self,
        entity_type: &str,
        canonical_id: &str,
        canonical: &diff_fusion::ports::system::UpsertPayload,
        expect_version: Option<&str>,
        idempotency_key: &[u8; 32],
    ) -> Result<diff_fusion::ports::system::UpsertOutcome, SyncError> {
        if *self.fail.lock().unwrap() {
            return Err(SyncError::stale(
                self.inner.system_type(),
                Some("forced".into()),
                "FailingUpsertAdapter: upsert forced to fail",
            ));
        }
        self.inner
            .upsert(entity_type, canonical_id, canonical, expect_version, idempotency_key)
            .await
    }

    async fn was_applied(
        &self,
        entity_type: &str,
        canonical_id: &str,
        idempotency_key: &[u8; 32],
    ) -> Result<Option<bool>, SyncError> {
        self.inner.was_applied(entity_type, canonical_id, idempotency_key).await
    }
}

#[tokio::test]
async fn partial_failure_commits_decision_and_keeps_b_pending() {
    // side_a is a normal in-memory adapter; side_b fails every upsert.
    // Setup: ancestor=10, a=15 (changed), b=10 (unchanged). OwnedBy A
    // resolves to 15. Cycle tries to push to B (stale side); B refuses.
    // The orchestrator must:
    //   (1) surface the StaleWrite error,
    //   (2) commit the decision as `agreed` with B's write pending, and
    //       keep B's base at the value B still holds (plan § 1.2; before
    //       0.2 the single ancestor stayed frozen instead).
    let inner_a = TestMemoryAdapter::new("sys_a");
    let inner_b = TestMemoryAdapter::new("sys_b");
    inner_a.seed(ENTITY, ID, json!({"price": 15}));
    inner_b.seed(ENTITY, ID, json!({"price": 10}));

    let side_b = FailingUpsertAdapter::new(inner_b.clone());

    let ancestor = Arc::new(InMemoryAncestorStore::new());
    ancestor
        .compare_and_put(
            AncestorKey::new(ENTITY, ID), None,
            SyncState::new(json!({"price": 10}), NOW - 1),
        )
        .unwrap();
    let escalation = Arc::new(InMemoryEscalationQueue::new());

    let policies = PolicyMap::new().with("price", Box::new(OwnedBy::new("sys_a")));
    let orch = Orchestrator::new(
        inner_a.clone(),
        side_b,
        ancestor.clone() as Arc<dyn AncestorStore>,
        policies,
        escalation.clone() as Arc<dyn EscalationQueue>,
    ).unwrap();

    let result = orch.run_cycle_at(ENTITY, ID, NOW).await;

    // (1) StaleWrite surfaces to the caller.
    match result {
        Err(SyncError::StaleWrite { .. }) => {}
        other => panic!("expected StaleWrite, got {other:?}"),
    }

    // (2) The decision is committed; B's write is pending; B's base is
    //     still what B holds.
    let state = ancestor.get(&AncestorKey::new(ENTITY, ID)).unwrap().unwrap();
    assert_eq!(state.agreed, json!({"price": 15}), "decision is committed");
    assert_eq!(state.base_a, json!({"price": 15}));
    assert_eq!(state.base_b, json!({"price": 10}), "B's base must not advance");
    assert_eq!(state.pending_b.len(), 1, "B's write stays pending");
    assert_eq!(state.pending_b[0].value, json!({"price": 15}));
    assert!(state.pending_a.is_empty());
}

#[tokio::test]
async fn partial_failure_side_a_still_carries_its_write() {
    // Honest accounting: A pushes before B in the current cycle. So when
    // B's push fails, A already received its write. The recovery path
    // (second test below) relies on this being the case.
    let inner_a = TestMemoryAdapter::new("sys_a");
    let inner_b = TestMemoryAdapter::new("sys_b");
    // A needs to be stale-relative-to-merged so the cycle actually pushes
    // to A. Use ancestor=10, a=5 (A regressed), b=10. OwnedBy A resolves
    // to 5 → A already has 5, but wait — need A to receive a write.
    //
    // Simpler: Additive policy with both moved, so merged != either view.
    inner_a.seed(ENTITY, ID, json!({"qty": 13})); // +3
    inner_b.seed(ENTITY, ID, json!({"qty": 12})); // +2
    let side_b = FailingUpsertAdapter::new(inner_b.clone());

    let ancestor = Arc::new(InMemoryAncestorStore::new());
    ancestor
        .compare_and_put(
            AncestorKey::new(ENTITY, ID), None,
            SyncState::new(json!({"qty": 10}), NOW - 1),
        )
        .unwrap();
    let escalation = Arc::new(InMemoryEscalationQueue::new());

    let policies = PolicyMap::new()
        .with("qty", Box::new(diff_fusion::application::policy::Additive));
    let orch = Orchestrator::new(
        inner_a.clone(),
        side_b,
        ancestor.clone() as Arc<dyn AncestorStore>,
        policies,
        escalation.clone() as Arc<dyn EscalationQueue>,
    ).unwrap();

    let _ = orch.run_cycle_at(ENTITY, ID, NOW).await;

    // Merged value = 10 + 3 + 2 = 15. A got pushed first and accepted.
    // B's push failed. A's state reflects the merged value; B's does not.
    let (a_view, _) = inner_a
        .fetch(
            ENTITY,
            &inner_a.find_by_canonical_id(ENTITY, ID).await.unwrap().unwrap(),
        )
        .await
        .unwrap();
    let (b_view, _) = inner_b
        .fetch(
            ENTITY,
            &inner_b.find_by_canonical_id(ENTITY, ID).await.unwrap().unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        a_view,
        json!({"qty": 15.0}),
        "A's push happened before B failed — A has the merged state"
    );
    assert_eq!(
        b_view,
        json!({"qty": 12}),
        "B's push failed — B retains its pre-cycle state"
    );
}

#[tokio::test]
async fn replay_after_partial_failure_converges_b() {
    // The recovery path: after a partial failure, the ancestor is still
    // pre-cycle. Side A carries the write, side B does not. When B comes
    // back (allow_upsert), the next cycle re-derives from current state
    // and pushes to B without double-applying A's delta.
    //
    // This test uses OwnedBy rather than Additive — Additive has a known
    // double-count issue under partial failure (A's delta is already
    // baked into the new-A view). OwnedBy is idempotent under replay and
    // captures the structural guarantee: cycles ARE self-healing.
    let inner_a = TestMemoryAdapter::new("sys_a");
    let inner_b = TestMemoryAdapter::new("sys_b");
    inner_a.seed(ENTITY, ID, json!({"price": 15}));
    inner_b.seed(ENTITY, ID, json!({"price": 10}));

    let side_b = FailingUpsertAdapter::new(inner_b.clone());

    let ancestor = Arc::new(InMemoryAncestorStore::new());
    ancestor
        .compare_and_put(
            AncestorKey::new(ENTITY, ID), None,
            SyncState::new(json!({"price": 10}), NOW - 1),
        )
        .unwrap();
    let escalation = Arc::new(InMemoryEscalationQueue::new());

    let policies = PolicyMap::new().with("price", Box::new(OwnedBy::new("sys_a")));
    let orch = Orchestrator::new(
        inner_a.clone(),
        side_b.clone(),
        ancestor.clone() as Arc<dyn AncestorStore>,
        policies,
        escalation.clone() as Arc<dyn EscalationQueue>,
    ).unwrap();

    // First cycle: B fails, ancestor stays at 10.
    let first = orch.run_cycle_at(ENTITY, ID, NOW).await;
    assert!(matches!(first, Err(SyncError::StaleWrite { .. })));

    // Fix side B and replay.
    side_b.allow_upsert();
    let second = orch.run_cycle_at(ENTITY, ID, NOW + 1).await.unwrap();

    match second {
        CycleOutcome::Synced { pushed_to } => {
            assert!(
                pushed_to.contains(&"sys_b".to_string()),
                "replay must push to B: {pushed_to:?}"
            );
        }
        other => panic!("expected Synced on replay, got {other:?}"),
    }

    // B now has the merged value.
    let (b_view, _) = inner_b
        .fetch(
            ENTITY,
            &inner_b.find_by_canonical_id(ENTITY, ID).await.unwrap().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(b_view, json!({"price": 15}));

    // Ancestor finally advanced — to the merged value, with the replay
    // timestamp.
    let anc = ancestor.get(&AncestorKey::new(ENTITY, ID)).unwrap().unwrap();
    assert_eq!(anc.agreed, json!({"price": 15}));
    assert_eq!(anc.updated_at_ms, NOW + 1);
}

// ---------------------------------------------------------------------------
// Plan § 1.1 — double-apply after a partial push failure.
//
// These tests FAIL on the single-ancestor orchestrator: the ancestor stays
// frozen after B's push fails, so the retry re-applies A's already-merged
// delta. They pass once § 1.2 (per-side sync state) lands.
// ---------------------------------------------------------------------------

/// Upsert passes through to `inner` (the write lands) but the first call
/// reports a timeout — a lost response.
#[derive(Clone)]
struct LostResponseAdapter {
    inner: TestMemoryAdapter,
    lose_next: Arc<Mutex<bool>>,
}

#[async_trait]
impl SystemPort for LostResponseAdapter {
    fn system_type(&self) -> &str {
        self.inner.system_type()
    }

    fn capabilities(&self) -> diff_fusion::ports::system::Capabilities {
        self.inner.capabilities()
    }

    async fn fetch(
        &self,
        entity_type: &str,
        ext: &ExternalRef,
    ) -> Result<(Value, ExternalRef), SyncError> {
        self.inner.fetch(entity_type, ext).await
    }

    async fn find_by_canonical_id(
        &self,
        entity_type: &str,
        canonical_id: &str,
    ) -> Result<Option<ExternalRef>, SyncError> {
        self.inner.find_by_canonical_id(entity_type, canonical_id).await
    }

    async fn upsert(
        &self,
        entity_type: &str,
        canonical_id: &str,
        canonical: &diff_fusion::ports::system::UpsertPayload,
        expect_version: Option<&str>,
        idempotency_key: &[u8; 32],
    ) -> Result<diff_fusion::ports::system::UpsertOutcome, SyncError> {
        let r = self
            .inner
            .upsert(entity_type, canonical_id, canonical, expect_version, idempotency_key)
            .await?;
        let mut lose = self.lose_next.lock().unwrap();
        if *lose {
            *lose = false;
            return Err(SyncError::transient("LostResponseAdapter: timeout after write landed"));
        }
        Ok(r)
    }

    async fn was_applied(
        &self,
        entity_type: &str,
        canonical_id: &str,
        idempotency_key: &[u8; 32],
    ) -> Result<Option<bool>, SyncError> {
        self.inner.was_applied(entity_type, canonical_id, idempotency_key).await
    }
}

async fn view(side: &TestMemoryAdapter) -> Value {
    let r = side.find_by_canonical_id(ENTITY, ID).await.unwrap().unwrap();
    side.fetch(ENTITY, &r).await.unwrap().0
}

fn qty(v: &Value) -> f64 {
    v["qty"].as_f64().expect("qty is a number")
}

fn seeded_ancestor(canonical: Value) -> Arc<InMemoryAncestorStore> {
    let ancestor = Arc::new(InMemoryAncestorStore::new());
    ancestor
        .compare_and_put(AncestorKey::new(ENTITY, ID), None, SyncState::new(canonical, NOW - 1))
        .unwrap();
    ancestor
}

#[tokio::test]
async fn additive_retry_after_partial_failure_does_not_double_apply() {
    // ancestor 10, A 12 (+2), B 13 (+3). Push to A succeeds, push to B
    // fails. Allow B, run again. Both sides end at 15, not 18.
    let inner_a = TestMemoryAdapter::new("sys_a");
    let inner_b = TestMemoryAdapter::new("sys_b");
    inner_a.seed(ENTITY, ID, json!({"qty": 12}));
    inner_b.seed(ENTITY, ID, json!({"qty": 13}));
    let side_b = FailingUpsertAdapter::new(inner_b.clone());

    let orch = Orchestrator::new(
        inner_a.clone(),
        side_b.clone(),
        seeded_ancestor(json!({"qty": 10})) as Arc<dyn AncestorStore>,
        PolicyMap::new().with("qty", Box::new(diff_fusion::application::policy::Additive)),
        Arc::new(InMemoryEscalationQueue::new()) as Arc<dyn EscalationQueue>,
    ).unwrap();

    assert!(orch.run_cycle_at(ENTITY, ID, NOW).await.is_err());
    side_b.allow_upsert();
    orch.run_cycle_at(ENTITY, ID, NOW + 1).await.unwrap();

    assert_eq!(qty(&view(&inner_a).await), 15.0, "A");
    assert_eq!(qty(&view(&inner_b).await), 15.0, "B");
}

#[tokio::test]
async fn append_retry_after_partial_failure_keeps_each_item_once() {
    // ancestor [x], A adds a1, B adds b1. Push to B fails, then retry.
    let inner_a = TestMemoryAdapter::new("sys_a");
    let inner_b = TestMemoryAdapter::new("sys_b");
    inner_a.seed(ENTITY, ID, json!({"notes": ["x", "a1"]}));
    inner_b.seed(ENTITY, ID, json!({"notes": ["x", "b1"]}));
    let side_b = FailingUpsertAdapter::new(inner_b.clone());

    let orch = Orchestrator::new(
        inner_a.clone(),
        side_b.clone(),
        seeded_ancestor(json!({"notes": ["x"]})) as Arc<dyn AncestorStore>,
        PolicyMap::new().with("notes", Box::new(diff_fusion::application::policy::Append)),
        Arc::new(InMemoryEscalationQueue::new()) as Arc<dyn EscalationQueue>,
    ).unwrap();

    assert!(orch.run_cycle_at(ENTITY, ID, NOW).await.is_err());
    side_b.allow_upsert();
    orch.run_cycle_at(ENTITY, ID, NOW + 1).await.unwrap();

    let expected = json!({"notes": ["x", "a1", "b1"]});
    assert_eq!(view(&inner_a).await, expected, "A");
    assert_eq!(view(&inner_b).await, expected, "B");
}

#[tokio::test]
async fn lost_response_is_not_counted_as_a_user_change() {
    // ancestor 10, A 12, B 13. The push to B lands, but B reports a
    // timeout. The next cycle must not read B's 15 as a user change.
    let inner_a = TestMemoryAdapter::new("sys_a");
    let inner_b = TestMemoryAdapter::new("sys_b");
    inner_a.seed(ENTITY, ID, json!({"qty": 12}));
    inner_b.seed(ENTITY, ID, json!({"qty": 13}));
    let side_b = LostResponseAdapter {
        inner: inner_b.clone(),
        lose_next: Arc::new(Mutex::new(true)),
    };

    let orch = Orchestrator::new(
        inner_a.clone(),
        side_b,
        seeded_ancestor(json!({"qty": 10})) as Arc<dyn AncestorStore>,
        PolicyMap::new().with("qty", Box::new(diff_fusion::application::policy::Additive)),
        Arc::new(InMemoryEscalationQueue::new()) as Arc<dyn EscalationQueue>,
    ).unwrap();

    assert!(orch.run_cycle_at(ENTITY, ID, NOW).await.is_err());
    assert_eq!(qty(&view(&inner_b).await), 15.0, "B's write landed");

    orch.run_cycle_at(ENTITY, ID, NOW + 1).await.unwrap();
    assert_eq!(qty(&view(&inner_a).await), 15.0, "A");
    assert_eq!(qty(&view(&inner_b).await), 15.0, "B");
}

#[tokio::test]
async fn user_edit_between_failed_push_and_retry_is_merged_once() {
    // ancestor 10, A 12 (+2), B 13 (+3). Push to B fails. A user then adds
    // +2 on B (13 -> 15). The retry must count A's +2, B's +3 and the
    // user's +2 exactly once each: 17 on both sides.
    let inner_a = TestMemoryAdapter::new("sys_a");
    let inner_b = TestMemoryAdapter::new("sys_b");
    inner_a.seed(ENTITY, ID, json!({"qty": 12}));
    inner_b.seed(ENTITY, ID, json!({"qty": 13}));
    let side_b = FailingUpsertAdapter::new(inner_b.clone());

    let orch = Orchestrator::new(
        inner_a.clone(),
        side_b.clone(),
        seeded_ancestor(json!({"qty": 10})) as Arc<dyn AncestorStore>,
        PolicyMap::new().with("qty", Box::new(diff_fusion::application::policy::Additive)),
        Arc::new(InMemoryEscalationQueue::new()) as Arc<dyn EscalationQueue>,
    ).unwrap();

    assert!(orch.run_cycle_at(ENTITY, ID, NOW).await.is_err());

    // User edit on B, outside the sync (no expected version).
    let user_key = [7u8; 32];
    inner_b.upsert(ENTITY, ID, &diff_fusion::ports::system::UpsertPayload::Full(json!({"qty": 15})), None, &user_key).await.unwrap();

    side_b.allow_upsert();
    orch.run_cycle_at(ENTITY, ID, NOW + 1).await.unwrap();

    assert_eq!(qty(&view(&inner_a).await), 17.0, "A");
    assert_eq!(qty(&view(&inner_b).await), 17.0, "B");
}
