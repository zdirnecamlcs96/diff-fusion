//! Plan § 2.4: BatchSystemPort acceptance tests.

use diff_fusion::adapters::test_memory::TestMemoryAdapter;
use diff_fusion::domain::error::SyncError;
use diff_fusion::ports::batch_system::{BatchSystemPort, Batched, Cursor, UpsertItem};
use diff_fusion::ports::conformance::assert_batch_port_contract;
use diff_fusion::ports::system::{SystemPort, UpsertPayload};
use serde_json::json;
use std::collections::HashSet;

const ENTITY: &str = "purchase_order";

fn items(ids: &[&str]) -> Vec<UpsertItem> {
    ids.iter()
        .enumerate()
        .map(|(i, id)| UpsertItem {
            canonical_id: (*id).to_string(),
            payload: UpsertPayload::Full(json!({"n": i})),
            expect_version: None,
            idempotency_key: [i as u8 + 1; 32],
        })
        .collect()
}

async fn check_isolated_failure<P: BatchSystemPort>(port: &P, inner: &TestMemoryAdapter) {
    inner.fail_upserts_for(&["3"]);
    let results = port.upsert_many(ENTITY, &items(&["1", "2", "3", "4", "5"])).await;
    assert_eq!(results.len(), 5);
    assert!(results[2].is_err(), "item 3 fails");
    for (i, id) in [(0, "1"), (1, "2"), (3, "4"), (4, "5")] {
        let saved = results[i].as_ref().expect("other items succeed");
        let found = inner.find_by_canonical_id(ENTITY, id).await.unwrap().unwrap();
        assert_eq!(saved.ext_ref.external_id, found.external_id, "result {i} is item {id}");
    }
}

#[tokio::test]
async fn upsert_many_with_item_3_failing_reports_the_others_in_order() {
    let native = TestMemoryAdapter::new("sys").with_max_batch_size(100);
    check_isolated_failure(&native, &native).await;

    let inner = TestMemoryAdapter::new("sys");
    check_isolated_failure(&Batched(inner.clone()), &inner).await;
}

/// Page through everything from `cursor`; returns (ids in order, resume cursor).
async fn list_all(
    port: &TestMemoryAdapter,
    mut cursor: Option<Cursor>,
    page_size: usize,
) -> (Vec<String>, Cursor) {
    let mut ids = Vec::new();
    loop {
        let page = port.list_changed_since(ENTITY, cursor.as_ref(), page_size).await.unwrap();
        ids.extend(page.items.into_iter().map(|r| r.canonical_id.unwrap()));
        cursor = page.next_cursor;
        if !page.has_more {
            return (ids, cursor.expect("a listing ends with a resume cursor"));
        }
    }
}

#[tokio::test]
async fn paging_over_1050_records_returns_every_record_exactly_once() {
    let port = TestMemoryAdapter::new("sys");
    for i in 0..1050 {
        port.seed(ENTITY, &format!("id-{i:04}"), json!({"n": i}));
    }
    let (ids, _) = list_all(&port, None, 100).await;
    assert_eq!(ids.len(), 1050);
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 1050);
}

#[tokio::test]
async fn a_record_modified_while_paging_is_listed_again_from_the_returned_cursor() {
    let port = TestMemoryAdapter::new("sys");
    for i in 0..10 {
        port.seed(ENTITY, &format!("id-{i:02}"), json!({"n": i}));
    }
    let first = port.list_changed_since(ENTITY, None, 5).await.unwrap();
    let listed = first.items[0].canonical_id.clone().unwrap();
    // Changed after it was listed, during the same read.
    port.upsert(ENTITY, &listed, &UpsertPayload::Full(json!({"n": 99})), None, &[42; 32])
        .await
        .unwrap();
    let (_, resume) = list_all(&port, first.next_cursor, 5).await;

    let (again, _) = list_all(&port, Some(resume), 5).await;
    assert!(again.contains(&listed), "{listed} is listed again: {again:?}");
}

#[tokio::test]
async fn a_rate_limited_call_fails_every_item_with_retry_after() {
    let port = TestMemoryAdapter::new("sys").with_max_batch_size(10).with_rate_limit(1);
    assert!(port.upsert_many(ENTITY, &items(&["1", "2"])).await.iter().all(|r| r.is_ok()));

    let limited = port.upsert_many(ENTITY, &items(&["3", "4"])).await;
    for r in &limited {
        assert!(
            matches!(r, Err(SyncError::RateLimited { retry_after_ms: Some(_) })),
            "{r:?}"
        );
    }

    port.advance_clock(1000);
    assert!(port.upsert_many(ENTITY, &items(&["3", "4"])).await.iter().all(|r| r.is_ok()));
}

#[tokio::test]
async fn api_calls_count_one_per_batch_chunk() {
    let port = TestMemoryAdapter::new("sys").with_max_batch_size(100);
    let ids: Vec<String> = (0..250).map(|i| format!("id-{i}")).collect();
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    port.upsert_many(ENTITY, &items(&refs)).await;
    assert_eq!(port.api_calls(), 3);

    let unbatched = TestMemoryAdapter::new("sys");
    Batched(unbatched.clone()).upsert_many(ENTITY, &items(&refs)).await;
    assert_eq!(unbatched.api_calls(), 250);
}

#[tokio::test]
async fn latency_advances_the_virtual_clock() {
    let port = TestMemoryAdapter::new("sys").with_latency_ms(200);
    port.find_by_canonical_id(ENTITY, "x").await.unwrap();
    port.find_by_canonical_id(ENTITY, "y").await.unwrap();
    assert_eq!(port.clock_ms(), 400);
}

#[tokio::test]
async fn native_and_wrapped_adapters_pass_the_batch_contract() {
    assert_batch_port_contract(&TestMemoryAdapter::new("sys").with_max_batch_size(3)).await;
    assert_batch_port_contract(&Batched(TestMemoryAdapter::new("sys"))).await;
}
