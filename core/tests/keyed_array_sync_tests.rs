//! Random edits on one or both sides, checked by what each side holds after
//! the pushes. The seed is fixed. `SYNC_CASES` sets the number of cases (the
//! release check uses 1,000,000 with `--release`).
//!
//! The generator writes no `null` inside a row: `null` on one side against a
//! missing key on the other is still written back and forth. It also leaves out
//! placeholder and shared IDs, an anchor that is the identity, `Remove` and
//! `Exclude`, first syncs, IDs that only a side's base holds, and failed or
//! lost pushes to A.

use diff_fusion::domain::compare::json_equal;
use diff_fusion::drivers::wire::decide_batch_impl;
use proptest::prelude::*;
use proptest::sample::Index;
use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
use serde_json::{Value, json};

#[derive(Debug, Clone)]
enum Edit {
    Set(Index, &'static str),
    /// Insert a row and renumber the rows below it, as a form does.
    Insert(Index),
    Delete(Index),
    Swap(Index, Index),
    /// Nested array of a row: change a row, add one, clear, or leave the key out.
    Mods(Index, u8),
    /// The system gives every row a new ID on save.
    NewIds,
    Note,
}

fn edit() -> impl Strategy<Value = Edit> {
    let i = || any::<Index>();
    prop_oneof![
        4 => (i(), prop_oneof![Just("p"), Just("q")]).prop_map(|(i, f)| Edit::Set(i, f)),
        3 => i().prop_map(Edit::Insert),
        2 => i().prop_map(Edit::Delete),
        1 => (i(), i()).prop_map(|(i, j)| Edit::Swap(i, j)),
        3 => (i(), 0u8..4).prop_map(|(i, op)| Edit::Mods(i, op)),
        1 => Just(Edit::NewIds),
        1 => Just(Edit::Note),
    ]
}

fn renumber(rows: &mut [Value]) {
    for (i, row) in rows.iter_mut().enumerate() {
        row["line"] = json!(i + 1);
    }
}

/// `side`'s document after its user made `edits`. Every new value names the
/// edit, so no two edits write the same one.
fn apply(doc: &Value, edits: &[Edit], side: &str) -> Value {
    let mut doc = doc.clone();
    for (n, edit) in edits.iter().enumerate() {
        let tag = format!("{side}{n}");
        if let Edit::Note = edit {
            doc["note"] = json!(tag);
            continue;
        }
        let rows = doc["lines"].as_array_mut().unwrap();
        let len = rows.len();
        match edit {
            Edit::Insert(i) => {
                let row = json!({"new": tag, "p": 0, "q": 0, (format!("{side}_ref")): tag, "mods": []});
                rows.insert(i.index(len + 1), row);
                renumber(rows);
            }
            _ if len == 0 => {}
            Edit::NewIds => {
                for (i, row) in rows.iter_mut().enumerate() {
                    row[format!("{side}_ref")] = json!(format!("{tag}-{i}"));
                }
            }
            Edit::Set(i, field) => rows[i.index(len)][*field] = json!(tag),
            Edit::Delete(i) => {
                rows.remove(i.index(len));
                renumber(rows);
            }
            Edit::Swap(i, j) => {
                rows.swap(i.index(len), j.index(len));
                renumber(rows);
            }
            Edit::Mods(i, op) => {
                let row = rows[i.index(len)].as_object_mut().unwrap();
                let mods = row.entry("mods").or_insert(json!([])).as_array_mut().unwrap();
                match op {
                    0 if !mods.is_empty() => mods[0]["x"] = json!(tag),
                    0 | 1 => mods.push(json!({"m": tag, "new": tag, (format!("{side}_mod")): tag})),
                    2 => mods.clear(),
                    _ => {
                        row.remove("mods");
                    }
                }
            }
            Edit::Note => unreachable!(),
        }
    }
    doc
}

fn agreed(rows: usize) -> Value {
    let row = |i: usize| {
        json!({"line": i, "a_ref": format!("A{i}"), "b_ref": format!("B{i}"), "p": 0, "q": 0,
               "mods": [{"m": "ice", "x": 0, "a_mod": "A1", "b_mod": "B1"}, {"m": "sugar", "x": 0, "a_mod": "A2", "b_mod": "B2"}]})
    };
    json!({"note": "", "lines": (1..=rows).map(row).collect::<Vec<_>>()})
}

fn policy(strategy: &str, a_owns: bool, both_added: &str) -> Value {
    let keyed = |identity: &str, prefix: &str, nested: Value| {
        json!({"identity": [identity], "a_anchor": format!("a_{prefix}"),
               "b_anchor": format!("b_{prefix}"), "on_both_changed": strategy, "on_both_added": both_added,
               "field_owner": if a_owns { "A" } else { "B" }, "nested": nested})
    };
    let mut lines = keyed("line", "ref", json!({"mods": keyed("m", "mod", json!({}))}));
    lines["kind"] = json!("set_by_key");
    json!({"fields": {"lines": lines, "note": {"kind": "owned_by", "system": "sys_a"}}})
}

fn decide(policy: &Value, agreed: &Value, [base_a, a]: [&Value; 2], [base_b, b]: [&Value; 2]) -> Value {
    let item = json!([{"canonical_id": "1", "agreed": agreed, "base_a": base_a, "a": a, "base_b": base_b, "b": b}]);
    let ctx = r#"{"system_a":"sys_a","system_b":"sys_b"}"#;
    let out = decide_batch_impl(&item.to_string(), &policy.to_string(), ctx).unwrap();
    serde_json::from_str::<Value>(&out).unwrap()[0].take()
}

fn push(doc: &Value, patch: &Value) -> Value {
    let mut doc = doc.clone();
    for change in patch.as_array().into_iter().flatten() {
        doc[change["path"].as_str().unwrap()] = change["value"].clone();
    }
    doc
}

fn rows(doc: &Value) -> &Vec<Value> {
    doc["lines"].as_array().unwrap()
}

fn by_ref<'a>(doc: &'a Value, row: &Value) -> Option<&'a Value> {
    rows(doc).iter().find(|r| r.get("a_ref") == row.get("a_ref") && r.get("b_ref") == row.get("b_ref"))
}

/// The tags of the rows a side added: top-level ones, and nested ones too.
fn added(doc: &Value) -> (Vec<&Value>, Vec<&Value>) {
    let nested = rows(doc).iter().filter_map(|r| r["mods"].as_array()).flatten().filter_map(|m| m.get("new"));
    (rows(doc).iter().filter_map(|r| r.get("new")).collect(), nested.collect())
}

fn check(old: &Value, a: &Value, b: &Value, (strategy, a_owns, both_added): (&str, bool, &str)) -> Result<bool, String> {
    let policy = policy(strategy, a_owns, both_added);
    let out = decide(&policy, old, [old, a], [old, b]);
    if out["conflicts"] != json!([]) {
        return if a["lines"] == old["lines"] || b["lines"] == old["lines"] {
            Err(format!("a change on one side is a conflict: {}", out["conflicts"]))
        } else {
            Ok(false)
        };
    }
    let new = &out["agreed_new"];

    let (a2, b2) = (push(a, &out["push_a"]), push(b, &out["push_b"]));
    for (side, doc) in [("a", &a2), ("b", &b2)] {
        if !json_equal(doc, new) {
            return Err(format!("after the push, {side} is not agreed_new: {doc}"));
        }
    }
    let again = decide(&policy, new, [&a2, &a2], [&b2, &b2]);
    if !again["push_a"].is_null() || !again["push_b"].is_null() || again["conflicts"] != json!([]) {
        return Err(format!("a second sync without edits is not empty: {again}"));
    }
    let retry = decide(&policy, new, [&a2, &a2], [b, b]);
    if !json_equal(&push(b, &retry["push_b"]), new) || !retry["push_a"].is_null() {
        return Err(format!("the retry of a failed push to b does not converge: {retry}"));
    }

    // The push to B landed, B gave the new rows its IDs, and the response was
    // lost. Nobody edited, so `on_both_added` must not add a conflict. Left out: a
    // side also gave its old rows new IDs. Nothing links those rows to their
    // base, and the retry can be a conflict.
    let mut landed = b2.clone();
    for (i, row) in landed["lines"].as_array_mut().unwrap().iter_mut().enumerate() {
        if row.get("b_ref").is_none() {
            row["b_ref"] = json!(format!("landed-{i}"));
        }
        for (n, inner) in row["mods"].as_array_mut().into_iter().flatten().enumerate() {
            if inner.get("b_mod").is_none() {
                inner["b_mod"] = json!(format!("landed-{i}-{n}"));
            }
        }
    }
    let retry_lost = |both_added| {
        let policy = self::policy(strategy, a_owns, both_added);
        decide(&policy, new, [&a2, &a2], [b, &landed])
    };
    let (lost, merge) = (retry_lost(both_added), retry_lost("Merge"));
    let same_ids = [a, b].iter().all(|side| rows(side).iter().all(|r| r.get("new").is_some() || by_ref(old, r).is_some()));
    if same_ids && merge["conflicts"] == json!([]) && lost != merge {
        return Err(format!("a lost response is not one row: {lost}\nwith Merge: {merge}"));
    }

    let (kept, kept_nested) = added(new);
    for (name, side, own_ref) in [("OwnedByA", a, "a_ref"), ("OwnedByB", b, "b_ref")] {
        let (_, nested) = added(side);
        // Known limit of Union: an added row on the line of an agreed row that
        // this side no longer holds counts as that row.
        let replaced = |r: &Value| {
            rows(old).iter().any(|e| e["line"] == r["line"] && !rows(side).iter().any(|s| s.get(own_ref) == e.get(own_ref)))
        };
        let one_side = a["lines"] == old["lines"] || b["lines"] == old["lines"];
        let mut top = rows(side).iter().filter(|r| one_side || strategy != "Union" || !replaced(r)).filter_map(|r| r.get("new"));
        let stays = strategy == name || (!strategy.starts_with("Owned") && both_added == "Escalate");
        if stays && let Some(tag) = top.find(|t| !kept.contains(t)) {
            return Err(format!("the added row {tag} is lost"));
        }
        // OwnedByA and OwnedByB take a whole row, with its nested rows.
        if both_added == "Escalate" && (one_side || !strategy.starts_with("Owned"))
            && let Some(tag) = nested.iter().find(|t| !kept_nested.contains(t))
        {
            return Err(format!("the added nested row {tag} is lost"));
        }
    }

    if new["note"] != a["note"] {
        return Err("the owner's note lost".into());
    }
    for row in rows(old) {
        let (Some(in_a), Some(in_b)) = (by_ref(a, row), by_ref(b, row)) else { continue };
        let Some(merged) = by_ref(new, row) else {
            return Err(format!("a row that both sides hold is gone: {row}"));
        };
        let nested = |r: &Value| r["mods"].as_array().map_or(0, Vec::len);
        if strategy == "Union" && in_a != row && in_b != row && nested(merged) == 0 && nested(in_a) + nested(in_b) > 0
            && in_a.get("mods") != Some(&json!([])) && in_b.get("mods") != Some(&json!([]))
        {
            return Err(format!("nested rows are gone: {merged}"));
        }
        for field in ["p", "q"] {
            let (va, vb, was) = (&in_a[field], &in_b[field], &row[field]);
            let a_wins = match strategy {
                "OwnedByA" => true,
                "OwnedByB" => false,
                _ => a_owns,
            };
            let want = match (va != was, vb != was) {
                (true, true) => if a_wins { va } else { vb },
                (true, false) if !strategy.starts_with("Owned") => va,
                (false, true) if !strategy.starts_with("Owned") => vb,
                _ => continue,
            };
            if &merged[field] != want {
                return Err(format!("{field} is {}, expected {want}: {merged}", merged[field]));
            }
        }
    }
    Ok(true)
}

#[test]
fn a_sync_loses_nothing_and_settles() {
    let cases = std::env::var("SYNC_CASES").map_or(5_000, |n| n.parse().unwrap());
    let config = Config { cases, failure_persistence: None, ..Config::default() };
    let mut runner = TestRunner::new_with_rng(config, TestRng::from_seed(RngAlgorithm::ChaCha, &[7; 32]));
    let strategies = prop_oneof![Just("Escalate"), Just("OwnedByA"), Just("OwnedByB"), Just("Union")];
    let edits = || proptest::collection::vec(edit(), 0..4);
    let input = (0usize..4, edits(), edits(), strategies, any::<bool>(), prop_oneof![4 => Just("Escalate"), 1 => Just("Merge")]);
    let (merged, conflicts) = (std::cell::Cell::new(0u32), std::cell::Cell::new(0u32));
    runner
        .run(&input, |(size, edits_a, edits_b, strategy, a_owns, both_added)| {
            let old = agreed(size);
            let (a, b) = (apply(&old, &edits_a, "a"), apply(&old, &edits_b, "b"));
            match check(&old, &a, &b, (strategy, a_owns, both_added)) {
                Ok(resolved) => {
                    let count = if resolved { &merged } else { &conflicts };
                    count.set(count.get() + 1);
                    Ok(())
                }
                Err(why) => Err(TestCaseError::fail(format!(
                    "{why}\npolicy {strategy} a_owns={a_owns} on_both_added={both_added}\nagreed {old}\na {a}\nb {b}"
                ))),
            }
        })
        .unwrap_or_else(|e| panic!("{e}"));
    println!("{} merged, {} conflicts", merged.get(), conflicts.get());
    assert!(merged.get() > cases / 4, "too few merges to prove anything: {}", merged.get());
}
