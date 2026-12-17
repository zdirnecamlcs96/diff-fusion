//! Plan § 6.4: run every spec/scenarios/*.json. The TS runner
//! (sdk/typescript/tests/integration/scenarios.test.ts) runs the same files.

use async_trait::async_trait;
use diff_fusion::adapters::in_memory_ancestor::InMemoryAncestorStore;
use diff_fusion::adapters::in_memory_escalation::InMemoryEscalationQueue;
use diff_fusion::adapters::test_memory::TestMemoryAdapter;
use diff_fusion::application::batch_orchestrator::{BatchClock, BatchInput, BatchOrchestrator};
use diff_fusion::application::orchestrator::{CycleOutcome, Orchestrator};
use diff_fusion::application::policy::PolicyDocument;
use diff_fusion::domain::compare::compare_json;
use diff_fusion::ports::ancestor::{AncestorKey, AncestorStore, SyncState};
use diff_fusion::ports::escalation::EscalationQueue;
use diff_fusion::ports::system::{SystemPort, UpsertPayload};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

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

fn same(x: &Value, y: &Value) -> bool {
    match (x, y) {
        (Value::Null, _) | (_, Value::Null) => x == y,
        _ => compare_json(x, y).is_empty(),
    }
}

fn strs(v: &Value) -> Vec<&str> {
    v.as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect()
}

async fn run(sc: &Value) {
    let name = sc["name"].as_str().unwrap();
    let et = sc["entityType"].as_str().unwrap();
    let doc: PolicyDocument = serde_json::from_value(sc["policies"].clone()).unwrap();
    let size = sc["batchSize"].as_u64().unwrap_or(1) as usize;
    let a = TestMemoryAdapter::new("sys_a").with_max_batch_size(size);
    let b = TestMemoryAdapter::new("sys_b").with_max_batch_size(size);
    let side = |s: &Value| if s == "a" { &a } else { &b };
    let store = Arc::new(InMemoryAncestorStore::new());
    for s in sc["seed"].as_array().unwrap() {
        let id = s["id"].as_str().unwrap();
        if !s["a"].is_null() {
            a.seed(et, id, s["a"].clone());
        }
        if !s["b"].is_null() {
            b.seed(et, id, s["b"].clone());
        }
        if !s["state"].is_null() {
            store.compare_and_put(AncestorKey::new(et, id), None, SyncState::new(s["state"].clone(), 0)).unwrap();
        }
    }
    let cycle = || {
        Orchestrator::new(
            a.clone(),
            b.clone(),
            store.clone() as Arc<dyn AncestorStore>,
            doc.build(),
            Arc::new(InMemoryEscalationQueue::new()) as Arc<dyn EscalationQueue>,
        )
        .unwrap()
    };
    let outcome = |r: Result<CycleOutcome, _>| match r {
        Ok(CycleOutcome::NoOp) => "NoOp",
        Ok(CycleOutcome::Synced { .. }) => "Synced",
        Ok(CycleOutcome::Escalated { .. }) => "Escalated",
        Err(_) => "Error",
    };
    let mut now = 1_700_000_000_000u64;

    for (n, step) in sc["steps"].as_array().unwrap().iter().enumerate() {
        let at = format!("{name} step {n} ({})", step["op"]);
        match step["op"].as_str().unwrap() {
            "edit" => {
                let changes = step["set"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                let id = step["id"].as_str().unwrap();
                side(&step["side"]).upsert(et, id, &UpsertPayload::Patch(changes), None, &[n as u8 + 1; 32]).await.unwrap();
            }
            "failUpserts" => side(&step["side"]).fail_upserts_for(&strs(&step["ids"])),
            "timeoutUpserts" => side(&step["side"]).timeout_upserts_for(&strs(&step["ids"])),
            "clearFailures" => side(&step["side"]).clear_injected_failures(),
            "delete" => side(&step["side"]).delete_record(et, step["id"].as_str().unwrap()),
            "cycle" => {
                now += 1;
                let got = outcome(cycle().run_cycle_at(et, step["id"].as_str().unwrap(), now).await);
                if let Some(want) = step["expect"].as_str() {
                    assert_eq!(got, want, "{at}");
                }
            }
            "concurrentCycles" => {
                let id = step["id"].as_str().unwrap();
                let (o1, o2) = (cycle(), cycle());
                let (r1, r2) = tokio::join!(o1.run_cycle_at(et, id, now + 1), o2.run_cycle_at(et, id, now + 2));
                now += 2;
                let synced = [outcome(r1), outcome(r2)].iter().filter(|o| **o == "Synced").count();
                assert_eq!(synced as u64, step["expectSynced"].as_u64().unwrap(), "{at}");
            }
            "batch" => {
                let report = BatchOrchestrator::new(a.clone(), b.clone(), store.clone(), doc.clone())
                    .with_clock(Arc::new(VClock(a.clone(), b.clone())))
                    .with_random(|| 0.5)
                    .run_batch(et, BatchInput::ChangedSince)
                    .await
                    .unwrap_or_else(|e| panic!("{at}: {e}"));
                let mut failed = report.failed.clone();
                failed.sort();
                let got = json!({
                    "seen": report.seen, "noop": report.noop, "synced": report.synced,
                    "escalated": report.escalated, "failed": failed,
                });
                for (k, want) in step["expect"].as_object().into_iter().flatten() {
                    let mut want = want.clone();
                    if let Some(arr) = want.as_array_mut() {
                        arr.sort_by(|x, y| x.as_str().cmp(&y.as_str()));
                    }
                    assert_eq!(got[k], want, "{at}: {k}");
                }
            }
            other => panic!("{at}: unknown op {other}"),
        }
    }

    let doc_of = async |s: &TestMemoryAdapter, id: &str| match s.find_by_canonical_id(et, id).await.unwrap() {
        Some(r) => s.fetch(et, &r).await.unwrap().0,
        None => Value::Null,
    };
    let finals = sc["final"].as_object().unwrap();
    let ids: Vec<String> = if finals.contains_key("*") {
        sc["seed"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap().to_string()).collect()
    } else {
        finals.keys().cloned().collect()
    };
    for id in ids {
        let mut want = finals.get("*").cloned().unwrap_or(json!({}));
        if let Some(own) = finals.get(&id) {
            want.as_object_mut().unwrap().extend(own.as_object().unwrap().clone());
        }
        let (va, vb) = (doc_of(&a, &id).await, doc_of(&b, &id).await);
        let state = store.get(&AncestorKey::new(et, id.clone())).unwrap();
        if let Some(w) = want.get("a") {
            assert!(same(&va, w), "{name}: {id} a = {va}, want {w}");
        }
        if let Some(w) = want.get("b") {
            assert!(same(&vb, w), "{name}: {id} b = {vb}, want {w}");
        }
        if let Some(w) = want.get("agreed") {
            assert!(same(&state.as_ref().unwrap().agreed, w), "{name}: {id} agreed");
        }
        if want.get("settled") == Some(&json!(true)) {
            let state = state.unwrap_or_else(|| panic!("{name}: {id} has a state"));
            assert!(same(&va, &state.agreed) && same(&vb, &state.agreed), "{name}: {id} converged");
            assert!(state.pending_a.is_empty() && state.pending_b.is_empty(), "{name}: {id} pending");
        }
    }
}

#[tokio::test]
async fn shared_scenarios() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/scenarios");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    assert!(files.len() >= 7, "found {} scenario files", files.len());
    for f in files {
        let sc: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        run(&sc).await;
    }
}
