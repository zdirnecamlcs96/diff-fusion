//! Three-way diff against a stored ancestor.
//!
//! Given `(ancestor, a, b)` this produces a [`Changelog`] where every entry
//! records *which side changed* — the provenance signal that makes policy
//! resolution possible. Without it, reconciliation reduces to time-based
//! tie-breaking, which fails at scale (clock skew, batch windows).
//!
//! # Semantics
//!
//! For each path the diff reports, relative to the ancestor:
//!
//! | A changed? | B changed? | [`ChangeSource`] |
//! | ---------- | ---------- | ---------------- |
//! | yes        | no         | [`A`][ChangeSource::A] |
//! | no         | yes        | [`B`][ChangeSource::B] |
//! | yes        | yes        | [`Both`][ChangeSource::Both] |
//!
//! "Both" does **not** mean conflict — it means both sides moved from the
//! ancestor. The resolver decides whether the two values agree or conflict.
//!
//! # Changes that fold into an enclosing field
//!
//! A change is reported at a field only when `agreed` holds an object at
//! every field that encloses it and the other side reports no change at any of
//! those fields. Otherwise the changes fold into one entry at the shallowest
//! enclosing field that breaks this rule, with the whole value of each side
//! that changed anything at or inside it. Resolved apart, the inner change
//! could rebuild an object that the other side replaced, with only that
//! field (`spec/tla/Ownership.tla`).
//!
//! A change at the empty path folds nothing. The empty path is the whole
//! document. A top-level key that is the empty string gets the same path,
//! because `compare_json` drops that segment; the rule does not hold for
//! fields under such a key.
//!
//! # Per-side bases
//!
//! [`three_way_diff_split`] takes a separate base per side: the last value
//! of that side already reflected in `agreed`. A side changed a path when
//! its value differs from **its own base**, not from `agreed`. This is what
//! lets a retry after a partial push failure merge each change exactly
//! once. [`three_way_diff`] is the special case where all three are equal.
//!
//! # Implementation
//!
//! Composes two two-way diffs (base_a→a, base_b→b) via
//! [`crate::domain::compare::compare_json`]. No rewrite of the leaf comparison logic.

use crate::domain::compare::compare_json;
use crate::domain::json_path::{get_at_path, separators, unescape_segment_into};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// Which side originated the change at a given path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum ChangeSource {
    A,
    B,
    Both,
}

/// One per-field change record.
///
/// `new_from_a` is `None` when A did not touch this path; same for
/// `new_from_b`. When both are `Some`, resolvers may still decide the values
/// happen to agree.
///
/// `old_value` is the agreed value. `base_from_a` is A's base at this path
/// when A changed it **and** that base differs from `old_value` (a push to
/// A has not been confirmed yet); otherwise `None`. Same for `base_from_b`.
/// Use [`FieldChange::base_a`] / [`FieldChange::base_b`] to read a side's
/// base with the fallback applied.
///
/// Domain serde collapses `Some(Value::Null)` and `None` to the same wire
/// `null` — that distinction only survives at the host boundary, where
/// `drivers/wasm.rs`'s `WireFieldChange` re-encodes it as absent-key
/// (unchanged) vs. present-key (changed, possibly to `null`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct FieldChange {
    pub path: String,
    pub old_value: Value,
    pub new_from_a: Option<Value>,
    pub new_from_b: Option<Value>,
    pub source: ChangeSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_from_a: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_from_b: Option<Value>,
}

impl FieldChange {
    /// A's base at this path: `base_from_a`, else the agreed value.
    pub fn base_a(&self) -> &Value {
        self.base_from_a.as_ref().unwrap_or(&self.old_value)
    }

    /// B's base at this path: `base_from_b`, else the agreed value.
    pub fn base_b(&self) -> &Value {
        self.base_from_b.as_ref().unwrap_or(&self.old_value)
    }

    /// True when either side's base differs from the agreed value.
    pub fn has_diverged_base(&self) -> bool {
        self.base_from_a.is_some() || self.base_from_b.is_some()
    }
}

/// Output of a three-way diff.
///
/// Changes are sorted by path for deterministic ordering — useful for
/// snapshot tests and stable log output.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct Changelog {
    pub changes: Vec<FieldChange>,
}

impl Changelog {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}

/// Compute a three-way diff.
///
/// Returns an empty [`Changelog`] when neither side has moved from the
/// ancestor — the orchestrator can skip the rest of the cycle in that case.
pub fn three_way_diff(ancestor: &Value, a: &Value, b: &Value) -> Changelog {
    three_way_diff_split(ancestor, ancestor, a, ancestor, b)
}

/// Three-way diff with a separate base per side.
///
/// A change is reported at each path that `compare_json` lists for `base_a`
/// to `a` or for `base_b` to `b`, unless it folds into an enclosing field
/// (module docs). `old_value` is `agreed` at the reported path.
pub fn three_way_diff_split(
    agreed: &Value,
    base_a: &Value,
    a: &Value,
    base_b: &Value,
    b: &Value,
) -> Changelog {
    let a_diffs: Diffs = compare_json(base_a, a).into_iter().collect();
    let b_diffs: Diffs = compare_json(base_b, b).into_iter().collect();

    // Sorted union of touched paths — deterministic iteration.
    let mut touched: BTreeMap<&str, (bool, bool)> = BTreeMap::new();
    for path in a_diffs.keys() {
        let at = fold_point(path, agreed, base_b, b, &b_diffs).unwrap_or(path);
        touched.entry(at).or_default().0 = true;
    }
    for path in b_diffs.keys() {
        let at = fold_point(path, agreed, base_a, a, &a_diffs).unwrap_or(path);
        touched.entry(at).or_default().1 = true;
    }

    let mut changes = Vec::with_capacity(touched.len());
    for (path, (in_a, in_b)) in touched {
        let entry = |diffs: &Diffs, base: &Value, now: &Value| {
            diffs
                .get(path)
                .cloned()
                .unwrap_or_else(|| (get_at_path(base, path), get_at_path(now, path)))
        };
        let a_entry = in_a.then(|| entry(&a_diffs, base_a, a));
        let b_entry = in_b.then(|| entry(&b_diffs, base_b, b));

        let old_value = get_at_path(agreed, path);
        // A side's base is recorded only where it differs from agreed.
        let diverged = |entry: Option<&(Value, Value)>| {
            entry
                .map(|(base, _)| base)
                .filter(|base| !same_value(base, &old_value))
                .cloned()
        };
        let base_from_a = diverged(a_entry.as_ref());
        let base_from_b = diverged(b_entry.as_ref());

        let new_from_a = a_entry.map(|(_, new)| new);
        let new_from_b = b_entry.map(|(_, new)| new);

        let source = match (new_from_a.is_some(), new_from_b.is_some()) {
            (true, false) => ChangeSource::A,
            (false, true) => ChangeSource::B,
            (true, true) => ChangeSource::Both,
            (false, false) => unreachable!("path must appear in at least one side"),
        };

        changes.push(FieldChange {
            path: path.to_string(),
            old_value,
            new_from_a,
            new_from_b,
            source,
            base_from_a,
            base_from_b,
        });
    }

    Changelog { changes }
}

type Diffs = HashMap<String, (Value, Value)>;

fn fold_point<'p>(
    path: &'p str,
    agreed: &Value,
    other_base: &Value,
    other_now: &Value,
    other_diffs: &Diffs,
) -> Option<&'p str> {
    let mut agreed = agreed;
    let mut other = (!other_diffs.is_empty()).then_some((other_base, other_now));
    let mut start = 0;
    let mut unescaped = String::new();
    for end in separators(path) {
        let prefix = &path[..end];
        let raw = &path[start..end];
        start = end + 1;
        let segment = if raw.contains('\\') {
            unescape_segment_into(raw, &mut unescaped);
            unescaped.as_str()
        } else {
            raw
        };
        agreed = match agreed.get(segment) {
            Some(value) if value.is_object() => value,
            _ => return Some(prefix),
        };
        if let Some((base, now)) = other {
            other = match (base.get(segment), now.get(segment)) {
                (Some(base), Some(now)) if base.is_object() && now.is_object() => Some((base, now)),
                _ if other_diffs.contains_key(prefix) => return Some(prefix),
                _ => None,
            };
        }
    }
    None
}

/// Equality as `compare_json` sees it (exact numbers, `5` = `5.0`).
fn same_value(x: &Value, y: &Value) -> bool {
    compare_json(x, y).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    #[test]
    fn identical_inputs_produce_empty_changelog() {
        let v = json!({"price": 10, "qty": 5});
        let log = three_way_diff(&v, &v, &v);
        assert!(log.is_empty());
    }

    #[test]
    fn only_a_changed_source_is_a() {
        let anc = json!({"price": 10});
        let a = json!({"price": 12});
        let b = json!({"price": 10});

        let log = three_way_diff(&anc, &a, &b);

        assert_eq!(log.changes.len(), 1);
        let c = &log.changes[0];
        assert_eq!(c.path, "price");
        assert_eq!(c.source, ChangeSource::A);
        assert_eq!(c.new_from_a, Some(json!(12)));
        assert_eq!(c.new_from_b, None);
        assert_eq!(c.old_value, json!(10));
    }

    #[test]
    fn only_b_changed_source_is_b() {
        let anc = json!({"price": 10});
        let a = json!({"price": 10});
        let b = json!({"price": 15});

        let log = three_way_diff(&anc, &a, &b);

        assert_eq!(log.changes.len(), 1);
        let c = &log.changes[0];
        assert_eq!(c.source, ChangeSource::B);
        assert_eq!(c.new_from_a, None);
        assert_eq!(c.new_from_b, Some(json!(15)));
    }

    #[test]
    fn both_changed_source_is_both_even_when_values_agree() {
        // Both sides bumped price to the same value. This is not a conflict,
        // but it IS 'source=Both' — the resolver gets to decide.
        let anc = json!({"price": 10});
        let a = json!({"price": 12});
        let b = json!({"price": 12});

        let log = three_way_diff(&anc, &a, &b);

        assert_eq!(log.changes.len(), 1);
        assert_eq!(log.changes[0].source, ChangeSource::Both);
    }

    #[test]
    fn both_changed_to_different_values() {
        let anc = json!({"price": 10});
        let a = json!({"price": 12});
        let b = json!({"price": 15});

        let log = three_way_diff(&anc, &a, &b);

        assert_eq!(log.changes.len(), 1);
        let c = &log.changes[0];
        assert_eq!(c.source, ChangeSource::Both);
        assert_eq!(c.new_from_a, Some(json!(12)));
        assert_eq!(c.new_from_b, Some(json!(15)));
    }

    #[test]
    fn independent_fields_from_each_side() {
        let anc = json!({"price": 10, "qty": 5, "name": "widget"});
        let a = json!({"price": 12, "qty": 5, "name": "widget"}); // A bumped price
        let b = json!({"price": 10, "qty": 7, "name": "widget"}); // B bumped qty

        let log = three_way_diff(&anc, &a, &b);

        assert_eq!(log.changes.len(), 2);
        let by_path: HashMap<_, _> = log.changes.iter().map(|c| (c.path.as_str(), c)).collect();
        assert_eq!(by_path["price"].source, ChangeSource::A);
        assert_eq!(by_path["qty"].source, ChangeSource::B);
    }

    #[test]
    fn changes_sorted_by_path() {
        let anc = json!({"a": 1, "b": 2, "c": 3});
        let a = json!({"a": 10, "b": 20, "c": 30});
        let b = json!({"a": 1, "b": 2, "c": 3});

        let log = three_way_diff(&anc, &a, &b);

        let paths: Vec<_> = log.changes.iter().map(|c| c.path.clone()).collect();
        assert_eq!(paths, vec!["a", "b", "c"]);
    }

    #[test]
    fn nested_paths_are_dotted() {
        let anc = json!({"pricing": {"amount": 10}});
        let a = json!({"pricing": {"amount": 12}});
        let b = json!({"pricing": {"amount": 10}});

        let log = three_way_diff(&anc, &a, &b);

        assert_eq!(log.changes[0].path, "pricing.amount");
    }

    fn change(path: &str, old: Value, a: Option<Value>, b: Option<Value>) -> FieldChange {
        let source = match (&a, &b) {
            (Some(_), Some(_)) => ChangeSource::Both,
            (Some(_), None) => ChangeSource::A,
            _ => ChangeSource::B,
        };
        FieldChange {
            path: path.into(),
            old_value: old,
            new_from_a: a,
            new_from_b: b,
            source,
            base_from_a: None,
            base_from_b: None,
        }
    }

    #[test]
    fn replaced_object_and_inner_edit_are_one_change_at_the_object() {
        let anc = json!({"supplier": {"name": "Acme", "tax": "7"}});
        let replaced = json!({"supplier": null});
        let edited = json!({"supplier": {"name": "Other", "tax": "7"}});
        let old = anc["supplier"].clone();
        let new = edited["supplier"].clone();

        assert_eq!(
            three_way_diff(&anc, &replaced, &edited).changes,
            vec![change("supplier", old.clone(), Some(Value::Null), Some(new.clone()))]
        );
        assert_eq!(
            three_way_diff(&anc, &edited, &replaced).changes,
            vec![change("supplier", old, Some(new), Some(Value::Null))]
        );
    }

    #[test]
    fn a_path_inside_a_field_the_agreed_document_lacks_is_one_change_at_that_field() {
        let held = json!({"s": {"n": 1}});
        let edited = json!({"s": {"n": 2}});

        let log = three_way_diff_split(&Value::Null, &held, &edited, &held, &held);

        assert_eq!(log.changes.len(), 1);
        let c = &log.changes[0];
        assert_eq!(c.path, "s");
        assert_eq!(c.source, ChangeSource::A);
        assert_eq!(c.old_value, Value::Null);
        assert_eq!(c.new_from_a, Some(json!({"n": 2})));
        assert_eq!(c.base_from_a, Some(json!({"n": 1})));
    }

    #[test]
    fn folds_at_the_shallowest_replaced_path_and_keeps_siblings() {
        let anc = json!({"a": {"b": {"c": {"d": 1}}, "x": 1}});
        let a = json!({"a": {"b": null, "x": 1}});
        let b = json!({"a": {"b": {"c": {"d": 2}}, "x": 2}});

        assert_eq!(
            three_way_diff(&anc, &a, &b).changes,
            vec![
                change("a.b", json!({"c": {"d": 1}}), Some(Value::Null), Some(json!({"c": {"d": 2}}))),
                change("a.x", json!(1), None, Some(json!(2))),
            ]
        );
    }

    #[test]
    fn folds_under_dotted_and_empty_keys() {
        let anc = json!({"v1.0": {"": {"k": 1}}});
        let a = json!({"v1.0": {"": null}});
        let b = json!({"v1.0": {"": {"k": 2}}});

        assert_eq!(
            three_way_diff(&anc, &a, &b).changes,
            vec![change(r"v1\.0.", json!({"k": 1}), Some(Value::Null), Some(json!({"k": 2})))]
        );
    }

    #[test]
    fn both_sides_replacing_an_object_is_one_change() {
        let anc = json!({"s": {"n": 1}});

        assert_eq!(
            three_way_diff(&anc, &json!({"s": null}), &json!({"s": "none"})).changes,
            vec![change("s", json!({"n": 1}), Some(Value::Null), Some(json!("none")))]
        );
    }

    #[test]
    fn folded_change_takes_each_base_at_the_object() {
        let anc = json!({"m": {"k": 1}});
        let log = three_way_diff_split(
            &anc,
            &anc,
            &json!({"m": null}),
            &json!({"m": {"k": 2}}),
            &json!({"m": {"k": 1}}),
        );

        let mut expected = change("m", json!({"k": 1}), Some(Value::Null), Some(json!({"k": 1})));
        expected.base_from_b = Some(json!({"k": 2}));
        assert_eq!(log.changes, vec![expected]);
    }

    #[test]
    fn edit_inside_a_non_object_agreed_value_is_reported_at_it() {
        let anc = json!({"m": null});
        let log = three_way_diff_split(
            &anc,
            &anc,
            &anc,
            &json!({"m": {"j": 5, "k": 1}}),
            &json!({"m": {"j": 5, "k": null}}),
        );

        let mut expected = change("m", Value::Null, None, Some(json!({"j": 5, "k": null})));
        expected.base_from_b = Some(json!({"j": 5, "k": 1}));
        assert_eq!(log.changes, vec![expected]);
    }

    // --- Property tests ---------------------------------------------------

    proptest! {
        /// If no side moved from the ancestor, the changelog is empty.
        #[test]
        fn no_change_is_no_entries(seed in prop::num::i64::ANY) {
            let v = json!({"n": seed});
            let log = three_way_diff(&v, &v, &v);
            prop_assert!(log.is_empty());
        }

        /// When only A moves, no entry is ever 'source=Both'.
        #[test]
        fn a_only_never_produces_both(a_val in prop::num::i64::ANY, anc_val in prop::num::i64::ANY) {
            prop_assume!(a_val != anc_val);
            let anc = json!({"n": anc_val});
            let a = json!({"n": a_val});
            let b = anc.clone();

            let log = three_way_diff(&anc, &a, &b);
            for change in &log.changes {
                prop_assert_ne!(change.source, ChangeSource::Both);
                prop_assert_eq!(change.source, ChangeSource::A);
            }
        }

        /// When only B moves, no entry is ever 'source=A' or 'source=Both'.
        #[test]
        fn b_only_never_produces_a_or_both(b_val in prop::num::i64::ANY, anc_val in prop::num::i64::ANY) {
            prop_assume!(b_val != anc_val);
            let anc = json!({"n": anc_val});
            let a = anc.clone();
            let b = json!({"n": b_val});

            let log = three_way_diff(&anc, &a, &b);
            for change in &log.changes {
                prop_assert_eq!(change.source, ChangeSource::B);
            }
        }

        /// Symmetry: swapping A and B inverts every change's source
        /// (A ↔ B, Both unchanged) without adding or dropping entries.
        #[test]
        fn swapping_a_b_inverts_source(
            anc_val in prop::num::i64::ANY,
            a_val in prop::num::i64::ANY,
            b_val in prop::num::i64::ANY,
        ) {
            let anc = json!({"n": anc_val});
            let a = json!({"n": a_val});
            let b = json!({"n": b_val});

            let forward = three_way_diff(&anc, &a, &b);
            let swapped = three_way_diff(&anc, &b, &a);

            prop_assert_eq!(forward.changes.len(), swapped.changes.len());
            for (f, s) in forward.changes.iter().zip(swapped.changes.iter()) {
                prop_assert_eq!(&f.path, &s.path);
                let expected = match f.source {
                    ChangeSource::A => ChangeSource::B,
                    ChangeSource::B => ChangeSource::A,
                    ChangeSource::Both => ChangeSource::Both,
                };
                prop_assert_eq!(s.source, expected);
            }
        }
    }


    // --- Split diff (per-side bases) ---------------------------

    #[test]
    fn split_side_unchanged_against_its_own_base_is_not_a_change() {
        // B's push failed: B still holds 13, its base is 13, agreed is 15.
        // B did not change, so there is nothing to merge.
        let agreed = json!({"q": 15});
        let log = three_way_diff_split(&agreed, &agreed, &agreed, &json!({"q": 13}), &json!({"q": 13}));
        assert!(log.is_empty());
    }

    #[test]
    fn split_records_the_side_base_when_it_differs_from_agreed() {
        // A user edits B from 13 to 15 after the failed push.
        let agreed = json!({"q": 15});
        let log = three_way_diff_split(&agreed, &agreed, &agreed, &json!({"q": 13}), &json!({"q": 15}));
        assert_eq!(log.changes.len(), 1);
        let c = &log.changes[0];
        assert_eq!(c.source, ChangeSource::B);
        assert_eq!(c.old_value, json!(15));
        assert_eq!(c.new_from_b, Some(json!(15)));
        assert_eq!(c.base_from_b, Some(json!(13)));
        assert_eq!(c.base_from_a, None);
        assert_eq!(c.base_b(), &json!(13));
        assert_eq!(c.base_a(), &json!(15));
    }

    #[test]
    fn split_omits_base_when_it_equals_agreed() {
        let anc = json!({"q": 10});
        let log = three_way_diff_split(&anc, &anc, &json!({"q": 12}), &anc, &anc);
        assert_eq!(log.changes[0].base_from_a, None);
    }

    proptest! {
        /// three_way_diff(anc, a, b) == three_way_diff_split(anc, anc, a, anc, b).
        #[test]
        fn classic_diff_is_split_with_equal_bases(
            anc_val in prop::num::i64::ANY,
            a_val in prop::num::i64::ANY,
            b_val in prop::num::i64::ANY,
        ) {
            let anc = json!({"n": anc_val, "m": {"k": anc_val}});
            let a = json!({"n": a_val, "m": {"k": anc_val}});
            let b = json!({"n": anc_val, "m": {"k": b_val}});
            prop_assert_eq!(three_way_diff(&anc, &a, &b), three_way_diff_split(&anc, &anc, &a, &anc, &b));
        }
    }
}
