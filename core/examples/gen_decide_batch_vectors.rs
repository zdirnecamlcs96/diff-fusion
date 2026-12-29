// Generates cross-language vectors for `decide_batch`.
//
// Run:
//   cargo run --example gen_decide_batch_vectors > ../spec/vectors/decide-batch-vectors.json
//
// Rust, TS and Go replay each vector through their `decide_batch` binding
// and compare the output string byte for byte.

use diff_fusion::drivers::wire::decide_batch_impl;
use serde_json::{Value, json};

const CTX: &str = r#"{"system_a":"a","system_b":"b"}"#;

fn entry(name: &str, items: Value, policy_doc: &str) -> Value {
    text_entry(name, items.to_string(), policy_doc)
}

fn text_entry(name: &str, items: String, policy_doc: &str) -> Value {
    let (expected, is_err) = match decide_batch_impl(&items, policy_doc, CTX) {
        Ok(s) => (s, false),
        Err(e) => (e, true),
    };
    json!({
        "name": name,
        "items": items,
        "policyDoc": policy_doc,
        "ctx": CTX,
        "expected": expected,
        "isErr": is_err,
    })
}

fn rec(id: &str, agreed: Value, base_a: Value, a: Value, base_b: Value, b: Value) -> Value {
    json!({"canonical_id": id, "agreed": agreed, "base_a": base_a, "a": a, "base_b": base_b, "b": b})
}

fn unparsable_middle_record(name: &str, a: &str, policy_doc: &str) -> Value {
    let good = |id: &str| {
        rec(
            id,
            json!({"qty":1}),
            json!({"qty":1}),
            json!({"qty":2}),
            json!({"qty":1}),
            json!({"qty":1}),
        )
    };
    let bad = format!(
        r#"{{"canonical_id":"bad","agreed":{{}},"base_a":{{}},"a":{a},"base_b":{{}},"b":{{}}}}"#
    );
    text_entry(
        name,
        format!("[{},{bad},{}]", good("r1"), good("r3")),
        policy_doc,
    )
}

fn edit_of_b(id: &str, agreed: Value, b: Value) -> Value {
    rec(id, agreed.clone(), agreed.clone(), agreed.clone(), agreed, b)
}

fn ownership_entries() -> Vec<Value> {
    let by = |system: &str| json!({"kind": "owned_by", "system": system});
    let doc = |fields: Value| json!({"fields": fields}).to_string();
    let agreed = json!({"supplier":{"name":"Acme","tax":"7"}});
    let renamed = json!({"supplier":{"name":"Other","tax":"7"}});
    let removed = json!({"supplier":null});
    let replaced = json!([rec("r1", agreed.clone(), agreed.clone(), removed, agreed.clone(), renamed.clone())]);
    let edited = json!([edit_of_b("r1", agreed, renamed)]);
    let diverged = |id: &str, b: Value| {
        let m = json!({"m":{"k":1}});
        rec(id, m.clone(), m, json!({"m":null}), json!({"m":{"k":2}}), b)
    };
    vec![
        entry(
            "wildcard-owner-removal-stands-against-an-inner-edit",
            replaced.clone(),
            &doc(json!({"supplier.*": by("a")})),
        ),
        entry(
            "default-owner-takes-the-whole-replaced-object",
            replaced.clone(),
            &json!({"fields": {}, "default": by("b")}).to_string(),
        ),
        entry(
            "inner-owners-do-not-decide-a-replaced-object",
            replaced,
            &doc(json!({"supplier.name": by("b"), "supplier.tax": by("a")})),
        ),
        entry(
            "wildcard-owner-beats-the-default-inside",
            edited.clone(),
            &json!({"fields": {"supplier.*": by("a")}, "default": by("b")}).to_string(),
        ),
        entry(
            "exact-entry-beats-the-wildcard",
            edited.clone(),
            &doc(json!({"supplier.*": by("a"), "supplier.name": by("b")})),
        ),
        entry(
            "longest-wildcard-prefix-wins",
            json!([edit_of_b(
                "r1",
                json!({"supplier":{"address":{"city":"K"},"tax":"7"}}),
                json!({"supplier":{"address":{"city":"P"},"tax":"8"}})
            )]),
            &doc(json!({"supplier.*": by("a"), "supplier.address.*": by("b")})),
        ),
        entry(
            "entry-on-an-object-does-not-reach-inside",
            edited.clone(),
            &doc(json!({"supplier": by("a")})),
        ),
        entry(
            "replacement-stands-with-a-diverged-base",
            json!([diverged("r1", json!({"m":{"k":1}})), diverged("r2", json!({"m":{"k":3}}))]),
            &doc(json!({"m.*": by("a")})),
        ),
        entry(
            "edit-inside-a-non-object-agreed-value",
            json!([rec(
                "r1",
                json!({"m":null}),
                json!({"m":null}),
                json!({"m":null}),
                json!({"m":{"j":5,"k":1}}),
                json!({"m":{"j":5,"k":null}})
            )]),
            &doc(json!({"m.*": by("a")})),
        ),
        entry("star-alone-is-not-a-wildcard", edited, &doc(json!({"*": by("a")}))),
        entry(
            "escaped-star-owns-only-the-field-named-star",
            json!([edit_of_b(
                "r1",
                json!({"supplier":{"*":"1","name":"Acme"}}),
                json!({"supplier":{"*":"2","name":"Other"}})
            )]),
            &doc(json!({r"supplier.\*": by("a")})),
        ),
    ]
}

fn null_write_entries() -> Vec<Value> {
    let owned = r#"{"fields":{},"default":{"kind":"owned_by","system":"a"}}"#;
    let y = json!({"y":2});
    vec![
        entry(
            "no-null-write-for-a-rejected-field-the-side-never-held",
            json!([edit_of_b("r1", y.clone(), json!({"x":1,"y":2}))]),
            owned,
        ),
        entry(
            "no-null-write-after-the-sides-removed-the-null-key",
            json!([rec("r1", json!({"x":null,"y":2}), y.clone(), y.clone(), y.clone(), y)]),
            owned,
        ),
    ]
}

fn main() {
    let additive = r#"{"fields":{"qty":{"kind":"additive"}}}"#;
    let owned = r#"{"fields":{"price":{"kind":"owned_by","system":"a"},"note":{"kind":"owned_by","system":"b"}}}"#;
    let none = r#"{"fields":{}}"#;
    let mut vectors = vec![
        entry("empty-batch", json!([]), additive),
        entry(
            "additive-both-sides",
            json!([rec("r1", json!({"qty":10}), json!({"qty":10}), json!({"qty":12}), json!({"qty":10}), json!({"qty":13}))]),
            additive,
        ),
        entry(
            "no-change-noop",
            json!([rec("r1", json!({"qty":5}), json!({"qty":5}), json!({"qty":5}), json!({"qty":5}), json!({"qty":5}))]),
            additive,
        ),
        entry(
            "owned-fields-push-to-the-other-side",
            json!([rec(
                "r1",
                json!({"price":1,"note":"x"}),
                json!({"price":1,"note":"x"}),
                json!({"price":2,"note":"x"}),
                json!({"price":1,"note":"x"}),
                json!({"price":1,"note":"y"})
            )]),
            owned,
        ),
        entry(
            "diverged-base-additive",
            // B's base already holds a write A never got.
            json!([rec("r1", json!({"qty":10}), json!({"qty":10}), json!({"qty":12}), json!({"qty":13}), json!({"qty":13}))]),
            additive,
        ),
        entry(
            "unresolved-conflict-has-no-agreed-new",
            json!([rec("r1", json!({"x":1}), json!({"x":1}), json!({"x":2}), json!({"x":1}), json!({"x":3}))]),
            none,
        ),
        entry(
            "per-record-error-is-positional",
            json!([
                rec("r1", json!({"qty":1}), json!({"qty":1}), json!({"qty":2}), json!({"qty":1}), json!({"qty":1})),
                {"canonical_id": "bad", "agreed": {}},
                rec("r3", json!({"qty":1}), json!({"qty":1}), json!({"qty":1}), json!({"qty":1}), json!({"qty":4}))
            ]),
            additive,
        ),
        unparsable_middle_record(
            "out-of-range-number-is-a-record-error",
            r#"{"qty":1e400}"#,
            additive,
        ),
        unparsable_middle_record(
            "over-deep-document-is-a-record-error",
            &format!(r#"{{"qty":{}{}}}"#, "[".repeat(200), "]".repeat(200)),
            additive,
        ),
        entry("malformed-items-array", json!({"not": "an array"}), additive),
    ];
    vectors.extend(ownership_entries());
    vectors.extend(null_write_entries());
    let doc = json!({"decideBatch": vectors});
    println!("{}", serde_json::to_string_pretty(&doc).unwrap());
}
