use diff_fusion::domain::diff::{ChangeSource, three_way_diff};
use diff_fusion::drivers::wire::decide_batch_impl;
use serde_json::{Value, json};

const CTX: &str = r#"{"system_a":"sys_a","system_b":"sys_b"}"#;

fn decide_split(agreed: &Value, a: [Value; 2], b: [Value; 2], policies: Value) -> Value {
    let items = json!([{
        "canonical_id": "r1",
        "agreed": agreed, "base_a": a[0], "a": a[1], "base_b": b[0], "b": b[1],
    }]);
    let out = decide_batch_impl(&items.to_string(), &policies.to_string(), CTX).unwrap();
    serde_json::from_str::<Value>(&out).unwrap()[0].clone()
}

fn decide(agreed: &Value, a: Value, b: Value, policies: Value) -> Value {
    decide_split(agreed, [agreed.clone(), a], [agreed.clone(), b], policies)
}

fn owned_by(system: &str) -> Value {
    json!({"kind": "owned_by", "system": system})
}

fn assert_agreed(out: &Value, expected: Value) {
    assert_eq!(out["conflicts"], json!([]));
    assert_eq!(out["agreed_new"], expected);
}

fn assert_no_policy(out: &Value, paths: &[&str]) {
    let got: Vec<(&str, &str)> = out["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["path"].as_str().unwrap(), c["class"].as_str().unwrap()))
        .collect();
    let expected: Vec<(&str, &str)> = paths.iter().map(|p| (*p, "no_policy")).collect();
    assert_eq!(got, expected);
}

fn agreed() -> Value {
    json!({"supplier": {"name": "Acme", "tax": "7"}})
}

fn removed() -> Value {
    json!({"supplier": null})
}

fn renamed() -> Value {
    json!({"supplier": {"name": "Other", "tax": "7"}})
}

#[test]
fn owner_removal_of_an_object_stands_against_an_inner_edit() {
    let log = three_way_diff(&agreed(), &removed(), &renamed());
    let paths: Vec<_> = log.changes.iter().map(|c| (c.path.as_str(), c.source)).collect();
    assert_eq!(paths, [("supplier", ChangeSource::Both)]);

    let policies = json!({"fields": {"supplier.*": owned_by("sys_a")}});
    assert_agreed(&decide(&agreed(), removed(), renamed(), policies), removed());
}

#[test]
fn default_owner_of_a_replaced_object_takes_the_whole_value() {
    let policies = json!({"fields": {}, "default": owned_by("sys_b")});
    let out = decide(&agreed(), removed(), renamed(), policies);
    assert_eq!(out["resolved"], json!([{"path": "supplier", "value": renamed()["supplier"]}]));
    assert_agreed(&out, renamed());
}

#[test]
fn owners_of_fields_inside_a_replaced_object_do_not_decide_it() {
    let policies = json!({"fields": {
        "supplier.name": owned_by("sys_b"),
        "supplier.tax": owned_by("sys_a"),
    }});
    let out = decide(&agreed(), removed(), renamed(), policies);
    assert_eq!(out["resolved"], json!([]));
    assert_no_policy(&out, &["supplier"]);
}

#[test]
fn dropping_or_retyping_an_object_is_the_same_replacement() {
    let policies = json!({"fields": {"supplier.*": owned_by("sys_a")}});
    let dropped = decide(&agreed(), json!({}), renamed(), policies.clone());
    assert_agreed(&dropped, removed());
    let retyped = decide(&agreed(), json!({"supplier": "none"}), renamed(), policies);
    assert_agreed(&retyped, json!({"supplier": "none"}));
}

#[test]
fn wildcard_owner_beats_the_default_for_a_field_inside() {
    let policies = json!({
        "fields": {"supplier.*": owned_by("sys_a")},
        "default": owned_by("sys_b"),
    });
    assert_agreed(&decide(&agreed(), agreed(), renamed(), policies), agreed());
}

#[test]
fn exact_entry_beats_the_wildcard() {
    let policies = json!({"fields": {
        "supplier.*": owned_by("sys_a"),
        "supplier.name": owned_by("sys_b"),
    }});
    assert_agreed(&decide(&agreed(), agreed(), renamed(), policies), renamed());
}

#[test]
fn longest_wildcard_prefix_wins() {
    let policies = json!({"fields": {
        "supplier.*": owned_by("sys_a"),
        "supplier.address.*": owned_by("sys_b"),
    }});
    let agreed = json!({"supplier": {"address": {"city": "K"}, "tax": "7"}});
    let b = json!({"supplier": {"address": {"city": "P"}, "tax": "8"}});
    assert_agreed(
        &decide(&agreed, agreed.clone(), b, policies),
        json!({"supplier": {"address": {"city": "P"}, "tax": "7"}}),
    );
}

#[test]
fn entry_on_an_object_does_not_reach_inside_it() {
    let policies = json!({"fields": {"supplier": owned_by("sys_a")}});
    assert_no_policy(&decide(&agreed(), agreed(), renamed(), policies), &["supplier.name"]);
}

#[test]
fn replacement_stands_when_the_other_side_base_has_diverged() {
    let agreed = json!({"m": {"k": 1}});
    for now in [1, 3] {
        let out = decide_split(
            &agreed,
            [agreed.clone(), json!({"m": null})],
            [json!({"m": {"k": 2}}), json!({"m": {"k": now}})],
            json!({"fields": {"m.*": owned_by("sys_a")}}),
        );
        assert_agreed(&out, json!({"m": null}));
    }
}

#[test]
fn edit_inside_a_value_that_is_not_an_object_is_decided_at_it() {
    let agreed = json!({"m": null});
    let base_b = json!({"m": {"j": 5, "k": 1}});
    let b = json!({"m": {"j": 5, "k": null}});
    let out = decide_split(
        &agreed,
        [agreed.clone(), agreed.clone()],
        [base_b, b],
        json!({"fields": {"m.*": owned_by("sys_a")}}),
    );
    assert_eq!(out["changelog"]["changes"].as_array().unwrap().len(), 1);
    assert_eq!(out["changelog"]["changes"][0]["path"], "m");
    assert_eq!(out["changelog"]["changes"][0]["source"], "b");
    assert_agreed(&out, agreed.clone());
}

#[test]
fn star_alone_is_not_a_wildcard() {
    let policies = json!({"fields": {"*": owned_by("sys_a")}});
    assert_no_policy(&decide(&agreed(), agreed(), renamed(), policies), &["supplier.name"]);
}

#[test]
fn escaped_star_owns_only_the_field_named_star() {
    let policies = json!({"fields": {r"supplier.\*": owned_by("sys_a")}});
    let agreed = json!({"supplier": {"*": "1", "name": "Acme"}});
    let b = json!({"supplier": {"*": "2", "name": "Other"}});
    let out = decide(&agreed, agreed.clone(), b, policies);
    assert_no_policy(&out, &["supplier.name"]);
    assert_eq!(out["resolved"], json!([{"path": "supplier.*", "value": "1"}]));
}
