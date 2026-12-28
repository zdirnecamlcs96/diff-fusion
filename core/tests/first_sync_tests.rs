//! First sync of an entity with no stored state: every keyed row of either
//! side is kept.

use diff_fusion::adapters::in_memory_ancestor::InMemoryAncestorStore;
use diff_fusion::adapters::in_memory_escalation::InMemoryEscalationQueue;
use diff_fusion::adapters::in_memory_policy_store::InMemoryPolicyStore;
use diff_fusion::adapters::test_memory::TestMemoryAdapter;
use diff_fusion::application::batch_orchestrator::{BatchInput, BatchOrchestrator, BatchReport};
use diff_fusion::application::orchestrator::{ConflictMode, CycleOutcome, Orchestrator};
use diff_fusion::application::policy::PolicyDocument;
use diff_fusion::drivers::wire::{decide_batch_impl, merge_batch_impl, merge_field_impl};
use diff_fusion::ports::system::SystemPort;
use serde_json::{Value, json};
use std::sync::Arc;

const ET: &str = "purchase_order";
const ID: &str = "PO-1";
const FIRST: &str = r#"{"system_a":"sys_a","system_b":"sys_b","first_sync":true}"#;
const LATER: &str = r#"{"system_a":"sys_a","system_b":"sys_b"}"#;

fn lines(rows: Value) -> Value {
    json!({ "lines": rows })
}

fn x() -> Value {
    json!({"sku": "X", "qty": 1})
}

fn y() -> Value {
    json!({"sku": "Y", "qty": 2})
}

fn z() -> Value {
    json!({"sku": "Z", "qty": 3})
}

fn keyed_lines() -> Value {
    json!({"fields": {"lines": {
        "kind": "set_by_key", "identity": ["sku"], "a_anchor": "a_id", "b_anchor": "b_id",
        "nested": {"lots": {"identity": ["lot"], "a_anchor": "a_id", "b_anchor": "b_id"}},
    }}})
}

fn policies() -> PolicyDocument {
    serde_json::from_value(keyed_lines()).unwrap()
}

fn sides(a_doc: Value, b_doc: Value) -> (TestMemoryAdapter, TestMemoryAdapter) {
    let a = TestMemoryAdapter::new("sys_a");
    let b = TestMemoryAdapter::new("sys_b");
    a.seed(ET, ID, a_doc);
    b.seed(ET, ID, b_doc);
    (a, b)
}

async fn held(side: &TestMemoryAdapter) -> Value {
    let r = side.find_by_canonical_id(ET, ID).await.unwrap().unwrap();
    side.fetch(ET, &r).await.unwrap().0
}

type Orch = Orchestrator<TestMemoryAdapter, TestMemoryAdapter>;

fn orchestrator(a: &TestMemoryAdapter, b: &TestMemoryAdapter) -> Orch {
    Orchestrator::new(
        a.clone(),
        b.clone(),
        Arc::new(InMemoryAncestorStore::new()),
        policies().build(),
        Arc::new(InMemoryEscalationQueue::new()),
    )
    .unwrap()
}

fn batch(
    a: &TestMemoryAdapter,
    b: &TestMemoryAdapter,
) -> BatchOrchestrator<TestMemoryAdapter, TestMemoryAdapter> {
    BatchOrchestrator::new(a.clone(), b.clone(), Arc::new(InMemoryAncestorStore::new()), policies())
}

async fn run(orch: &BatchOrchestrator<TestMemoryAdapter, TestMemoryAdapter>) -> BatchReport {
    orch.run_batch(ET, BatchInput::Ids(vec![ID.into()])).await.unwrap()
}

async fn assert_first_cycle(a_doc: Value, b_doc: Value, both: Value) {
    let (a, b) = sides(a_doc, b_doc);
    let outcome = orchestrator(&a, &b).run_cycle_at(ET, ID, 1).await.unwrap();
    assert!(matches!(outcome, CycleOutcome::Synced { .. }), "{outcome:?}");
    assert_eq!(held(&a).await, both);
    assert_eq!(held(&b).await, both);
}

fn decide_with(policy: &Value, agreed: Value, a: Value, b: Value, ctx: &str) -> Value {
    let items = json!([{"canonical_id": ID, "agreed": agreed, "base_a": agreed, "a": a, "base_b": agreed, "b": b}]);
    let out = decide_batch_impl(&items.to_string(), &policy.to_string(), ctx).unwrap();
    serde_json::from_str::<Value>(&out).unwrap()[0].clone()
}

/// A first sync as the orchestrators seed it: agreed is A's document.
fn first_sync(a: Value, b: Value) -> Value {
    decide_with(&keyed_lines(), a.clone(), a, b, FIRST)
}

#[tokio::test]
async fn first_cycle_keeps_rows_only_one_side_has() {
    assert_first_cycle(lines(json!([x(), y()])), lines(json!([x(), z()])), lines(json!([x(), y(), z()]))).await;
}

#[tokio::test]
async fn first_batch_run_keeps_rows_only_one_side_has() {
    let (a, b) = sides(lines(json!([x(), y()])), lines(json!([x(), z()])));
    let report = run(&batch(&a, &b)).await;
    assert_eq!((report.synced, report.escalated), (1, 0), "{report:?}");
    let both = lines(json!([x(), y(), z()]));
    assert_eq!(held(&a).await, both);
    assert_eq!(held(&b).await, both);
}

#[tokio::test]
async fn first_cycle_keeps_nested_rows_only_one_side_has() {
    let a_doc = lines(json!([{"sku": "X", "lots": [{"lot": "L1"}, {"lot": "L2"}]}]));
    let b_doc = lines(json!([{"sku": "X", "lots": [{"lot": "L1"}]}]));
    assert_first_cycle(a_doc.clone(), b_doc, a_doc).await;
}

#[tokio::test]
async fn first_cycle_matched_pair_keeps_fields_only_a_holds() {
    assert_first_cycle(
        lines(json!([{"sku": "X", "qty": 1, "a_id": "a1"}])),
        lines(json!([{"sku": "X", "qty": 6, "b_id": "b1"}])),
        lines(json!([{"sku": "X", "qty": 6, "a_id": "a1", "b_id": "b1"}])),
    )
    .await;
}

#[tokio::test]
async fn first_cycle_side_without_the_array_holds_no_rows() {
    let a_doc = lines(json!([x()]));
    for b_doc in [json!({}), lines(Value::Null)] {
        assert_first_cycle(a_doc.clone(), b_doc, a_doc.clone()).await;
    }
}

#[tokio::test]
async fn a_row_removed_after_the_first_cycle_is_removed_on_the_other_side() {
    let (a, b) = sides(lines(json!([x(), y()])), lines(json!([x(), z()])));
    let orch = orchestrator(&a, &b);
    orch.run_cycle_at(ET, ID, 1).await.unwrap();
    assert_eq!(held(&b).await, lines(json!([x(), y(), z()])));

    let without_y = lines(json!([x(), z()]));
    b.seed(ET, ID, without_y.clone());
    orch.run_cycle_at(ET, ID, 2).await.unwrap();
    assert_eq!(held(&a).await, without_y);
}

#[tokio::test]
async fn a_row_removed_after_an_idle_first_cycle_is_removed_on_the_other_side() {
    let both = lines(json!([x(), y()]));
    let without_y = lines(json!([x()]));
    for removed_on_a in [false, true] {
        let (a, b) = sides(both.clone(), both.clone());
        let orch = orchestrator(&a, &b);
        assert_eq!(orch.run_cycle_at(ET, ID, 1).await.unwrap(), CycleOutcome::NoOp);

        let side = if removed_on_a { &a } else { &b };
        side.seed(ET, ID, without_y.clone());
        orch.run_cycle_at(ET, ID, 2).await.unwrap();
        assert_eq!(held(&a).await, without_y, "removed_on_a={removed_on_a}");
        assert_eq!(held(&b).await, without_y, "removed_on_a={removed_on_a}");
    }
}

#[tokio::test]
async fn an_idle_first_batch_run_of_a_linked_record_stores_a_state() {
    let both = lines(json!([x(), y()]));
    let without_y = lines(json!([x()]));
    // A blocked first run links the record and stores no state.
    let (a, b) = sides(both.clone(), lines(json!([x(), x()])));
    let orch = batch(&a, &b);
    assert_eq!(run(&orch).await.escalated, 1);

    b.seed(ET, ID, both);
    let report = run(&orch).await;
    assert_eq!((report.noop, report.synced), (1, 0), "{report:?}");

    a.seed(ET, ID, without_y.clone());
    run(&orch).await;
    assert_eq!(held(&b).await, without_y);
}

async fn assert_blocked_first_sync(orch: Orch, a: &TestMemoryAdapter, b: &TestMemoryAdapter) {
    let (a_doc, b_doc) = (held(a).await, held(b).await);
    for cycle in 1..=3 {
        let outcome = orch.run_cycle_at(ET, ID, cycle).await.unwrap();
        assert!(matches!(outcome, CycleOutcome::Escalated { .. }), "cycle {cycle}: {outcome:?}");
        assert_eq!(held(a).await, a_doc, "cycle {cycle}");
        assert_eq!(held(b).await, b_doc, "cycle {cycle}");
    }
    b.seed(ET, ID, lines(json!([x(), z()])));
    orch.run_cycle_at(ET, ID, 4).await.unwrap();
    assert_eq!(held(a).await, lines(json!([x(), y(), z()])));
    assert_eq!(held(b).await, lines(json!([x(), y(), z()])));
}

#[tokio::test]
async fn first_cycle_blocked_on_a_keyed_array_stays_a_first_sync() {
    let (a, b) = sides(lines(json!([x(), y()])), lines(json!([x(), x(), z()])));
    let orch = orchestrator(&a, &b).with_conflict_mode(ConflictMode::BlockField);
    assert_blocked_first_sync(orch, &a, &b).await;
}

#[tokio::test]
async fn first_cycle_blocked_on_a_keyed_array_from_a_policy_store_stays_a_first_sync() {
    let (a, b) = sides(lines(json!([x(), y()])), lines(json!([x(), x(), z()])));
    let stored_policies = InMemoryPolicyStore::new();
    stored_policies.set(ET, policies());
    let none: PolicyDocument = serde_json::from_value(json!({"fields": {}})).unwrap();
    let orch = Orchestrator::new(
        a.clone(),
        b.clone(),
        Arc::new(InMemoryAncestorStore::new()),
        none.build(),
        Arc::new(InMemoryEscalationQueue::new()),
    )
    .unwrap()
    .with_policy_store(Arc::new(stored_policies))
    .with_conflict_mode(ConflictMode::BlockField);
    assert_blocked_first_sync(orch, &a, &b).await;
}

#[tokio::test]
async fn first_cycle_blocked_on_another_field_still_syncs_the_keyed_array() {
    let (a, b) = sides(
        json!({"lines": [x(), y()], "status": "open"}),
        json!({"lines": [x(), z()], "status": "closed"}),
    );
    let orch = orchestrator(&a, &b).with_conflict_mode(ConflictMode::BlockField);
    orch.run_cycle_at(ET, ID, 1).await.unwrap();
    assert_eq!(held(&a).await, json!({"lines": [x(), y(), z()], "status": "open"}));
    assert_eq!(held(&b).await, json!({"lines": [x(), y(), z()], "status": "closed"}));

    b.seed(ET, ID, json!({"lines": [x(), z()], "status": "closed"}));
    orch.run_cycle_at(ET, ID, 2).await.unwrap();
    assert_eq!(held(&a).await, json!({"lines": [x(), z()], "status": "open"}));
}

#[tokio::test]
async fn shadow_run_of_an_unsynced_record_keeps_rows_only_one_side_has() {
    let (a, b) = sides(lines(json!([x(), y()])), lines(json!([x(), z()])));
    let report = orchestrator(&a, &b).run_shadow(ET, ID).await.unwrap();
    assert_eq!(report.would_write, Some(lines(json!([x(), y(), z()]))));
}

#[test]
fn first_sync_flag_in_the_wire_ctx_keeps_rows_only_one_side_has() {
    let out = first_sync(lines(json!([x(), y()])), lines(json!([x(), z()])));
    assert_eq!(out["agreed_new"], lines(json!([x(), y(), z()])));
}

#[test]
fn without_the_flag_a_row_missing_on_one_side_reads_as_removed() {
    let a = lines(json!([x(), y()]));
    let out = decide_with(&keyed_lines(), a.clone(), a, lines(json!([x(), z()])), LATER);
    assert_eq!(out["agreed_new"], lines(json!([x(), z()])));
}

#[test]
fn merge_field_and_merge_batch_take_the_first_sync_flag() {
    let change = json!({"path": "lines", "old_value": [x(), y()], "new_from_b": [x(), z()], "source": "b"});
    let policy = keyed_lines()["fields"]["lines"].to_string();
    let out = merge_field_impl(&change.to_string(), &policy, FIRST).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["value"], json!([x(), y(), z()]));

    let log = json!({"changes": [change]});
    let out = merge_batch_impl(&log.to_string(), &keyed_lines().to_string(), FIRST).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["resolved"][0]["value"], json!([x(), y(), z()]));
}

#[test]
fn an_agreed_document_without_the_array_holds_no_rows() {
    for agreed in [json!({}), lines(Value::Null)] {
        let out = decide_with(&keyed_lines(), agreed.clone(), lines(json!([x()])), agreed, LATER);
        assert_eq!(out["conflicts"], json!([]));
        assert_eq!(out["agreed_new"], lines(json!([x()])));
    }
}

#[test]
fn a_side_that_drops_an_existing_array_still_conflicts() {
    let agreed = lines(json!([x()]));
    for b in [json!({}), lines(Value::Null)] {
        let out = decide_with(&keyed_lines(), agreed.clone(), agreed.clone(), b, LATER);
        assert_eq!(
            out["conflicts"][0]["reason"],
            "set_by_key: set_by_key requires array values (b is not an array)"
        );
    }
}

#[test]
fn first_sync_keeps_nested_rows_when_the_other_side_has_no_such_array() {
    let a = lines(json!([{"sku": "X", "lots": [{"lot": "L1"}]}]));
    let out = first_sync(a.clone(), lines(json!([{"sku": "X"}])));
    assert_eq!(out["agreed_new"], a);
    let out = first_sync(a.clone(), lines(json!([{"sku": "X", "lots": null}])));
    assert_eq!(out["conflicts"], json!([]));
    assert_eq!(out["agreed_new"], a);
}

#[test]
fn first_sync_matches_a_renamed_row_by_the_b_anchor() {
    let out = first_sync(
        lines(json!([{"sku": "X", "b_id": "1", "note": "kept"}, y()])),
        lines(json!([{"sku": "W", "b_id": "1"}])),
    );
    assert_eq!(out["agreed_new"], lines(json!([{"sku": "W", "b_id": "1", "note": "kept"}, y()])));
}

#[test]
fn first_sync_applies_on_added_to_rows_of_one_side() {
    let mut policy = keyed_lines();
    policy["fields"]["lines"]["on_added_in_a"] = json!("Exclude");
    let a = lines(json!([x(), y()]));
    let out = decide_with(&policy, a.clone(), a.clone(), lines(json!([x(), z()])), FIRST);
    assert_eq!(out["agreed_new"], lines(json!([x(), z()])));

    let mut policy = keyed_lines();
    policy["fields"]["lines"]["on_added_in_b"] = json!("Exclude");
    let out = decide_with(&policy, a.clone(), a.clone(), lines(json!([x(), z()])), FIRST);
    assert_eq!(out["agreed_new"], a);
}

#[test]
fn first_sync_two_rows_of_b_that_match_one_row_of_a_conflict() {
    let out = first_sync(
        lines(json!([{"sku": "X", "b_id": "1"}])),
        lines(json!([{"sku": "W", "b_id": "1"}, {"sku": "X", "b_id": "2"}])),
    );
    assert_eq!(out["conflicts"][0]["reason"], "set_by_key: duplicate element key 'X'");
}

#[test]
fn first_sync_result_with_two_rows_of_one_identity_conflicts() {
    let out = first_sync(
        lines(json!([{"sku": "X", "b_id": "1"}, {"sku": "Y"}])),
        lines(json!([{"sku": "Y", "b_id": "1"}])),
    );
    assert_eq!(out["conflicts"][0]["reason"], "set_by_key: duplicate element key 'Y'");
}

#[test]
fn sides_that_hold_no_rows_get_no_array_written() {
    let none = lines(Value::Null);
    for (agreed, a, b, ctx) in [
        (none.clone(), none.clone(), json!({}), FIRST),
        (json!({}), json!({}), none.clone(), FIRST),
        (json!({}), none.clone(), json!({}), LATER),
    ] {
        let out = decide_with(&keyed_lines(), agreed, a, b, ctx);
        assert_eq!(out["conflicts"], json!([]));
        assert_eq!(out.get("push_a"), None);
        assert_eq!(out.get("push_b"), None);
    }
}

/// Side A holds `agreed`; side B was last read as `base_b`.
fn decide_from_base_b(agreed: &Value, base_b: Value, b: Value) -> Value {
    let items = json!([{
        "canonical_id": ID, "agreed": agreed, "base_a": agreed, "a": agreed, "base_b": base_b, "b": b,
    }]);
    let out = decide_batch_impl(&items.to_string(), &keyed_lines().to_string(), LATER).unwrap();
    serde_json::from_str::<Value>(&out).unwrap()[0].clone()
}

#[test]
fn a_base_without_the_array_holds_no_rows() {
    let agreed = lines(json!([x()]));
    for base_b in [json!({}), lines(Value::Null)] {
        let out = decide_from_base_b(&agreed, base_b, lines(json!([z()])));
        assert_eq!(out["conflicts"], json!([]));
        assert_eq!(out["agreed_new"], lines(json!([x(), z()])));
    }
}

#[test]
fn a_side_without_the_array_can_switch_between_missing_and_null() {
    let agreed = lines(json!([x()]));
    for (base_b, b) in [(json!({}), lines(Value::Null)), (lines(Value::Null), json!({}))] {
        let out = decide_from_base_b(&agreed, base_b, b);
        assert_eq!(out["conflicts"], json!([]));
        assert_eq!(out["agreed_new"], agreed);
    }
}

#[test]
fn a_switch_between_missing_and_null_leaves_the_agreed_rows_alone() {
    let agreed = lines(json!([x(), x()]));
    let out = decide_from_base_b(&agreed, json!({}), lines(Value::Null));
    assert_eq!(out["conflicts"], json!([]));
    assert_eq!(out["agreed_new"], agreed);
}

#[tokio::test]
async fn a_side_without_the_array_syncs_after_a_failed_first_push() {
    let both = lines(json!([x(), y()]));
    let (a, b) = sides(both.clone(), json!({}));
    let orch = orchestrator(&a, &b);
    b.fail_upserts_for(&[ID]);
    let _ = orch.run_cycle_at(ET, ID, 1).await;
    assert_eq!(held(&b).await, json!({}));
    b.clear_injected_failures();
    b.user_edit(ET, ID, &[("lines".into(), Value::Null)]);
    orch.run_cycle_at(ET, ID, 2).await.unwrap();
    assert_eq!(held(&a).await, both);
    assert_eq!(held(&b).await, both);
}

#[tokio::test]
async fn first_cycle_blocked_above_a_keyed_array_stays_a_first_sync() {
    let policy: PolicyDocument = serde_json::from_value(json!({"fields": {"order.lines": {
        "kind": "set_by_key", "identity": ["sku"], "a_anchor": "a_id", "b_anchor": "b_id",
    }}}))
    .unwrap();
    let order = |rows: Value| json!({"order": {"lines": rows}});
    let (a, b) = sides(order(json!([x(), y()])), json!({}));
    let orch = Orchestrator::new(
        a.clone(),
        b.clone(),
        Arc::new(InMemoryAncestorStore::new()),
        policy.build(),
        Arc::new(InMemoryEscalationQueue::new()),
    )
    .unwrap()
    .with_conflict_mode(ConflictMode::BlockField);
    for cycle in 1..=2 {
        let outcome = orch.run_cycle_at(ET, ID, cycle).await.unwrap();
        assert!(matches!(outcome, CycleOutcome::Escalated { .. }), "cycle {cycle}: {outcome:?}");
    }
    b.seed(ET, ID, order(json!([x()])));
    orch.run_cycle_at(ET, ID, 3).await.unwrap();
    assert_eq!(held(&a).await, order(json!([x(), y()])));
    assert_eq!(held(&b).await, order(json!([x(), y()])));
}

#[test]
fn with_no_agreed_array_a_side_that_holds_null_is_not_a_removal() {
    let out = decide_with(&keyed_lines(), json!({}), lines(json!([x()])), lines(Value::Null), LATER);
    assert_eq!(out["conflicts"], json!([]));
    assert_eq!(out["agreed_new"], lines(json!([x()])));
}

#[test]
fn first_sync_checks_the_rows_of_both_sides() {
    let a = lines(json!([{"sku": "X", "b_id": "b1"}]));
    let out = first_sync(a, lines(json!([{"b_id": "b1", "qty": 2}])));
    assert_eq!(out["conflicts"][0]["reason"], "set_by_key: element missing identity field 'sku'");

    let mut policy = keyed_lines();
    policy["fields"]["lines"]["on_added_in_a"] = json!("Exclude");
    let a = lines(json!([x(), x()]));
    let out = decide_with(&policy, a.clone(), a, lines(json!([])), FIRST);
    assert_eq!(out["conflicts"][0]["reason"], "set_by_key: duplicate element key 'X'");
}

#[test]
fn first_sync_nested_value_that_is_not_an_array_conflicts() {
    let a = lines(json!([{"sku": "X", "lots": [{"lot": "L1"}]}]));
    let out = first_sync(a, lines(json!([{"sku": "X", "lots": 7}])));
    assert_eq!(
        out["conflicts"][0]["reason"],
        "set_by_key: set_by_key requires array values (b is not an array)"
    );
}
