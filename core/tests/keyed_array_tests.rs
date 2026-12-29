use diff_fusion::drivers::wire::decide_batch_impl;
use serde_json::{Value, json};

const CTX: &str = r#"{"system_a":"sys_a","system_b":"sys_b"}"#;

fn decide(agreed: Value, a: Value, b: Value, policy: Value) -> Value {
    let items = json!([{
        "canonical_id": "r1",
        "agreed": {"items": agreed},
        "base_a": {"items": agreed}, "a": {"items": a},
        "base_b": {"items": agreed}, "b": {"items": b},
    }]);
    let policies = json!({"fields": {"items": policy}});
    let out = decide_batch_impl(&items.to_string(), &policies.to_string(), CTX).unwrap();
    serde_json::from_str::<Value>(&out).unwrap()[0].clone()
}

fn keyed() -> Value {
    json!({"kind": "set_by_key", "identity": ["sku"], "a_anchor": "aid", "b_anchor": "bid"})
}

fn union(prefer_a: bool) -> Value {
    let mut policy = keyed();
    policy["on_both_changed"] = json!("Union");
    policy["prefer_a_on_field_conflict"] = json!(prefer_a);
    policy
}

fn nested() -> Value {
    json!({
        "kind": "set_by_key", "identity": ["gid"], "a_anchor": "aid", "b_anchor": "bid",
        "nested": {"lines": {"identity": ["sku"], "a_anchor": "aid", "b_anchor": "bid"}},
    })
}

fn assert_rows(out: &Value, expected: Value) {
    assert_eq!(out["conflicts"], json!([]));
    assert_eq!(out["agreed_new"]["items"], expected);
}

fn assert_conflict(out: &Value, reason: &str) {
    let conflicts = out["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 1, "expected one conflict: {out}");
    assert_eq!(conflicts[0]["path"], json!("items"));
    let got = conflicts[0]["reason"].as_str().unwrap();
    assert!(got.contains(reason), "reason: {got}");
    assert_eq!(out["resolved"], json!([]));
}

const MISSING_SKU: &str = "element missing identity field 'sku'";

#[test]
fn union_keeps_the_edit_of_each_side() {
    for prefer_a in [true, false] {
        let out = decide(
            json!([{"sku": "x", "price": 1, "qty": 1}]),
            json!([{"sku": "x", "price": 2, "qty": 1}]),
            json!([{"sku": "x", "price": 1, "qty": 5}]),
            union(prefer_a),
        );
        assert_rows(&out, json!([{"sku": "x", "price": 2, "qty": 5}]));
    }
}

#[test]
fn union_takes_the_preferred_value_when_both_sides_change_a_field() {
    for (prefer_a, price) in [(true, 2), (false, 3)] {
        let out = decide(
            json!([{"sku": "x", "price": 1}]),
            json!([{"sku": "x", "price": 2}]),
            json!([{"sku": "x", "price": 3}]),
            union(prefer_a),
        );
        assert_rows(&out, json!([{"sku": "x", "price": price}]));
    }
}

#[test]
fn union_keeps_a_field_that_one_side_does_not_hold() {
    let out = decide(
        json!([{"sku": "x", "aid": 1, "p": 1, "q": 1}]),
        json!([{"sku": "x", "aid": 1, "p": 1, "q": 2}]),
        json!([{"sku": "x", "p": 2, "q": 1}]),
        union(true),
    );
    assert_rows(&out, json!([{"sku": "x", "aid": 1, "p": 2, "q": 2}]));
}

#[test]
fn duplicate_identity_in_a_is_a_conflict() {
    let agreed = json!([{"sku": "X", "q": 1}]);
    let dup = json!([{"sku": "X", "q": 1}, {"sku": "X", "q": 2}]);
    let out = decide(agreed.clone(), dup, agreed, keyed());
    assert_conflict(&out, "duplicate element key 'X'");
}

#[test]
fn duplicate_identity_in_b_is_a_conflict() {
    let agreed = json!([{"sku": "X", "q": 1}]);
    let dup = json!([{"sku": "X", "q": 1}, {"sku": "X", "q": 2}]);
    let out = decide(agreed.clone(), agreed, dup, keyed());
    assert_conflict(&out, "duplicate element key 'X'");
}

#[test]
fn row_with_an_unknown_anchor_needs_an_identity() {
    let agreed = json!([{"sku": "x", "aid": 1}]);
    let a = json!([{"sku": "x", "aid": 1}, {"aid": 99, "q": 1}]);
    let out = decide(agreed.clone(), a, agreed, keyed());
    assert_conflict(&out, MISSING_SKU);
}

#[test]
fn anchor_match_does_not_replace_the_identity() {
    let agreed = json!([{"sku": "x", "aid": 1, "q": 1}]);
    let out = decide(agreed.clone(), json!([{"aid": 1, "q": 2}]), agreed, keyed());
    assert_conflict(&out, MISSING_SKU);
}

#[test]
fn null_identity_is_a_missing_identity() {
    let agreed = json!([{"sku": "x"}]);
    let a = json!([{"sku": "x"}, {"sku": null, "q": 1}]);
    let out = decide(agreed.clone(), a, agreed, keyed());
    assert_conflict(&out, MISSING_SKU);
}

#[test]
fn nested_row_of_a_one_sided_change_needs_an_identity() {
    let agreed = json!([{"gid": "g", "lines": [{"sku": "x"}]}]);
    let a = json!([{"gid": "g", "lines": [{"sku": "x"}, {"q": 1}]}]);
    let out = decide(agreed.clone(), a, agreed, nested());
    assert_conflict(&out, MISSING_SKU);
}

#[test]
fn nested_duplicate_of_a_one_sided_change_is_a_conflict() {
    let agreed = json!([{"gid": "g", "lines": [{"sku": "x"}]}]);
    let b = json!([{"gid": "g", "lines": [{"sku": "x", "q": 1}, {"sku": "x", "q": 2}]}]);
    let out = decide(agreed.clone(), agreed, b, nested());
    assert_conflict(&out, "duplicate element key 'x'");
}

#[test]
fn another_number_notation_is_not_a_change() {
    let out = decide(
        json!([{"sku": "x", "q": 5, "n": 0}, {"sku": "y", "q": 1}]),
        json!([{"sku": "x", "q": 5.0, "n": 0}, {"sku": "y", "q": 2}]),
        json!([{"sku": "x", "q": 5, "n": 1}, {"sku": "y", "q": 1}]),
        keyed(),
    );
    assert_rows(&out, json!([{"sku": "x", "q": 5, "n": 1}, {"sku": "y", "q": 2}]));
}

#[test]
fn equal_number_identities_are_one_row() {
    let out = decide(
        json!([{"sku": 5.0, "q": 1, "n": 0}]),
        json!([{"sku": 5, "q": 2, "n": 0}]),
        json!([{"sku": 5.0, "q": 1, "n": 1}]),
        union(true),
    );
    assert_rows(&out, json!([{"sku": 5.0, "q": 2, "n": 1}]));
}

#[test]
fn equal_number_anchors_are_one_row() {
    let out = decide(
        json!([{"sku": "x", "aid": 5, "q": 1}]),
        json!([{"sku": "y", "aid": 5.0, "q": 1}]),
        json!([{"sku": "x", "aid": 5, "q": 2}]),
        union(true),
    );
    assert_rows(&out, json!([{"sku": "y", "aid": 5, "q": 2}]));
}

#[test]
fn the_same_duplicate_on_both_sides_is_a_conflict() {
    let dup = json!([{"sku": "x"}, {"sku": "x"}]);
    let out = decide(json!([]), dup.clone(), dup, keyed());
    assert_conflict(&out, "duplicate element key 'x'");
}

#[test]
fn row_that_is_not_an_object_has_no_identity() {
    let out = decide(json!([]), json!([7]), json!([]), keyed());
    assert_conflict(&out, MISSING_SKU);
}

#[test]
fn a_side_without_changes_is_not_checked() {
    let agreed = json!([{"sku": "x"}, {"sku": "x"}]);
    let out = decide(agreed.clone(), agreed, json!([{"sku": "x"}, {"sku": "y"}]), keyed());
    assert_rows(&out, json!([{"sku": "x"}, {"sku": "y"}]));
}

#[test]
fn union_takes_null_as_a_value() {
    let out = decide(
        json!([{"sku": "x", "p": 1, "q": 1}]),
        json!([{"sku": "x", "p": 1, "q": 2}]),
        json!([{"sku": "x", "p": null, "q": 1}]),
        union(true),
    );
    assert_rows(&out, json!([{"sku": "x", "p": null, "q": 2}]));
}

#[test]
fn union_of_a_row_that_both_sides_added() {
    for (prefer_a, p) in [(true, 1), (false, 2)] {
        let out = decide(
            json!([]),
            json!([{"sku": "x", "p": 1, "r": 1}]),
            json!([{"sku": "x", "p": 2, "s": 1}]),
            union(prefer_a),
        );
        assert_rows(&out, json!([{"sku": "x", "p": p, "r": 1, "s": 1}]));
    }
}

#[test]
fn another_number_notation_does_not_block_a_removal() {
    for swap in [false, true] {
        let agreed = json!([{"sku": "x", "q": 5}, {"sku": "y", "q": 1}]);
        let gone = json!([{"sku": "y", "q": 1}]);
        let same = json!([{"sku": "x", "q": 5.0}, {"sku": "y", "q": 2}]);
        let (a, b) = if swap { (same, gone) } else { (gone, same) };
        let out = decide(agreed, a, b, keyed());
        assert_rows(&out, json!([{"sku": "y", "q": 2}]));
    }
}

#[test]
fn a_new_row_on_the_identity_of_a_moved_row_is_kept() {
    let agreed = json!([{"sku": "1", "bid": "R1"}, {"sku": "2", "bid": "R2"}]);
    let b = json!([{"sku": "1", "bid": "R3"}, {"sku": "2", "bid": "R1"}, {"sku": "3", "bid": "R2"}]);
    let out = decide(agreed.clone(), agreed, b.clone(), keyed());
    assert_rows(&out, b);
}

#[test]
fn two_rows_with_the_anchor_of_one_agreed_row_are_a_conflict() {
    let agreed = json!([{"sku": "1", "aid": "R1", "bid": "R1"}]);
    let split = json!([{"sku": "1", "aid": "R1", "bid": "R1"}, {"sku": "2", "aid": "R1", "bid": "R1"}]);
    for (a, b) in [(&agreed, &split), (&split, &agreed)] {
        let out = decide(agreed.clone(), a.clone(), b.clone(), keyed());
        assert_conflict(&out, "duplicate element key '1'");
    }
}

#[test]
fn a_row_moved_onto_the_identity_of_a_new_row_is_a_conflict() {
    let agreed = json!([{"sku": "1", "bid": "R1"}]);
    let a = json!([{"sku": "1", "bid": "R1"}, {"sku": "2"}]);
    let b = json!([{"sku": "2", "bid": "R1"}]);
    let out = decide(agreed, a, b, keyed());
    assert_conflict(&out, "duplicate element key '2'");
}

#[test]
fn agreed_rows_that_share_an_anchor_match_by_identity() {
    let agreed = json!([{"sku": "1", "bid": ""}, {"sku": "2", "bid": ""}]);
    let b = json!([{"sku": "1", "bid": ""}, {"sku": "2", "bid": "", "q": 1}, {"sku": "3", "bid": ""}]);
    let out = decide(agreed.clone(), agreed, b.clone(), keyed());
    assert_rows(&out, b);
}
