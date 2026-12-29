//! The Rust batch orchestrator. Mirrors
//! sdk/typescript/tests/integration/batchOrchestrator.test.ts and
//! batchCreateLinkDelete.test.ts.

use async_trait::async_trait;
use diff_fusion::adapters::in_memory_ancestor::InMemoryAncestorStore;
use diff_fusion::adapters::test_memory::TestMemoryAdapter;
use diff_fusion::application::batch_orchestrator::{
    BatchClock, BatchInput, BatchOrchestrator, DeletePolicy, LeaseOutcome, RateLimit,
};
use diff_fusion::application::policy::PolicyDocument;
use diff_fusion::domain::error::SyncError;
use diff_fusion::ports::ancestor::{AncestorKey, AncestorStore, LinkStatus, SyncState};
use diff_fusion::ports::batch_system::BatchSystemPort;
use diff_fusion::ports::system::{SystemPort, UpsertPayload};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

const ET: &str = "purchase_order";

fn id(i: usize) -> String {
    format!("po-{i:04}")
}

struct VClock(TestMemoryAdapter, TestMemoryAdapter);

#[async_trait]
impl BatchClock for VClock {
    fn now_ms(&self) -> u64 {
        self.0.clock_ms().max(self.1.clock_ms())
    }
    async fn sleep(&self, ms: u64) {
        self.0.advance_clock(ms);
        self.1.advance_clock(ms);
    }
}

fn policies(v: Value) -> PolicyDocument {
    serde_json::from_value(v).unwrap()
}

struct World {
    a: TestMemoryAdapter,
    b: TestMemoryAdapter,
    store: Arc<InMemoryAncestorStore>,
    n: usize,
}

impl World {
    fn orch(&self) -> BatchOrchestrator<TestMemoryAdapter, TestMemoryAdapter> {
        BatchOrchestrator::new(
            self.a.clone(),
            self.b.clone(),
            self.store.clone(),
            policies(json!({"fields": {
                "qty": {"kind": "additive"},
                "price": {"kind": "owned_by", "system": "sys_a"},
                "note": {"kind": "owned_by", "system": "sys_b"},
            }})),
        )
        .with_clock(Arc::new(VClock(self.a.clone(), self.b.clone())))
        .with_random(|| 0.5)
    }
}

/// n linked, settled records; a first run establishes the cursors.
async fn world(n: usize, a: TestMemoryAdapter, b: TestMemoryAdapter) -> World {
    let store = Arc::new(InMemoryAncestorStore::new());
    for i in 0..n {
        let doc = json!({"qty": i, "price": 1, "note": "x"});
        a.seed(ET, &id(i), doc.clone());
        b.seed(ET, &id(i), doc.clone());
        store.compare_and_put(AncestorKey::new(ET, id(i)), None, SyncState::new(doc, 0)).unwrap();
    }
    let w = World { a, b, store, n };
    let first = w.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert_eq!(first.lease, LeaseOutcome::Acquired);
    w
}

fn adapters() -> (TestMemoryAdapter, TestMemoryAdapter) {
    (
        TestMemoryAdapter::new("sys_a").with_max_batch_size(100),
        TestMemoryAdapter::new("sys_b").with_max_batch_size(100),
    )
}

/// Equality as the diff sees it: `3` equals `3.0` (Additive yields floats).
fn same(x: Option<Value>, y: Option<Value>) -> bool {
    match (x, y) {
        (Some(x), Some(y)) => diff_fusion::domain::compare::compare_json(&x, &y).is_empty(),
        (x, y) => x == y,
    }
}

async fn doc(side: &TestMemoryAdapter, cid: &str) -> Option<Value> {
    let r = side.find_by_canonical_id(ET, cid).await.unwrap()?;
    Some(side.fetch(ET, &r).await.unwrap().0)
}

async fn patch(side: &TestMemoryAdapter, cid: &str, changes: Vec<(&str, Value)>, k: u8) {
    let changes = changes.into_iter().map(|(p, v)| (p.to_string(), v)).collect();
    side.upsert(ET, cid, &UpsertPayload::Patch(changes), None, &[k; 32]).await.unwrap();
}

/// Edit 10% of records on each side (overlapping on every 20th).
async fn edit_ten_percent(w: &World) -> Vec<String> {
    let mut touched = Vec::new();
    for i in (0..w.n).step_by(10) {
        let k = (i % 251) as u8;
        patch(&w.a, &id(i), vec![("price", json!(2)), ("qty", json!(i + 1))], k).await;
        let j = if i % 20 == 0 { i } else { i + 5 };
        patch(&w.b, &id(j), vec![("note", json!("y")), ("qty", json!(j + 2))], k).await;
        touched.push(id(i));
        touched.push(id(j));
    }
    touched.sort();
    touched.dedup();
    touched
}

async fn expect_converged(w: &World, ids: &[String]) {
    for cid in ids {
        let state = w.store.get(&AncestorKey::new(ET, cid.clone())).unwrap().unwrap();
        assert!(same(doc(&w.a, cid).await, Some(state.agreed.clone())), "{cid} on A");
        assert!(same(doc(&w.b, cid).await, Some(state.agreed.clone())), "{cid} on B");
        assert!(state.pending_a.is_empty() && state.pending_b.is_empty(), "{cid} pending");
    }
}

#[tokio::test]
async fn thousand_records_converge_in_one_run_under_point_two_calls() {
    let (a, b) = adapters();
    let w = world(1000, a, b).await;
    let touched = edit_ten_percent(&w).await;
    let (a0, b0) = (w.a.api_calls(), w.b.api_calls());

    let report = w.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    let (ca, cb) = (w.a.api_calls() - a0, w.b.api_calls() - b0);

    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.synced, touched.len());
    expect_converged(&w, &touched).await;
    assert!(same(doc(&w.a, &id(0)).await, Some(json!({"qty": 3, "price": 2, "note": "y"}))));
    assert_eq!((report.api_calls.a, report.api_calls.b), (ca, cb));
    assert!((ca as f64) / (w.n as f64) < 0.2);
    assert!((cb as f64) / (w.n as f64) < 0.2);
}

#[tokio::test]
async fn item_failures_stay_pending_and_the_next_run_fixes_them() {
    let (a, b) = adapters();
    let w = world(200, a, b).await;
    let touched = edit_ten_percent(&w).await;
    w.b.fail_upserts_for(&["po-0010", "po-0030"]);

    let mut report = w.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    report.failed.sort();
    assert_eq!(report.failed, vec!["po-0010", "po-0030"]);
    for cid in ["po-0010", "po-0030"] {
        let s = w.store.get(&AncestorKey::new(ET, cid)).unwrap().unwrap();
        assert_eq!(s.pending_b.len(), 1);
    }

    w.b.clear_injected_failures();
    let next = w.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert!(next.failed.is_empty());
    expect_converged(&w, &touched).await;
}

#[tokio::test]
async fn crash_after_commit_the_next_run_applies_pending_writes_once() {
    let (a, b) = adapters();
    let w = world(100, a, b).await;
    let touched = edit_ten_percent(&w).await;
    let crashing = w.orch().with_after_commit(|| Err(SyncError::transient("crash")));
    assert!(crashing.run_batch(ET, BatchInput::ChangedSince).await.is_err());

    VClock(w.a.clone(), w.b.clone()).sleep(120_000).await;
    let report = w.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert_eq!(report.lease, LeaseOutcome::Acquired);
    assert!(report.failed.is_empty());
    expect_converged(&w, &touched).await;
    let listed = w.b.list_changed_since(ET, None, 10_000).await.unwrap();
    assert_eq!(listed.items.len(), w.n, "no duplicates");
}

#[tokio::test]
async fn rate_limited_adapter_finishes_with_no_unhandled_429() {
    let a = TestMemoryAdapter::new("sys_a").with_max_batch_size(100).with_rate_limit(10).with_latency_ms(200);
    let b = TestMemoryAdapter::new("sys_b").with_max_batch_size(100).with_rate_limit(10).with_latency_ms(200);
    let w = world(300, a, b).await;
    let touched = edit_ten_percent(&w).await;
    w.a.advance_clock(5_000);
    w.b.advance_clock(5_000);
    let limit = RateLimit { requests_per_second: 10.0, burst: 10.0 };
    let limits = HashMap::from([("sys_a".to_string(), limit), ("sys_b".to_string(), limit)]);
    let report = w.orch().with_rate_limits(limits).run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    expect_converged(&w, &touched).await;
}

#[tokio::test]
async fn a_held_lease_makes_the_runner_exit_without_writing() {
    let (a, b) = adapters();
    let w = world(100, a, b).await;
    edit_ten_percent(&w).await;
    let now = w.a.clock_ms().max(w.b.clock_ms());
    let token = w.store.acquire_lease(&format!("batch:{ET}"), 60_000, now).unwrap();
    assert!(token.is_some(), "another runner holds the lease");
    let report = w.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert_eq!(report.lease, LeaseOutcome::Held);
    assert_eq!((report.api_calls.a, report.api_calls.b), (0, 0));
    assert_eq!(report.seen, 0);
}

#[tokio::test]
async fn an_id_list_runs_without_cursors() {
    let (a, b) = adapters();
    let w = world(50, a, b).await;
    patch(&w.a, "po-0007", vec![("price", json!(9))], 7).await;
    let report = w
        .orch()
        .run_batch(ET, BatchInput::Ids(vec!["po-0007".into(), "po-0008".into()]))
        .await
        .unwrap();
    assert_eq!((report.seen, report.synced, report.noop), (2, 1, 1));
    expect_converged(&w, &["po-0007".to_string()]).await;
}

#[tokio::test]
async fn a_blocked_record_is_reported_on_every_run_until_its_conflict_is_gone() {
    let (a, b) = adapters();
    let w = world(3, a, b).await;
    patch(&w.a, "po-0001", vec![("qty", json!("many"))], 1).await;

    for run in 0..3 {
        let report = w.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
        assert_eq!((report.seen, report.escalated, report.synced), (1, 1, 0), "run {run}");
    }

    patch(&w.a, "po-0001", vec![("qty", json!(5))], 2).await;
    let report = w.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert_eq!((report.seen, report.escalated, report.synced), (1, 0, 1));
    expect_converged(&w, &["po-0001".to_string()]).await;

    let settled = w.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert_eq!((settled.escalated, settled.synced), (0, 0));
}

// ---- create, link, delete ----

struct Setup {
    a: TestMemoryAdapter,
    b: TestMemoryAdapter,
    store: Arc<InMemoryAncestorStore>,
}

impl Setup {
    fn new() -> Self {
        Self {
            a: TestMemoryAdapter::new("sys_a").with_max_batch_size(50),
            b: TestMemoryAdapter::new("sys_b").with_max_batch_size(50),
            store: Arc::new(InMemoryAncestorStore::new()),
        }
    }
    fn orch(&self) -> BatchOrchestrator<TestMemoryAdapter, TestMemoryAdapter> {
        BatchOrchestrator::new(
            self.a.clone(),
            self.b.clone(),
            self.store.clone(),
            policies(json!({"fields": {"qty": {"kind": "additive"}}})),
        )
        .with_clock(Arc::new(VClock(self.a.clone(), self.b.clone())))
        .with_random(|| 0.5)
    }
    fn link_status(&self, cid: &str) -> Option<LinkStatus> {
        self.store.get_links(&[AncestorKey::new(ET, cid)]).unwrap()[0].as_ref().map(|l| l.status)
    }
}

async fn count(side: &TestMemoryAdapter) -> usize {
    side.list_changed_since(ET, None, 10_000).await.unwrap().items.iter().filter(|r| !r.deleted).count()
}

#[tokio::test]
async fn a_record_on_a_only_is_created_on_b_once_and_linked() {
    let s = Setup::new();
    s.a.seed(ET, "po-1", json!({"qty": 1}));
    let report = s.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert!(report.failed.is_empty());
    assert_eq!(report.synced, 1);
    assert!(same(doc(&s.b, "po-1").await, Some(json!({"qty": 1}))));
    assert_eq!(s.link_status("po-1"), Some(LinkStatus::Linked));
    patch(&s.a, "po-1", vec![("qty", json!(3))], 1).await;
    assert_eq!(s.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap().synced, 1);
    assert!(same(doc(&s.b, "po-1").await, Some(json!({"qty": 3}))));
    assert_eq!(count(&s.b).await, 1);
}

#[tokio::test]
async fn a_record_on_b_only_is_created_on_a() {
    let s = Setup::new();
    s.b.seed(ET, "po-2", json!({"qty": 2}));
    assert!(s.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap().failed.is_empty());
    assert!(same(doc(&s.a, "po-2").await, Some(json!({"qty": 2}))));
}

#[tokio::test]
async fn a_record_on_both_sides_is_linked_not_created() {
    let s = Setup::new();
    s.a.seed(ET, "po-3", json!({"qty": 1}));
    s.b.seed(ET, "po-3", json!({"qty": 1}));
    s.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert_eq!((count(&s.a).await, count(&s.b).await), (1, 1));
    assert_eq!(s.link_status("po-3"), Some(LinkStatus::Linked));
}

#[tokio::test]
async fn a_create_that_times_out_but_landed_leaves_exactly_one_record() {
    let s = Setup::new();
    s.a.seed(ET, "po-4", json!({"qty": 4}));
    s.b.timeout_upserts_for(&["po-4"]);
    let first = s.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert_eq!(first.failed, vec!["po-4"]);
    assert_eq!(count(&s.b).await, 1);
    assert_eq!(s.link_status("po-4"), Some(LinkStatus::PendingCreateB));

    s.b.clear_injected_failures();
    assert!(s.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap().failed.is_empty());
    assert_eq!(count(&s.b).await, 1);
    assert_eq!(s.link_status("po-4"), Some(LinkStatus::Linked));
    let state = s.store.get(&AncestorKey::new(ET, "po-4")).unwrap().unwrap();
    assert!(same(Some(state.agreed), Some(json!({"qty": 4}))));
    patch(&s.b, "po-4", vec![("qty", json!(5))], 4).await;
    s.orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert!(same(doc(&s.a, "po-4").await, Some(json!({"qty": 5}))));
}

#[tokio::test]
async fn depends_on_creates_parents_first_and_a_child_of_a_failed_parent_waits() {
    let s = Setup::new();
    for cid in ["line-1", "po-1", "line-2", "po-2"] {
        s.a.seed(ET, cid, json!({"qty": 1}));
    }
    s.b.fail_upserts_for(&["po-2"]);
    let orch = || {
        s.orch().with_depends_on(|_et, cid, _v| match cid.strip_prefix("line-") {
            Some(n) => vec![AncestorKey::new(ET, format!("po-{n}"))],
            None => vec![],
        })
    };
    let mut report = orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert!(doc(&s.b, "po-1").await.is_some());
    assert!(doc(&s.b, "line-1").await.is_some());
    assert!(doc(&s.b, "line-2").await.is_none());
    report.failed.sort();
    assert_eq!(report.failed, vec!["line-2", "po-2"]);

    s.b.clear_injected_failures();
    assert!(orch().run_batch(ET, BatchInput::ChangedSince).await.unwrap().failed.is_empty());
    assert!(doc(&s.b, "line-2").await.is_some());
}

async fn linked_pair(policy: Option<DeletePolicy>) -> (Setup, BatchOrchestrator<TestMemoryAdapter, TestMemoryAdapter>) {
    let s = Setup::new();
    s.a.seed(ET, "po-9", json!({"qty": 9}));
    let mut orch = s.orch();
    if let Some(p) = policy {
        orch = orch.with_delete_policy(p);
    }
    orch.run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert!(doc(&s.b, "po-9").await.is_some());
    s.a.delete_record(ET, "po-9");
    (s, orch)
}

#[tokio::test]
async fn delete_default_escalate_keeps_the_survivor_and_never_recreates() {
    let (s, orch) = linked_pair(None).await;
    let report = orch.run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert_eq!(report.escalated, 1);
    assert!(same(doc(&s.b, "po-9").await, Some(json!({"qty": 9}))));
    assert_eq!(s.link_status("po-9"), Some(LinkStatus::Deleted));
    patch(&s.b, "po-9", vec![("qty", json!(10))], 9).await;
    orch.run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert!(doc(&s.a, "po-9").await.is_none());
}

#[tokio::test]
async fn delete_propagate_deletes_the_other_side() {
    let (s, orch) = linked_pair(Some(DeletePolicy::Propagate)).await;
    let report = orch.run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert!(report.failed.is_empty());
    assert!(doc(&s.b, "po-9").await.is_none());
    assert_eq!(s.link_status("po-9"), Some(LinkStatus::Deleted));
}

#[tokio::test]
async fn delete_ignore_keeps_the_survivor_without_escalating() {
    let (s, orch) = linked_pair(Some(DeletePolicy::Ignore)).await;
    let report = orch.run_batch(ET, BatchInput::ChangedSince).await.unwrap();
    assert_eq!(report.escalated, 0);
    assert!(same(doc(&s.b, "po-9").await, Some(json!({"qty": 9}))));
}
