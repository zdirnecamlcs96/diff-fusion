//! decide_batch — vectors, positional outputs with per-record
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

fn good(id: &str) -> String {
    input(
        id,
        json!({"p": 10}),
        json!({"p": 10}),
        json!({"p": 12}),
        json!({"p": 10}),
        json!({"p": 13}),
    )
    .to_string()
}

fn with_a(a: &str) -> String {
    format!(
        r#"{{"canonical_id":"id-1","agreed":{{"p":10}},"base_a":{{"p":10}},"a":{a},"base_b":{{"p":10}},"b":{{"p":13}}}}"#
    )
}

fn batch(records: &[String]) -> Vec<Value> {
    let out = decide_batch_impl(&format!("[{}]", records.join(",")), POLICY, CTX).unwrap();
    serde_json::from_str(&out).unwrap()
}

fn assert_only_the_unparsable_record_fails(a: &str) {
    let expected = batch(&[good("id-0"), good("id-2")]);
    for position in 0..3 {
        let mut records = vec![good("id-0"), good("id-2")];
        records.insert(position, with_a(a));
        let mut out = batch(&records);
        assert_eq!(out.len(), 3);
        let failed = out.remove(position);
        assert_eq!(failed["canonical_id"], json!("id-1"), "position {position}");
        assert!(
            failed["error"]
                .as_str()
                .unwrap()
                .starts_with("invalid record: "),
            "position {position}"
        );
        assert_eq!(out, expected, "position {position}");
    }
}

#[test]
fn a_number_out_of_range_fails_only_its_record() {
    assert_only_the_unparsable_record_fails(r#"{"p":1e400}"#);
}

#[test]
fn an_over_deep_document_fails_only_its_record() {
    let deep = format!(r#"{{"p":{}{}}}"#, "[".repeat(200), "]".repeat(200));
    assert_only_the_unparsable_record_fails(&deep);
}

#[test]
fn an_unparsable_record_without_a_readable_id_reports_none() {
    for record in ["1e400", r#"{"canonical_id":1e400}"#, r#"{"a":1e400}"#] {
        let out = batch(&[record.to_string(), good("id-0")]);
        assert!(out[0]["canonical_id"].is_null(), "{record}");
        assert!(out[0]["error"].is_string(), "{record}");
        assert_eq!(out[1]["agreed_new"], json!({"p": 15.0}), "{record}");
    }
}

#[test]
fn items_that_are_not_a_well_formed_array_fail_the_call() {
    for items in [
        r#"{"not":"an array"}"#,
        r#"[{"canonical_id":"a""#,
        "[1,]",
        "[] x",
    ] {
        let err = decide_batch_impl(items, POLICY, CTX).unwrap_err();
        assert!(
            err.starts_with("invalid items JSON array: "),
            "{items}: {err}"
        );
    }
}

#[test]
fn a_record_with_missing_fields_is_an_invalid_record() {
    let out = batch(&[r#"{"canonical_id":"id-1","agreed":{}}"#.to_string()]);
    assert_eq!(out[0]["canonical_id"], json!("id-1"));
    assert_eq!(
        out[0]["error"],
        json!("invalid record: missing field `base_a`")
    );
}
