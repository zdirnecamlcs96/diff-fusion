//! `set_by_key` never loses a row silently: every small case, checked against
//! the rule modelled in `spec/tla/RowMatch.tla`.
//!
//! With the default knobs a merge only moves whole rows, so the rows of a
//! resolved merge are known without matching any row:
//! `(A ∩ B) ∪ (A \ agreed) ∪ (B \ agreed)`. The merge must return exactly
//! those rows, each with its own identity, or a conflict.

use diff_fusion::application::policy::structural::{OnBothChanged, SetByKey};
use diff_fusion::application::policy::{MergeContext, MergeOutcome, MergePolicy};
use diff_fusion::domain::diff::{ChangeSource, FieldChange};
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;

type Rows = Vec<Value>;

fn policy(on_both_changed: OnBothChanged) -> SetByKey {
    let mut policy = SetByKey::new(vec!["line".into()], "a_ref", "b_ref");
    policy.on_both_changed = on_both_changed;
    policy
}

/// The merge of one array, with each side's own base.
fn merge(policy: &SetByKey, agreed: &Rows, bases: [&Rows; 2], sides: [&Rows; 2], ctx: &MergeContext) -> Option<Rows> {
    let new = |i: usize| (sides[i] != bases[i]).then(|| json!(sides[i]));
    let base = |i: usize| (bases[i] != agreed).then(|| json!(bases[i]));
    let (new_from_a, new_from_b) = (new(0), new(1));
    let source = match (&new_from_a, &new_from_b) {
        (Some(_), None) => ChangeSource::A,
        (None, Some(_)) => ChangeSource::B,
        _ => ChangeSource::Both,
    };
    let change = FieldChange {
        path: "lines".into(),
        old_value: json!(agreed),
        new_from_a,
        new_from_b,
        source,
        base_from_a: base(0),
        base_from_b: base(1),
    };
    match policy.merge(&change, ctx) {
        MergeOutcome::Resolved(Value::Array(rows)) => Some(rows),
        MergeOutcome::Conflict { .. } => None,
        other => panic!("unexpected outcome {other:?}"),
    }
}

fn ctx() -> MergeContext {
    MergeContext::new("a", "b")
}

fn three_way(on_both_changed: OnBothChanged, agreed: &Rows, a: &Rows, b: &Rows) -> Option<Rows> {
    merge(&policy(on_both_changed), agreed, [agreed, agreed], [a, b], &ctx())
}

/// `(a ∩ b) ∪ (a \ base) ∪ (b \ base)`
fn expected(base: &[Value], a: &[Value], b: &[Value]) -> Rows {
    let mut out: Rows = a.iter().filter(|r| b.contains(r) || !base.contains(r)).cloned().collect();
    for row in b {
        if !base.contains(row) && !out.contains(row) {
            out.push(row.clone());
        }
    }
    out
}

fn same_rows(x: &[Value], y: &[Value]) -> bool {
    x.len() == y.len() && x.iter().all(|r| y.contains(r))
}

fn distinct(rows: &[Value], field: &str) -> bool {
    let mut seen = BTreeSet::new();
    rows.iter().filter_map(|r| r.get(field)).all(|v| seen.insert(v.to_string()))
}

/// Agreed arrays of 0 to 2 rows: with both refs, with B's only, with none,
/// and with an empty ref that both rows share.
fn agreed_arrays() -> Vec<Rows> {
    let both = json!([{"line": 1, "a_ref": "A1", "b_ref": "B1", "q": 0}, {"line": 2, "a_ref": "A2", "b_ref": "B2", "q": 0}]);
    let b_only = json!([{"line": 1, "b_ref": "B1", "q": 0}, {"line": 2, "b_ref": "B2", "q": 0}]);
    let none = json!([{"line": 1, "q": 0}, {"line": 2, "q": 0}]);
    let shared = json!([{"line": 1, "a_ref": "", "b_ref": "", "q": 0}, {"line": 2, "a_ref": "", "b_ref": "", "q": 0}]);
    let rows = |v: Value| v.as_array().unwrap().clone();
    vec![vec![], rows(both.clone())[..1].to_vec(), rows(both), rows(b_only), rows(none), rows(shared)]
}

/// Every array a side can hold with lines 1 to `lines`. Each line is empty, holds an
/// agreed row (moved or not, edited or not, also twice), or a new row with or
/// without the side's own ref.
fn side_arrays(agreed: &Rows, side: &str, lines: i64) -> Vec<Rows> {
    let mut templates: Vec<Value> = Vec::new();
    for row in agreed {
        for q in [0, 1] {
            let mut row = row.clone();
            if q == 1 {
                row["q"] = json!(format!("edited in {side}"));
            }
            templates.push(row);
        }
    }
    templates.push(json!({"q": "new"}));
    templates.push(json!({(format!("{side}_ref")): "new", "q": format!("new in {side}")}));

    let mut arrays: Vec<Rows> = vec![vec![]];
    for line in 1..=lines {
        for rows in arrays.clone() {
            for template in &templates {
                let mut row = template.clone();
                row["line"] = json!(line);
                let mut rows = rows.clone();
                rows.push(row);
                arrays.push(rows);
            }
        }
    }
    arrays
}

/// Run `check(agreed, a, b)` for every combination, on all cores.
fn for_every_case(lines: i64, check: impl Fn(&Rows, &Rows, &Rows) + Sync) {
    for agreed in agreed_arrays() {
        let (all_a, all_b) = (side_arrays(&agreed, "a", lines), side_arrays(&agreed, "b", lines));
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        std::thread::scope(|scope| {
            for part in all_a.chunks(all_a.len().div_ceil(threads)) {
                let (agreed, all_b, check) = (&agreed, &all_b, &check);
                scope.spawn(move || {
                    for a in part {
                        for b in all_b {
                            check(agreed, a, b);
                        }
                    }
                });
            }
        });
    }
}

#[test]
fn a_merge_keeps_every_row_or_conflicts() {
    for_every_case(3, |agreed, a, b| {
        let Some(out) = three_way(OnBothChanged::Escalate, agreed, a, b) else { return };
        let case = || format!("agreed {}\na {}\nb {}\nout {}", json!(agreed), json!(a), json!(b), json!(out));
        assert!(same_rows(&out, &expected(agreed, a, b)), "rows lost or invented\n{}", case());
        assert!(distinct(&out, "line"), "two rows with one identity\n{}", case());
    });
}

#[test]
fn a_change_on_one_side_is_taken_whole() {
    for agreed in agreed_arrays() {
        for side in ["a", "b"] {
            for rows in side_arrays(&agreed, side, 3) {
                let (a, b) = if side == "a" { (&rows, &agreed) } else { (&agreed, &rows) };
                let out = three_way(OnBothChanged::Escalate, &agreed, a, b);
                let own_ref = format!("{side}_ref");
                if distinct(&rows, &own_ref) || !distinct(&agreed, &own_ref) {
                    let out = out.unwrap_or_else(|| panic!("conflict\nagreed {agreed:?}\n{side} {rows:?}"));
                    assert!(same_rows(&out, &rows), "agreed {agreed:?}\n{side} {rows:?}\nout {out:?}");
                }
            }
        }
    }
}

/// Whether a side added `row`: its ref is not an agreed one, and no agreed row
/// is on its line unless the side holds that row elsewhere, by its ref.
fn is_added(row: &Value, agreed: &Rows, side: &Rows, own_ref: &str) -> bool {
    let known = |r: &Value| r.get(own_ref).is_some() && agreed.iter().filter(|e| e.get(own_ref) == r.get(own_ref)).count() == 1;
    let on_line = agreed.iter().find(|e| e["line"] == row["line"]);
    !known(row) && on_line.is_none_or(|e| known(e) && side.iter().any(|r| r.get(own_ref) == e.get(own_ref)))
}

/// `on_both_changed` decides only rows that both sides changed: where
/// `Escalate` finds none, every other strategy gives the same rows. A row that
/// the owner added always stays, and `Union` keeps those of both sides.
#[test]
fn strategies_differ_only_where_escalate_conflicts() {
    // B's anchor is its own ref, or the line when B has no row IDs.
    for b_ref in ["b_ref", "line"] {
        strategies_agree_with_escalate(b_ref);
    }
}

fn strategies_agree_with_escalate(b_ref: &str) {
    let three_way = |on_both_changed, agreed: &Rows, a: &Rows, b: &Rows| {
        let mut policy = policy(on_both_changed);
        policy.b_anchor = b_ref.into();
        merge(&policy, agreed, [agreed, agreed], [a, b], &ctx())
    };
    for_every_case(2, |agreed, a, b| {
        let escalate = three_way(OnBothChanged::Escalate, agreed, a, b);
        for strategy in [OnBothChanged::OwnedByA, OnBothChanged::OwnedByB, OnBothChanged::Union] {
            let out = three_way(strategy, agreed, a, b);
            if escalate.is_some() {
                assert_eq!(out, escalate, "{strategy:?}\nagreed {agreed:?}\na {a:?}\nb {b:?}");
            } else if let Some(out) = out {
                let owners = match strategy {
                    OnBothChanged::OwnedByA => vec![(a, "a_ref")],
                    OnBothChanged::OwnedByB => vec![(b, b_ref)],
                    _ => vec![(a, "a_ref"), (b, b_ref)],
                };
                for (side, own_ref) in owners {
                    for row in side.iter().filter(|r| is_added(r, agreed, side, own_ref)) {
                        assert!(out.contains(row), "{strategy:?} lost {row}\nagreed {agreed:?}\na {a:?}\nb {b:?}\nout {out:?}");
                    }
                }
                assert!(distinct(&out, "line"), "{strategy:?}\nagreed {agreed:?}\na {a:?}\nb {b:?}\nout {out:?}");
            }
        }
    });
}

#[test]
fn a_first_sync_keeps_every_row_or_conflicts() {
    let first_sync = MergeContext { first_sync: true, ..ctx() };
    // Rows both sides may already hold: the refs of `agreed` link them.
    for_every_case(2, |agreed, a, b| {
        let Some(out) = merge(&policy(OnBothChanged::Escalate), a, [a, a], [a, b], &first_sync) else { return };
        let case = || format!("rows {}\na {}\nb {}\nout {}", json!(agreed), json!(a), json!(b), json!(out));
        assert!(distinct(&out, "line"), "two rows with one identity\n{}", case());
        let holds = |out: &Value, row: &Value| row.as_object().unwrap().iter().all(|(k, v)| out.get(k) == Some(v));
        for row in b {
            assert!(out.iter().any(|o| holds(o, row)), "row of B lost: {row}\n{}", case());
        }
        for row in a {
            let matched = b.iter().any(|r| r["line"] == row["line"] || (r.get("b_ref").is_some() && r.get("b_ref") == row.get("b_ref")));
            assert!(matched || out.contains(row), "row of A lost: {row}\n{}", case());
        }
    });
}

/// An agreed array, two sides, and a later edit of each side.
fn history() -> impl Strategy<Value = (Rows, [Rows; 4])> {
    (0..agreed_arrays().len()).prop_flat_map(|i| {
        let agreed = agreed_arrays().swap_remove(i);
        let side = |s: &str| proptest::sample::select(side_arrays(&agreed, s, 3));
        (Just(agreed.clone()), [side("a"), side("b"), side("a"), side("b")])
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4_000))]

    /// A push failed, so a side's base is not `agreed`: its later edits are
    /// rebased, and still no row is lost.
    #[test]
    fn a_side_with_its_own_base_keeps_every_row_or_conflicts((agreed, [a, b, a2, b2]) in history()) {
        let sides = [&a2, &b2];
        if let Some(out) = merge(&policy(OnBothChanged::Escalate), &agreed, [&a, &b], sides, &ctx()) {
            let rebased_a = if a == a2 { agreed.clone() } else { expected(&a, &a2, &agreed) };
            let rebased_b = if b == b2 { agreed.clone() } else { expected(&b, &agreed, &b2) };
            let want = expected(&agreed, &rebased_a, &rebased_b);
            prop_assert!(same_rows(&out, &want), "out {:?}\nwant {:?}", out, want);
            prop_assert!(distinct(&out, "line"), "two rows with one identity: {:?}", out);
        }
    }

    /// Rows nested in a row that both sides changed merge like a top-level array.
    #[test]
    fn nested_rows_merge_like_top_level_rows((agreed, [a, b, _, _]) in history()) {
        prop_assume!(a != agreed && b != agreed && a != b);
        let mut outer = SetByKey::new(vec!["gid".into()], "a_gid", "b_gid");
        outer.on_both_changed = OnBothChanged::Union;
        outer.nested.insert("lines".into(), policy(OnBothChanged::Escalate));
        let group = |rows: &Rows| vec![json!({"gid": "g", "lines": rows})];
        let (g, ga, gb) = (group(&agreed), group(&a), group(&b));
        let nested = merge(&outer, &g, [&g, &g], [&ga, &gb], &ctx());
        let flat = three_way(OnBothChanged::Escalate, &agreed, &a, &b);
        prop_assert_eq!(nested, flat.map(|rows| group(&rows)));
    }
}
