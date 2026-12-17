//! Plan § 4.3: decide_batch — vectors, positional outputs with per-record
//! errors, and equality with the single-record kernel path.

use diff_fusion::drivers::wire::{decide_batch_impl, resolve_impl, three_way_diff_split_impl};
use proptest::prelude::*;
use serde_json::{Value, json};

const POLICY: &str = r#"{"fields":{"p":{"kind":"additive"},"q":{"kind":"owned_by","system":"a"}}}"#;
const CTX: &str = r#"{"system_a":"a","system_b":"b"}"#;

fn input(id: &str, agreed: Value, base_a: Value, a: Value, base_b: Value, b: Value) -> Value {
    json!({"canonical_id": id, "agreed": agreed, "base_a": base_a, "a": a, "base_b": base_b, "b": b})
}

#[test]
fn decide_batch_vectors_match() {
    let raw = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../spec/vectors/decide-batch-vectors.json"));
    let doc: Value = serde_json::from_str(raw).unwrap();
    let vectors = doc["decideBatch"].as_array().unwrap();
    assert!(vectors.len() >= 5, "decide-batch vectors present");
    for v in vectors {
        let got = decide_batch_impl(
            v["items"].as_str().unwrap(),
            v["policyDoc"].as_str().unwrap(),
            v["ctx"].as_str().unwrap(),
        );
        match got {
            Ok(out) => assert_eq!(out, v["expected"].as_str().unwrap(), "{}", v["name"]),
            Err(e) => assert!(v["isErr"].as_bool().unwrap(), "{}: {e}", v["name"]),
        }
    }
}

#[test]
fn a_batch_of_1000_returns_1000_outputs_in_order_including_errors() {
    let items: Vec<Value> = (0..1000)
        .map(|i| {
            if i == 500 {
                json!({"canonical_id": "id-500", "agreed": {}})  // missing fields
            } else {
                let id = format!("id-{i}");
                input(&id, json!({"p": 10}), json!({"p": 10}), json!({"p": 12}), json!({"p": 10}), json!({"p": 13}))
            }
        })
        .collect();
    let out: Vec<Value> =
        serde_json::from_str(&decide_batch_impl(&Value::Array(items).to_string(), POLICY, CTX).unwrap()).unwrap();
    assert_eq!(out.len(), 1000);
    for (i, o) in out.iter().enumerate() {
        assert_eq!(o["canonical_id"], json!(format!("id-{i}")), "position {i}");
        if i == 500 {
            assert!(o["error"].is_string(), "record 500 carries its own error");
        } else {
            assert_eq!(o["agreed_new"], json!({"p": 15.0}), "position {i}");
        }
    }
}

fn doc() -> impl Strategy<Value = Value> {
    (0i64..4, 0i64..4).prop_map(|(p, q)| json!({"p": p, "q": q}))
}

proptest! {
    /// decide_batch equals the single-record kernel path, record by record.
    #[test]
    fn decide_batch_equals_the_single_record_path(
        records in proptest::collection::vec((doc(), doc(), doc(), doc(), doc()), 1..20)
    ) {
        let items: Vec<Value> = records.iter().enumerate()
            .map(|(i, (ag, ba, a, bb, b))| input(&i.to_string(), ag.clone(), ba.clone(), a.clone(), bb.clone(), b.clone()))
            .collect();
        let out: Vec<Value> = serde_json::from_str(
            &decide_batch_impl(&Value::Array(items).to_string(), POLICY, CTX).unwrap()).unwrap();
        prop_assert_eq!(out.len(), records.len());
        for ((ag, ba, a, bb, b), o) in records.iter().zip(&out) {
            let log = three_way_diff_split_impl(
                &ag.to_string(), &ba.to_string(), &a.to_string(), &bb.to_string(), &b.to_string()).unwrap();
            let single: Value = serde_json::from_str(
                &resolve_impl(&ag.to_string(), &log, POLICY, CTX).unwrap()).unwrap();
            let log: Value = serde_json::from_str(&log).unwrap();
            prop_assert_eq!(&o["changelog"], &log);
            prop_assert_eq!(&o["conflicts"], &single["conflicts"]);
            if single["conflicts"].as_array().unwrap().is_empty() {
                prop_assert_eq!(&o["agreed_new"], &single["value"]);
            } else {
                prop_assert_eq!(&o["agreed_new"], &Value::Null);
            }
        }
    }
}
