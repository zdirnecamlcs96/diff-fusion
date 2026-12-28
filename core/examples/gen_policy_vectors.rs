// Generates cross-language vectors for the policies: each one resolved
// against diverged per-side bases (retries after a partial push failure).
//
// Run:
//   cargo run --example gen_policy_vectors > ../spec/vectors/policy-vectors.json
//
// Each vector runs two wire calls, the same ones every runtime makes:
//   changelog = three_way_diff_split_impl(agreed, baseA, a, baseB, b)
//   expected  = resolve_impl(agreed, changelog, policyDoc, ctx)
// Both outputs are stored, so a runtime can tell which step diverged.
// Inputs and outputs are JSON-encoded strings (see gen_kernel_vectors.rs).

use diff_fusion::drivers::wire::{resolve_impl, three_way_diff_split_impl};
use serde_json::{Value, json};

const CTX: &str = r#"{"system_a":"x","system_b":"y"}"#;

const FIRST_SYNC: &str = r#"{"system_a":"x","system_b":"y","first_sync":true}"#;

fn entry(name: &str, agreed: &str, base_a: &str, a: &str, base_b: &str, b: &str, policy_doc: &str) -> Value {
    entry_with_ctx(CTX, name, agreed, base_a, a, base_b, b, policy_doc)
}

/// A first sync as the orchestrators seed it: agreed and both bases are A's
/// document.
fn first_sync(name: &str, a: &str, b: &str, policy_doc: &str) -> Value {
    entry_with_ctx(FIRST_SYNC, name, a, a, a, a, b, policy_doc)
}

#[allow(clippy::too_many_arguments)]
fn entry_with_ctx(ctx: &str, name: &str, agreed: &str, base_a: &str, a: &str, base_b: &str, b: &str, policy_doc: &str) -> Value {
    let changelog = three_way_diff_split_impl(agreed, base_a, a, base_b, b).expect("valid inputs");
    let (expected, is_err) = match resolve_impl(agreed, &changelog, policy_doc, ctx) {
        Ok(s) => (s, false),
        Err(e) => (e, true),
    };
    json!({
        "name": name,
        "agreed": agreed,
        "baseA": base_a,
        "a": a,
        "baseB": base_b,
        "b": b,
        "policyDoc": policy_doc,
        "ctx": ctx,
        "changelog": changelog,
        "expected": expected,
        "isErr": is_err,
    })
}

fn main() {
    let additive = r#"{"fields":{"qty":{"kind":"additive"}}}"#;
    let append = r#"{"fields":{"tags":{"kind":"append"}}}"#;
    let owned = r#"{"fields":{"price":{"kind":"owned_by","system":"x"}}}"#;
    let state = r#"{"fields":{"status":{"kind":"state_machine","transitions":[{"from":"open","to":"approved"},{"from":"approved","to":"shipped"}]}}}"#;
    let set_by_key =
        r#"{"fields":{"items":{"kind":"set_by_key","identity":["sku"],"a_anchor":"sku","b_anchor":"sku"}}}"#;
    let union_a = r#"{"fields":{"items":{"kind":"set_by_key","identity":["sku"],"a_anchor":"sku","b_anchor":"sku","on_both_changed":"Union"}}}"#;
    let union_b = r#"{"fields":{"items":{"kind":"set_by_key","identity":["sku"],"a_anchor":"sku","b_anchor":"sku","on_both_changed":"Union","prefer_a_on_field_conflict":false}}}"#;
    let anchored =
        r#"{"fields":{"items":{"kind":"set_by_key","identity":["sku"],"a_anchor":"aid","b_anchor":"bid"}}}"#;

    let lots = r#"{"fields":{"items":{"kind":"set_by_key","identity":["sku"],"a_anchor":"aid","b_anchor":"bid","nested":{"lots":{"identity":["lot"],"a_anchor":"aid","b_anchor":"bid"}}}}}"#;

    let vectors = vec![
        // ─── Additive ──────────────────────────────────────────────────────
        // 1.1 retry: agreed 15 (A's +2 merged), B still 13 with base 13 -> no change.
        entry("additive-retry-no-double-apply", r#"{"qty":15}"#, r#"{"qty":15}"#, r#"{"qty":15}"#, r#"{"qty":13}"#, r#"{"qty":13}"#, additive),
        // User edit on B (+2) between the failed push and the retry.
        entry("additive-retry-with-user-edit", r#"{"qty":15}"#, r#"{"qty":15}"#, r#"{"qty":15}"#, r#"{"qty":13}"#, r#"{"qty":15}"#, additive),
        entry("additive-both-bases-diverged", r#"{"qty":20}"#, r#"{"qty":18}"#, r#"{"qty":19}"#, r#"{"qty":17}"#, r#"{"qty":20}"#, additive),
        entry("additive-equal-bases-classic", r#"{"qty":10}"#, r#"{"qty":10}"#, r#"{"qty":12}"#, r#"{"qty":10}"#, r#"{"qty":13}"#, additive),
        // ─── Append ────────────────────────────────────────────────────────
        entry("append-retry-no-duplicate", r#"{"tags":["x","a1","b1"]}"#, r#"{"tags":["x","a1","b1"]}"#, r#"{"tags":["x","a1","b1"]}"#, r#"{"tags":["x","b1"]}"#, r#"{"tags":["x","b1"]}"#, append),
        entry("append-diverged-base-new-item", r#"{"tags":["x","a1","b1"]}"#, r#"{"tags":["x","a1","b1"]}"#, r#"{"tags":["x","a1","b1"]}"#, r#"{"tags":["x","b1"]}"#, r#"{"tags":["x","b1","b2"]}"#, append),
        // ─── OwnedBy (ignores per-side bases) ──────────────────────────────────
        entry("owned-by-owner-diverged-base", r#"{"price":15}"#, r#"{"price":12}"#, r#"{"price":20}"#, r#"{"price":15}"#, r#"{"price":15}"#, owned),
        // ─── StateMachine: transition checked from the side's own base ─────
        entry("state-machine-from-side-base", r#"{"status":"approved"}"#, r#"{"status":"approved"}"#, r#"{"status":"approved"}"#, r#"{"status":"open"}"#, r#"{"status":"approved"}"#, state),
        entry("state-machine-illegal-from-side-base", r#"{"status":"approved"}"#, r#"{"status":"approved"}"#, r#"{"status":"approved"}"#, r#"{"status":"open"}"#, r#"{"status":"shipped"}"#, state),
        // A move legal from the side's base must not take agreed backwards.
        entry("state-machine-cannot-move-agreed-backwards", r#"{"status":"shipped"}"#, r#"{"status":"shipped"}"#, r#"{"status":"shipped"}"#, r#"{"status":"open"}"#, r#"{"status":"approved"}"#, state),
        // ─── SetByKey: diverged side rebased onto agreed first ─────────────
        entry(
            "set-by-key-diverged-base",
            r#"{"items":[{"sku":"x","q":1},{"sku":"y","q":2}]}"#,
            r#"{"items":[{"sku":"x","q":1},{"sku":"y","q":2}]}"#,
            r#"{"items":[{"sku":"x","q":1},{"sku":"y","q":2}]}"#,
            r#"{"items":[{"sku":"x","q":1}]}"#,
            r#"{"items":[{"sku":"x","q":5}]}"#,
            set_by_key,
        ),
        entry(
            "set-by-key-union-keeps-both-edits-prefer-a",
            r#"{"items":[{"sku":"x","price":1,"qty":1}]}"#,
            r#"{"items":[{"sku":"x","price":1,"qty":1}]}"#,
            r#"{"items":[{"sku":"x","price":2,"qty":1}]}"#,
            r#"{"items":[{"sku":"x","price":1,"qty":1}]}"#,
            r#"{"items":[{"sku":"x","price":1,"qty":5}]}"#,
            union_a,
        ),
        entry(
            "set-by-key-union-keeps-both-edits-prefer-b",
            r#"{"items":[{"sku":"x","price":1,"qty":1}]}"#,
            r#"{"items":[{"sku":"x","price":1,"qty":1}]}"#,
            r#"{"items":[{"sku":"x","price":2,"qty":1}]}"#,
            r#"{"items":[{"sku":"x","price":1,"qty":1}]}"#,
            r#"{"items":[{"sku":"x","price":1,"qty":5}]}"#,
            union_b,
        ),
        entry(
            "set-by-key-duplicate-identity",
            r#"{"items":[{"sku":"X","q":1}]}"#,
            r#"{"items":[{"sku":"X","q":1}]}"#,
            r#"{"items":[{"sku":"X","q":1},{"sku":"X","q":2}]}"#,
            r#"{"items":[{"sku":"X","q":1}]}"#,
            r#"{"items":[{"sku":"X","q":1}]}"#,
            set_by_key,
        ),
        entry(
            "set-by-key-unknown-anchor-without-identity",
            r#"{"items":[{"sku":"x","aid":1}]}"#,
            r#"{"items":[{"sku":"x","aid":1}]}"#,
            r#"{"items":[{"sku":"x","aid":1},{"aid":99,"q":1}]}"#,
            r#"{"items":[{"sku":"x","aid":1}]}"#,
            r#"{"items":[{"sku":"x","aid":1}]}"#,
            anchored,
        ),
        entry(
            "set-by-key-null-identity",
            r#"{"items":[{"sku":"x"}]}"#,
            r#"{"items":[{"sku":"x"}]}"#,
            r#"{"items":[{"sku":"x"},{"sku":null,"q":1}]}"#,
            r#"{"items":[{"sku":"x"}]}"#,
            r#"{"items":[{"sku":"x"}]}"#,
            set_by_key,
        ),
        entry(
            "set-by-key-number-notation-is-not-a-change",
            r#"{"items":[{"sku":"x","q":5,"n":0},{"sku":"y","q":1}]}"#,
            r#"{"items":[{"sku":"x","q":5,"n":0},{"sku":"y","q":1}]}"#,
            r#"{"items":[{"sku":"x","q":5.0,"n":0},{"sku":"y","q":2}]}"#,
            r#"{"items":[{"sku":"x","q":5,"n":0},{"sku":"y","q":1}]}"#,
            r#"{"items":[{"sku":"x","q":5,"n":1},{"sku":"y","q":1}]}"#,
            set_by_key,
        ),
        // ─── SetByKey on a first sync: no agreed rows ──────────────────────
        first_sync(
            "set-by-key-first-sync-keeps-rows-of-both-sides",
            r#"{"items":[{"sku":"X","q":1},{"sku":"Y","q":2}]}"#,
            r#"{"items":[{"sku":"X","q":1},{"sku":"Z","q":3}]}"#,
            anchored,
        ),
        first_sync(
            "set-by-key-first-sync-keeps-nested-rows",
            r#"{"items":[{"sku":"X","lots":[{"lot":"L1"},{"lot":"L2"}]}]}"#,
            r#"{"items":[{"sku":"X","lots":[{"lot":"L1"}]}]}"#,
            lots,
        ),
        first_sync(
            "set-by-key-first-sync-matched-pair",
            r#"{"items":[{"sku":"X","q":1,"aid":"a1"}]}"#,
            r#"{"items":[{"sku":"X","q":6,"bid":"b1"}]}"#,
            anchored,
        ),
        first_sync("set-by-key-first-sync-side-without-the-array", r#"{"items":[{"sku":"X"}]}"#, r#"{}"#, anchored),
        first_sync("set-by-key-first-sync-side-with-a-null-array", r#"{"items":[{"sku":"X"}]}"#, r#"{"items":null}"#, anchored),
        entry(
            "set-by-key-without-first-sync-a-missing-row-is-removed",
            r#"{"items":[{"sku":"X","q":1},{"sku":"Y","q":2}]}"#,
            r#"{"items":[{"sku":"X","q":1},{"sku":"Y","q":2}]}"#,
            r#"{"items":[{"sku":"X","q":1},{"sku":"Y","q":2}]}"#,
            r#"{"items":[{"sku":"X","q":1},{"sku":"Y","q":2}]}"#,
            r#"{"items":[{"sku":"X","q":1},{"sku":"Z","q":3}]}"#,
            anchored,
        ),
        first_sync("set-by-key-first-sync-no-side-holds-the-array", r#"{"items":null}"#, r#"{}"#, anchored),
        entry_with_ctx(
            FIRST_SYNC,
            "set-by-key-first-sync-from-an-empty-ancestor",
            r#"{}"#,
            r#"{}"#,
            r#"{"items":[{"sku":"X","q":1},{"sku":"Y","q":2}]}"#,
            r#"{}"#,
            r#"{"items":[{"sku":"X","q":6},{"sku":"Z","q":3}]}"#,
            anchored,
        ),
        entry(
            "set-by-key-agreed-without-the-array",
            r#"{}"#,
            r#"{}"#,
            r#"{"items":[{"sku":"X"}]}"#,
            r#"{}"#,
            r#"{}"#,
            anchored,
        ),
        entry(
            "set-by-key-side-without-the-array-turns-null",
            r#"{"items":[{"sku":"X"}]}"#,
            r#"{"items":[{"sku":"X"}]}"#,
            r#"{"items":[{"sku":"X"}]}"#,
            r#"{}"#,
            r#"{"items":null}"#,
            anchored,
        ),
        entry(
            "set-by-key-base-without-the-array",
            r#"{"items":[{"sku":"X"}]}"#,
            r#"{"items":[{"sku":"X"}]}"#,
            r#"{"items":[{"sku":"X"}]}"#,
            r#"{}"#,
            r#"{"items":[{"sku":"Z"}]}"#,
            anchored,
        ),
    ];

    let out = json!({ "policy": Value::Array(vectors) });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}
