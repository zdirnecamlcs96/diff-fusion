//! A write list holds no `(path, null)` for a field the side does not hold.

use async_trait::async_trait;
use diff_fusion::adapters::in_memory_ancestor::InMemoryAncestorStore;
use diff_fusion::adapters::in_memory_escalation::InMemoryEscalationQueue;
use diff_fusion::adapters::test_memory::TestMemoryAdapter;
use diff_fusion::application::orchestrator::{CycleOutcome, Orchestrator};
use diff_fusion::application::policy::{OwnedBy, PolicyMap};
use diff_fusion::domain::error::SyncError;
use diff_fusion::drivers::wire::decide_batch_impl;
use diff_fusion::ports::system::{
    Capabilities, ExternalRef, SystemPort, UpsertOutcome, UpsertPayload,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const CTX: &str = r#"{"system_a":"sys_a","system_b":"sys_b"}"#;
const ENTITY: &str = "purchase_order";
const ID: &str = "PO-1";
const NOW: u64 = 1_700_000_000_000;

/// `decide_batch` of one record under `default: owned_by sys_a`.
fn decide(agreed: Value, base_a: Value, a: Value, base_b: Value, b: Value) -> Value {
    let items = json!([{
        "canonical_id": "r1",
        "agreed": agreed, "base_a": base_a, "a": a, "base_b": base_b, "b": b,
    }]);
    let policies = json!({"fields": {}, "default": {"kind": "owned_by", "system": "sys_a"}});
    let out = decide_batch_impl(&items.to_string(), &policies.to_string(), CTX).unwrap();
    serde_json::from_str::<Value>(&out).unwrap()[0].clone()
}

#[test]
fn a_side_that_never_held_a_rejected_field_is_not_told_to_write_null() {
    let y = json!({"y": 2});
    let out = decide(y.clone(), y.clone(), y.clone(), y.clone(), json!({"x": 1, "y": 2}));
    assert_eq!(out.get("push_a"), None);
    assert_eq!(out["push_b"], json!([{"path": "x", "value": null}]));
    assert_eq!(out["agreed_new"], json!({"x": null, "y": 2}));
}

#[test]
fn sides_that_removed_the_null_key_get_no_write() {
    let y = json!({"y": 2});
    let out = decide(json!({"x": null, "y": 2}), y.clone(), y.clone(), y.clone(), y.clone());
    assert_eq!(out.get("push_a"), None);
    assert_eq!(out.get("push_b"), None);
}

#[test]
fn a_side_that_holds_a_value_is_still_told_to_remove_it() {
    let held = json!({"x": 1, "y": 2});
    for agreed in [json!({"y": 2}), json!({"x": null, "y": 2})] {
        let out = decide(agreed, held.clone(), held.clone(), held.clone(), held.clone());
        assert_eq!(out["push_a"], json!([{"path": "x", "value": null}]));
        assert_eq!(out["push_b"], json!([{"path": "x", "value": null}]));
    }
}

/// A [`TestMemoryAdapter`] that records its upserts and, with `drop_nulls`,
/// never returns a `null` field from `fetch`.
#[derive(Clone)]
struct Recording {
    inner: TestMemoryAdapter,
    drop_nulls: bool,
    fills_x: bool,
    upserts: Arc<Mutex<Vec<UpsertPayload>>>,
}

impl Recording {
    fn new(system: &str, drop_nulls: bool) -> Self {
        let inner = TestMemoryAdapter::new(system);
        inner.seed(ENTITY, ID, json!({"y": 2}));
        Self { inner, drop_nulls, fills_x: false, upserts: Arc::default() }
    }

    fn filling_x(mut self) -> Self {
        self.fills_x = true;
        self
    }

    fn take_upserts(&self) -> Vec<UpsertPayload> {
        std::mem::take(&mut self.upserts.lock().unwrap())
    }
}

#[async_trait]
impl SystemPort for Recording {
    fn system_type(&self) -> &str {
        self.inner.system_type()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    async fn fetch(
        &self,
        entity_type: &str,
        ext: &ExternalRef,
    ) -> Result<(Value, ExternalRef), SyncError> {
        let (mut value, ext) = self.inner.fetch(entity_type, ext).await?;
        if self.drop_nulls {
            value.as_object_mut().unwrap().retain(|_, v| !v.is_null());
        }
        Ok((value, ext))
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
        payload: &UpsertPayload,
        expect_version: Option<&str>,
        idempotency_key: &[u8; 32],
    ) -> Result<UpsertOutcome, SyncError> {
        self.upserts.lock().unwrap().push(payload.clone());
        let mut out = self
            .inner
            .upsert(entity_type, canonical_id, payload, expect_version, idempotency_key)
            .await?;
        if self.fills_x {
            let ext = self.inner.find_by_canonical_id(entity_type, canonical_id).await?.unwrap();
            if self.inner.fetch(entity_type, &ext).await?.0.get("x").is_none() {
                self.inner.user_edit(entity_type, canonical_id, &[("x".into(), json!(1))]);
            }
            out.confirmed = Some(self.inner.fetch(entity_type, &ext).await?.0);
        }
        Ok(out)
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

fn orchestrator(
    a: &Recording,
    b: &Recording,
    policies: PolicyMap,
) -> Orchestrator<Recording, Recording> {
    Orchestrator::new(
        a.clone(),
        b.clone(),
        Arc::new(InMemoryAncestorStore::new()),
        policies,
        Arc::new(InMemoryEscalationQueue::new()),
    )
    .unwrap()
}

fn owned_by_a() -> PolicyMap {
    PolicyMap::new().with_default(Box::new(OwnedBy::new("sys_a")))
}

async fn cycle(orch: &Orchestrator<Recording, Recording>, n: u64) -> CycleOutcome {
    orch.run_cycle_at(ENTITY, ID, NOW + n).await.unwrap()
}

#[tokio::test]
async fn the_owner_is_not_written_for_a_field_it_never_held() {
    let (a, b) = (Recording::new("sys_a", false), Recording::new("sys_b", false));
    let orch = orchestrator(&a, &b, owned_by_a());
    cycle(&orch, 1).await;
    b.inner.user_edit(ENTITY, ID, &[("x".into(), json!(1))]);
    cycle(&orch, 2).await;
    assert_eq!(a.take_upserts(), []);
    assert_eq!(b.take_upserts(), [UpsertPayload::Patch(vec![("x".into(), Value::Null)])]);
}

#[tokio::test]
async fn a_patch_for_another_field_does_not_name_the_missing_one() {
    let (a, b) = (Recording::new("sys_a", false), Recording::new("sys_b", false));
    let policies = owned_by_a().with("y", Box::new(OwnedBy::new("sys_b")));
    let orch = orchestrator(&a, &b, policies);
    cycle(&orch, 1).await;
    b.inner.user_edit(ENTITY, ID, &[("x".into(), json!(1)), ("y".into(), json!(3))]);
    cycle(&orch, 2).await;
    assert_eq!(a.take_upserts(), [UpsertPayload::Patch(vec![("y".into(), json!(3))])]);
}

#[tokio::test]
async fn a_side_that_drops_null_fields_settles() {
    let (a, b) = (Recording::new("sys_a", true), Recording::new("sys_b", false));
    let orch = orchestrator(&a, &b, owned_by_a());
    cycle(&orch, 1).await;
    b.inner.user_edit(ENTITY, ID, &[("x".into(), json!(1))]);
    cycle(&orch, 2).await;
    a.take_upserts();
    b.take_upserts();
    for n in 3..=5 {
        assert_eq!(cycle(&orch, n).await, CycleOutcome::NoOp, "cycle {n}");
        assert_eq!(a.take_upserts(), [], "cycle {n}");
        assert_eq!(b.take_upserts(), [], "cycle {n}");
    }
}

#[tokio::test]
async fn an_owners_null_reaches_a_side_that_saved_a_default() {
    let (a, b) = (Recording::new("sys_a", false).filling_x(), Recording::new("sys_b", false));
    let owned_by_b = PolicyMap::new().with_default(Box::new(OwnedBy::new("sys_b")));
    let orch = orchestrator(&a, &b, owned_by_b);
    cycle(&orch, 1).await;
    b.inner.user_edit(ENTITY, ID, &[("y".into(), json!(3))]);
    cycle(&orch, 2).await;
    cycle(&orch, 3).await;
    a.take_upserts();
    b.inner.user_edit(ENTITY, ID, &[("x".into(), Value::Null)]);
    for n in 4..=7 {
        cycle(&orch, n).await;
    }
    assert_eq!(a.take_upserts(), [UpsertPayload::Patch(vec![("x".into(), Value::Null)])]);
}
