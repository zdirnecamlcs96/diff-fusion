//! Replays `spec/vectors/policy-vectors.json` (plan § 1.2) through the wire
//! boundary: split diff, then resolve. Regenerate with
//! `cargo run --example gen_policy_vectors`.

use diff_fusion::drivers::wire::{resolve_impl, three_way_diff_split_impl};
use serde_json::Value;

const VECTORS: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../spec/vectors/policy-vectors.json"));

#[test]
fn policy_vectors_match() {
    let doc: Value = serde_json::from_str(VECTORS).unwrap();
    let vectors = doc["policy"].as_array().unwrap();
    assert!(vectors.len() >= 10, "policy vectors present");
    for v in vectors {
        let s = |k: &str| v[k].as_str().unwrap();
        let name = s("name");
        let changelog =
            three_way_diff_split_impl(s("agreed"), s("baseA"), s("a"), s("baseB"), s("b")).unwrap();
        assert_eq!(changelog, s("changelog"), "{name}: changelog");
        let got = match resolve_impl(s("agreed"), &changelog, s("policyDoc"), s("ctx")) {
            Ok(out) => (out, false),
            Err(e) => (e, true),
        };
        assert_eq!(got, (s("expected").to_string(), v["isErr"].as_bool().unwrap()), "{name}");
    }
}
