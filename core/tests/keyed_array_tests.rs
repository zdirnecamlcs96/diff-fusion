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

fn union(a_owns: bool) -> Value {
    let mut policy = keyed();
    policy["on_both_changed"] = json!("Union");
    policy["field_owner"] = json!(if a_owns { "A" } else { "B" });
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
    for a_owns in [true, false] {
        let out = decide(
            json!([{"sku": "x", "price": 1, "qty": 1}]),
            json!([{"sku": "x", "price": 2, "qty": 1}]),
            json!([{"sku": "x", "price": 1, "qty": 5}]),
            union(a_owns),
        );
        assert_rows(&out, json!([{"sku": "x", "price": 2, "qty": 5}]));
    }
}

#[test]
fn union_takes_the_owners_value_when_both_sides_change_a_field() {
    for (a_owns, price) in [(true, 2), (false, 3)] {
        let out = decide(
            json!([{"sku": "x", "price": 1}]),
            json!([{"sku": "x", "price": 2}]),
            json!([{"sku": "x", "price": 3}]),
            union(a_owns),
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
    for (a_owns, p) in [(true, 1), (false, 2)] {
        let mut policy = union(a_owns);
        policy["on_both_added"] = json!("Merge");
        let out = decide(
            json!([]),
            json!([{"sku": "x", "p": 1, "r": 1}]),
            json!([{"sku": "x", "p": 2, "s": 1}]),
            policy,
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

fn union_with_mods(agreed: Value, a: Value, b: Value) -> Value {
    let row = |q: i64, p: i64, mods: Value| {
        let mut row = json!({"sku": "1", "q": q, "p": p, "mods": mods});
        if row["mods"] == json!("missing") {
            row.as_object_mut().unwrap().remove("mods");
        }
        json!([row])
    };
    let mut policy = union(true);
    policy["nested"] = json!({"mods": {"identity": ["m"], "a_anchor": "aid", "b_anchor": "bid"}});
    decide(row(1, 1, agreed), row(1, 2, a), row(2, 1, b), policy)
}

#[test]
fn union_keeps_the_nested_rows_that_a_side_does_not_hold() {
    let (ice, less) = (json!([{"m": "ice", "x": 1}]), json!([{"m": "ice", "x": 2}]));
    let missing = || json!("missing");
    for (agreed, a, b, mods) in [
        (&ice, ice.clone(), missing(), &ice),
        (&ice, missing(), ice.clone(), &ice),
        (&ice, missing(), missing(), &ice),
        (&ice, less.clone(), missing(), &less),
        (&ice, missing(), less.clone(), &less),
        (&ice, ice.clone(), json!([]), &json!([])),
        (&missing(), ice.clone(), missing(), &ice),
        (&json!(null), json!(null), ice.clone(), &ice),
    ] {
        let out = union_with_mods(agreed.clone(), a, b);
        assert_rows(&out, json!([{"sku": "1", "q": 2, "p": 2, "mods": mods}]));
    }
}

#[test]
fn union_of_a_nested_value_that_is_not_an_array_is_a_conflict() {
    let ice = json!([{"m": "ice"}]);
    for bad in [json!(null), json!("ice"), json!({})] {
        let out = union_with_mods(ice.clone(), ice.clone(), bad.clone());
        assert_conflict(&out, "set_by_key requires array values (b is not an array)");
        let out = union_with_mods(ice.clone(), bad, ice.clone());
        assert_conflict(&out, "set_by_key requires array values (a is not an array)");
    }
}

#[test]
fn rows_that_are_surely_one_row_do_not_escalate() {
    let policy = union(true);
    for (agreed, a, b) in [
        // Both hold A's ID; B assigned its own.
        (json!([]), json!([{"sku": "1", "aid": "A1", "q": 1}]), json!([{"sku": "1", "aid": "A1", "bid": "B1", "q": 1}])),
        // They share A's ID, and B added a field.
        (json!([]), json!([{"sku": "1", "aid": "A1", "q": 1}]), json!([{"sku": "1", "aid": "A1", "tax": 0, "q": 1}])),
        // Only the IDs differ.
        (json!([]), json!([{"sku": "1", "aid": "A1", "q": 1}]), json!([{"sku": "1", "bid": "B1", "q": 1}])),
        // B gives a row a new ID on every save and returns A's ID.
        (
            json!([{"sku": "1", "aid": "A1", "bid": "B1", "q": 0}]),
            json!([{"sku": "1", "aid": "A1", "bid": "B1", "q": 1}]),
            json!([{"sku": "1", "aid": "A1", "bid": "B2", "q": 0}]),
        ),
    ] {
        let out = decide(agreed, a, b.clone(), policy.clone());
        let mut row = b[0].clone();
        row["q"] = json!(1);
        row["aid"] = json!("A1");
        assert_rows(&out, json!([row]));
    }
    // A placeholder is not an ID.
    for id in [json!(""), json!(0)] {
        let row = |name: &str| json!([{"sku": "1", "aid": id, "name": name}]);
        let out = decide(json!([]), row("milo"), row("kopi"), policy.clone());
        assert_conflict(&out, "added divergently on both sides");
    }
}

#[test]
fn a_lost_response_to_the_push_of_a_new_row_is_no_conflict() {
    let agreed = json!([{"sku": "1", "aid": "A1", "q": 1}]);
    let landed = json!([{"sku": "1", "aid": "A1", "bid": "B1", "q": 1}]);
    for strategy in ["OwnedByA", "OwnedByB", "Union"] {
        let mut policy = keyed();
        policy["on_both_changed"] = json!(strategy);
        let items = json!([{
            "canonical_id": "r1", "agreed": {"items": agreed},
            "base_a": {"items": agreed}, "a": {"items": agreed},
            "base_b": {"items": []}, "b": {"items": landed},
        }]);
        let policies = json!({"fields": {"items": policy}});
        let out = decide_batch_impl(&items.to_string(), &policies.to_string(), CTX).unwrap();
        let out = &serde_json::from_str::<Value>(&out).unwrap()[0];
        assert_eq!(out["conflicts"], json!([]), "{strategy}");
    }
}

#[test]
fn a_placeholder_that_agreed_rows_share_is_not_a_replaced_id() {
    let row = |sku: &str, bid: &str, q: i64| json!({"sku": sku, "bid": bid, "q": q});
    let out = decide(
        json!([row("1", "", 0), row("2", "", 0)]),
        json!([row("1", "", 1), row("2", "", 0)]),
        json!([row("1", "B1", 2), row("2", "", 0)]),
        union(false),
    );
    assert_rows(&out, json!([row("1", "B1", 2), row("2", "", 0)]));
}

#[test]
fn nested_null_where_no_nested_rows_were_agreed_is_no_conflict() {
    let ice = json!([{"m": "ice"}]);
    let out = union_with_mods(json!([]), ice.clone(), json!(null));
    assert_rows(&out, json!([{"sku": "1", "q": 2, "p": 2, "mods": ice}]));
}

#[test]
fn two_sides_that_hold_the_same_rows_never_conflict() {
    // A gave its rows new IDs and swapped them; the push landed on B.
    let agreed = json!([{"sku": "1", "aid": "A1", "bid": "B1", "q": 1}, {"sku": "2", "aid": "A2", "bid": "B2", "q": 2}]);
    let now = json!([{"sku": "1", "aid": "A9", "bid": "B2", "q": 2}, {"sku": "2", "aid": "A8", "bid": "B1", "q": 1}]);
    for strategy in ["Escalate", "OwnedByA", "OwnedByB", "Union"] {
        let mut policy = keyed();
        policy["on_both_changed"] = json!(strategy);
        assert_rows(&decide(agreed.clone(), now.clone(), now.clone(), policy), now.clone());
    }
}

#[test]
fn a_new_id_alone_does_not_make_a_replaced_row() {
    // B does not return A's ID, and gave the row a new one of its own.
    let out = decide(
        json!([{"sku": "1", "aid": "A1", "bid": "B1", "q": 1}]),
        json!([{"sku": "1", "aid": "A1", "bid": "B1", "q": 2}]),
        json!([{"sku": "1", "bid": "B2", "q": 1}]),
        union(true),
    );
    assert_rows(&out, json!([{"sku": "1", "aid": "A1", "bid": "B2", "q": 2}]));
}

#[test]
fn a_first_id_after_a_placeholder_does_not_make_a_replaced_row() {
    for none in [json!(""), json!(0)] {
        let out = decide(
            json!([{"sku": "1", "aid": "A1", "bid": none, "p": 1, "q": 1}]),
            json!([{"sku": "1", "aid": "A1", "bid": none, "p": 2, "q": 1}]),
            json!([{"sku": "1", "bid": "B1", "p": 1, "q": 2}]),
            union(true),
        );
        assert_rows(&out, json!([{"sku": "1", "aid": "A1", "bid": "B1", "p": 2, "q": 2}]));
    }
}

#[test]
fn union_does_not_combine_different_rows_that_both_sides_added() {
    let (milo, kopi) = (json!([{"sku": "1", "name": "milo"}]), json!([{"sku": "1", "name": "kopi"}]));
    for strategy in ["Escalate", "Union"] {
        let mut policy = keyed();
        policy["on_both_changed"] = json!(strategy);
        let out = decide(json!([]), milo.clone(), kopi.clone(), policy.clone());
        assert_conflict(&out, "element '1' added divergently on both sides");
        assert_rows(&decide(json!([]), milo.clone(), milo.clone(), policy), milo.clone());
    }
}

#[test]
fn the_owner_of_the_row_wins_without_a_conflict() {
    let row = |bid: &str, name: &str, q: i64| json!([{"sku": "1", "bid": bid, "name": name, "q": q}]);
    for (agreed, a, b) in [
        // Both added a row, both changed it, or B replaced the row that A changed.
        (json!([]), row("", "milo", 1), row("B1", "kopi", 1)),
        (row("B1", "tea", 1), row("B1", "tea", 2), row("B1", "tea", 3)),
        (row("B1", "tea", 1), row("B1", "tea", 2), row("B9", "kopi", 1)),
    ] {
        for (strategy, owned) in [("OwnedByA", &a), ("OwnedByB", &b)] {
            let mut policy = keyed();
            policy["on_both_changed"] = json!(strategy);
            assert_rows(&decide(agreed.clone(), a.clone(), b.clone(), policy), owned.clone());
        }
    }
}

#[test]
fn the_names_before_0_4_0_are_an_error() {
    let old = [("on_both_changed", json!("PreferB")), ("prefer_a_on_field_conflict", json!(false))];
    for (key, value) in old {
        let mut policy = keyed();
        policy[key] = value.clone();
        let mut outer = nested();
        outer["nested"]["lines"][key] = value;
        for policy in [policy, outer] {
            let policies = json!({"fields": {"items": policy}}).to_string();
            assert!(decide_batch_impl("[]", &policies, CTX).is_err(), "{policies}");
        }
    }
}

#[test]
fn an_anchor_that_is_the_identity_does_not_prove_one_row() {
    for (identity, a_anchor, b_anchor) in [(json!(["sku"]), "aid", "sku"), (json!(["sku"]), "sku", "sku"), (json!(["sku", "uom"]), "aid", "uom")] {
        let policy = json!({"kind": "set_by_key", "identity": identity, "a_anchor": a_anchor, "b_anchor": b_anchor, "on_both_changed": "Union"});
        let row = |name: &str| json!([{"sku": "1", "uom": "cup", "name": name}]);
        let out = decide(json!([]), row("milo"), row("kopi"), policy);
        assert_conflict(&out, "added divergently on both sides");
    }
}

#[test]
fn rows_that_differ_only_in_nested_ids_are_one_row() {
    let mut policy = nested();
    policy["on_both_changed"] = json!("Union");
    policy["nested"]["lines"]["on_both_changed"] = json!("Union");
    let a = json!([{"gid": "1", "aid": "A1", "lines": [{"sku": "x", "aid": "a", "q": 1}]}]);
    let b = json!([{"gid": "1", "bid": "B1", "lines": [{"sku": "x", "bid": "b", "q": 1}]}]);
    let one = json!([{"gid": "1", "aid": "A1", "bid": "B1", "lines": [{"sku": "x", "aid": "a", "bid": "b", "q": 1}]}]);
    assert_rows(&decide(json!([]), a.clone(), b, policy.clone()), one);

    let other = json!([{"gid": "1", "bid": "B1", "lines": [{"sku": "x", "bid": "b", "q": 2}]}]);
    assert_conflict(&decide(json!([]), a, other, policy), "added divergently on both sides");
}
