//! Tier 3 — structural merges for collections.
//!
//! Flat per-field policies cannot express "this line item exists in A but
//! not B — was it added in A or deleted in B?". That's a structural
//! question about set identity, not a value-level one. [`SetByKey`] answers
//! it by declaring the composite business identity **and** the stable
//! per-side anchor fields that carry each system's local row ID.
//!
//! # Why anchors are required
//!
//! Every real integration involves one system that hands out immutable
//! local IDs (e.g. NetSuite `internalId`) and lets users rename business
//! fields (SKU, UOM, line number). Without a stable anchor, a rename
//! shows up as "element removed and a new one added", which corrupts
//! three-way diffing. Anchor **field names** are therefore mandatory
//! configuration; anchor **values** on individual elements may be absent
//! (e.g. a row A just created that hasn't roundtripped to B yet), in
//! which case matching falls through to the composite identity.
//!
//! # Nested line items
//!
//! Matched elements whose `on_both_changed = Union` get a shallow
//! field-by-field merge against the agreed row by default. For any field
//! named in `nested`, a sub-`SetByKey` recursively merges that field as its
//! own keyed array, preserving per-line detail (e.g.
//! `deliveryFullfillment[*].items[]` inside a matched fulfillment).

use super::{MergeContext, MergeOutcome, MergePolicy};
use crate::domain::compare::json_equal;
use crate::domain::diff::FieldChange;
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum OnAdded {
    Include,
    Exclude,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum OnRemoved {
    Remove,
    /// Remove only if the other side did not modify the same element.
    /// Modified-and-removed surfaces as a conflict.
    EscalateIfChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum OnBothChanged {
    Escalate,
    /// A owns the row: A's row wins, whole.
    OwnedByA,
    /// B owns the row: B's row wins, whole.
    OwnedByB,
    /// Combine the two elements' fields against the agreed row's. The
    /// `field_owner` wins a field that both changed.
    Union,
}

/// The side that owns a field of a combined row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum FieldOwner {
    A,
    B,
}

/// Whether `Union` may combine two different rows that both sides added with
/// one identity. Only the meaning of the identity tells: with a business key
/// (`sku`) they are one row, with a position (`line`) they are two. Rows that
/// share an anchor value, or that differ only in their anchors, are one row in
/// any case. Not used when a side owns the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum OnBothAdded {
    Escalate,
    /// They are one row: combine them.
    Merge,
}

/// Merge arrays of objects by a composite identity, with per-side stable
/// anchors and per-side added/removed resolution strategies.
#[derive(Debug, Clone)]
pub struct SetByKey {
    /// Ordered list of business fields forming the cross-system identity
    /// (e.g. `["sku", "uom"]`). Used when anchor rehoming doesn't match.
    pub identity: Vec<String>,
    /// Stable A-side row identifier (e.g. internal `_id` / UUID). A-side
    /// rows are rehomed to their ancestor row via this anchor *before*
    /// composite-identity matching, so if A renames an identity field the
    /// row still matches its former self.
    pub a_anchor: String,
    /// Same as `a_anchor` but for B-side rows.
    pub b_anchor: String,
    pub on_added_in_a: OnAdded,
    pub on_added_in_b: OnAdded,
    pub on_removed_in_a: OnRemoved,
    pub on_removed_in_b: OnRemoved,
    pub on_both_changed: OnBothChanged,
    pub on_both_added: OnBothAdded,
    /// Only used when `on_both_changed == Union`: the side whose value wins
    /// a field that both changed.
    pub field_owner: FieldOwner,
    /// Per-field nested policies. When a matched pair is unioned, any
    /// field name present here is recursively merged as its own keyed
    /// array rather than merged as one value.
    pub nested: HashMap<String, SetByKey>,
}

impl SetByKey {
    /// Check that this policy's anchor / identity fields are declared at
    /// the right places in a CIF array-element schema. `element_schema`
    /// is the `element` object from a CIF schema's array field — e.g.
    /// `schema.cif_schema.items.element`. Returns the list of validation
    /// errors (empty Vec if all good).
    ///
    /// Verifies:
    /// * `a_anchor` is declared with `anchor: "a"`.
    /// * `b_anchor` is declared with `anchor: "b"`.
    /// * every `identity` field exists on the element.
    /// * any `nested` policy's declared path exists on the element with
    ///   `type: array` and recurses into the nested element schema.
    pub fn validate_against_element_schema(
        &self,
        element_schema: &serde_json::Value,
    ) -> Vec<String> {
        let mut errors = Vec::new();
        let obj = match element_schema.as_object() {
            Some(o) => o,
            None => {
                errors.push("element schema must be an object".into());
                return errors;
            }
        };

        let check_anchor = |label: &str, field: &str, expected: &str, errors: &mut Vec<String>| {
            let role = obj
                .get(field)
                .and_then(|f| f.get("anchor"))
                .and_then(serde_json::Value::as_str);
            match role {
                Some(r) if r == expected => {}
                Some(other) => errors.push(format!(
                    "{label} '{field}' is declared with anchor='{other}', expected '{expected}'"
                )),
                None => errors.push(format!(
                    "{label} '{field}' is not declared as an anchor field in the element schema"
                )),
            }
        };
        check_anchor("a_anchor", &self.a_anchor, "a", &mut errors);
        check_anchor("b_anchor", &self.b_anchor, "b", &mut errors);

        for id_field in &self.identity {
            if !obj.contains_key(id_field) {
                errors.push(format!(
                    "identity field '{id_field}' not declared in element schema"
                ));
            }
        }

        for (nested_field, nested_policy) in &self.nested {
            let Some(f) = obj.get(nested_field) else {
                errors.push(format!(
                    "nested field '{nested_field}' not declared in element schema"
                ));
                continue;
            };
            let ty = f.get("type").and_then(serde_json::Value::as_str);
            if ty != Some("array") {
                errors.push(format!(
                    "nested field '{nested_field}' must be declared as type='array' \
                     in the element schema (got {ty:?})"
                ));
                continue;
            }
            let Some(inner) = f.get("element") else {
                errors.push(format!(
                    "nested field '{nested_field}' has no 'element' schema declared"
                ));
                continue;
            };
            for e in nested_policy.validate_against_element_schema(inner) {
                errors.push(format!("nested.{nested_field}: {e}"));
            }
        }

        errors
    }

    /// Minimal constructor — composite identity plus the two anchor field
    /// names. Defaults: include additions from either side, escalate when
    /// a side modified an element the other side removed, escalate when
    /// both modified the same element or added it with different content.
    pub fn new(
        identity: Vec<String>,
        a_anchor: impl Into<String>,
        b_anchor: impl Into<String>,
    ) -> Self {
        Self {
            identity,
            a_anchor: a_anchor.into(),
            b_anchor: b_anchor.into(),
            on_added_in_a: OnAdded::Include,
            on_added_in_b: OnAdded::Include,
            on_removed_in_a: OnRemoved::EscalateIfChanged,
            on_removed_in_b: OnRemoved::EscalateIfChanged,
            on_both_changed: OnBothChanged::Escalate,
            on_both_added: OnBothAdded::Escalate,
            field_owner: FieldOwner::A,
            nested: HashMap::new(),
        }
    }
}

impl MergePolicy for SetByKey {
    fn name(&self) -> &'static str {
        "set_by_key"
    }

    fn validate_against_schema(&self, field_schema: &Value) -> Vec<String> {
        // An empty / missing field schema means "no declared element
        // shape" — can't verify anchors. That's a gap worth surfacing so
        // the user either declares the schema or accepts the risk.
        if field_schema.is_null() {
            return vec![
                "no CIF schema declared for this field; cannot verify anchor wiring".into(),
            ];
        }
        let ty = field_schema.get("type").and_then(Value::as_str);
        if ty != Some("array") {
            return vec![format!(
                "field declared as type={ty:?}, but set_by_key requires type='array'"
            )];
        }
        match field_schema.get("element") {
            Some(elem) => self.validate_against_element_schema(elem),
            None => vec![
                "array field has no 'element' schema; declare one to verify anchor wiring".into(),
            ],
        }
    }

    fn first_sync_aware(&self) -> bool {
        true
    }

    fn merge(&self, change: &FieldChange, ctx: &MergeContext) -> MergeOutcome {
        if ctx.first_sync {
            return self.first_sync(change).map_or_else(|conflict| conflict, MergeOutcome::Resolved);
        }
        let absent = change.old_value.is_null();
        let anc = match rows_or_none(&change.old_value, "ancestor") {
            Ok(arr) => arr.unwrap_or_default(),
            Err(o) => return o,
        };
        // With no array in agreed or in its base, a side's `null` is not a removal.
        let held_none = |base: &Option<Value>| absent || base.as_ref().is_some_and(Value::is_null);
        let new_a = change.new_from_a.as_ref().filter(|v| !(v.is_null() && held_none(&change.base_from_a)));
        let new_b = change.new_from_b.as_ref().filter(|v| !(v.is_null() && held_none(&change.base_from_b)));
        // No side changed the rows: no agreed row is read again.
        if new_a.is_none() && new_b.is_none() {
            return MergeOutcome::Resolved(change.old_value.clone());
        }
        let a = match side_array(new_a, anc, "a") {
            Ok(arr) => arr,
            Err(o) => return o,
        };
        let b = match side_array(new_b, anc, "b") {
            Ok(arr) => arr,
            Err(o) => return o,
        };
        for (new, side) in [(new_a, a), (new_b, b)] {
            if new.is_some() && let Err(o) = self.check_rows(side) {
                return o;
            }
        }
        // A side whose base differs from agreed is first
        // rebased onto agreed (its own keyed changes, applied to agreed).
        let rebase = |base: Option<&Value>, label: &str, side_is_a: bool, side: &[Value]| {
            let Some(base) = base else { return Ok(side.to_vec()) };
            let base = rows_or_none(base, label)?.unwrap_or_default();
            if side_is_a {
                self.merge_arrays(base, side, anc)
            } else {
                self.merge_arrays(base, anc, side)
            }
        };
        let a = match rebase(new_a.and(change.base_from_a.as_ref()), "base_a", true, a) {
            Ok(arr) => arr,
            Err(o) => return o,
        };
        let b = match rebase(new_b.and(change.base_from_b.as_ref()), "base_b", false, b) {
            Ok(arr) => arr,
            Err(o) => return o,
        };
        match self.merge_arrays(anc, &a, &b) {
            Ok(arr) => MergeOutcome::Resolved(Value::Array(arr)),
            Err(outcome) => outcome,
        }
    }
}

impl SetByKey {
    /// The first sync has no agreed rows: `old_value` only stands for a side
    /// that did not change.
    fn first_sync(&self, change: &FieldChange) -> Result<Value, MergeOutcome> {
        let a = rows_or_none(change.new_from_a.as_ref().unwrap_or(&change.old_value), "a")?;
        let b = rows_or_none(change.new_from_b.as_ref().unwrap_or(&change.old_value), "b")?;
        // No side holds the array: there is no array.
        if a.is_none() && b.is_none() {
            return Ok(Value::Null);
        }
        let (a, b) = (a.unwrap_or_default(), b.unwrap_or_default());
        self.check_rows(a)?;
        self.check_rows(b)?;
        let out = self.first_sync_rows(a, b)?;
        // A row that took B's identity can collide with a row only A holds.
        self.check_rows(&out)?;
        Ok(Value::Array(out))
    }

    /// A's rows, each with its B row's fields laid over it, then the rows
    /// only B holds.
    fn first_sync_rows(&self, a: &[Value], b: &[Value]) -> Result<Vec<Value>, MergeOutcome> {
        let idx_a = index_by(a, &self.identity)?;
        let a_by_b_anchor = build_anchor_index(a, &self.b_anchor, &self.identity);
        let mut matched: Vec<Option<&Value>> = vec![None; a.len()];
        let mut only_b = Vec::new();
        for row in b {
            let anchored = row
                .get(&self.b_anchor)
                .and_then(anchor_to_string)
                .and_then(|anchor| a_by_b_anchor.get(&anchor));
            let key = match anchored {
                Some(key) => key.clone(),
                None => composite_key(row, &self.identity)?,
            };
            match idx_a.get(&key) {
                Some(&i) => {
                    if matched[i].replace(row).is_some() {
                        return Err(duplicate_key(&key));
                    }
                }
                None => only_b.push(row),
            }
        }

        let mut out = Vec::new();
        for (row_a, row_b) in a.iter().zip(matched) {
            match row_b {
                Some(row_b) => out.push(self.overlay(row_a, row_b)?),
                None if self.on_added_in_a == OnAdded::Include => out.push(row_a.clone()),
                None => {}
            }
        }
        if self.on_added_in_b == OnAdded::Include {
            out.extend(only_b.into_iter().cloned());
        }
        Ok(out)
    }

    /// Every field of `a`, with each field `b` holds taken from `b`; nested
    /// arrays merge as a first sync of their own.
    fn overlay(&self, a: &Value, b: &Value) -> Result<Value, MergeOutcome> {
        let mut out = a.as_object().cloned().unwrap_or_default();
        out.extend(b.as_object().cloned().unwrap_or_default());
        for (field, sub_policy) in &self.nested {
            let in_a = rows_or_none(a.get(field).unwrap_or(&Value::Null), "a")?;
            let in_b = rows_or_none(b.get(field).unwrap_or(&Value::Null), "b")?;
            if in_a.is_none() && in_b.is_none() {
                continue;
            }
            let merged = sub_policy.first_sync_rows(in_a.unwrap_or_default(), in_b.unwrap_or_default())?;
            out.insert(field.clone(), Value::Array(merged));
        }
        Ok(Value::Object(out))
    }

    fn check_rows(&self, rows: &[Value]) -> Result<(), MergeOutcome> {
        let mut seen = HashSet::new();
        for row in rows {
            for field in &self.identity {
                if matches!(row.get(field), None | Some(Value::Null)) {
                    return Err(missing_identity(field));
                }
            }
            let key = composite_key(row, &self.identity)?;
            if let Some(key) = seen.replace(key) {
                return Err(duplicate_key(&key));
            }
            let mut nested: Vec<_> = self.nested.iter().collect();
            nested.sort_by_key(|(field, _)| *field);
            for (field, sub_policy) in nested {
                if let Some(inner) = row.get(field).and_then(Value::as_array) {
                    sub_policy.check_rows(inner)?;
                }
            }
        }
        Ok(())
    }

    /// Three-way merge three arrays by composite identity with anchor
    /// rehoming. Recursively invoked by `union_elements` for any nested
    /// array field declared in `self.nested`.
    fn merge_arrays(
        &self,
        anc: &[Value],
        a: &[Value],
        b: &[Value],
    ) -> Result<Vec<Value>, MergeOutcome> {
        // Both sides hold the same rows. Matching each side by its own anchor
        // could still pair them differently and report a conflict.
        if a.len() == b.len() && a.iter().zip(b).all(|(x, y)| json_equal(x, y)) {
            return Ok(a.to_vec());
        }
        let idx_anc = index_by(anc, &self.identity)?;

        let anc_by_a_anchor = build_anchor_index(anc, &self.a_anchor, &self.identity);
        let anc_by_b_anchor = build_anchor_index(anc, &self.b_anchor, &self.identity);

        let idx_a = index_with_anchor(a, &self.identity, &self.a_anchor, &anc_by_a_anchor)?;
        let idx_b = index_with_anchor(b, &self.identity, &self.b_anchor, &anc_by_b_anchor)?;

        let all_keys: BTreeSet<&String> = idx_anc
            .keys()
            .chain(idx_a.keys())
            .chain(idx_b.keys())
            .collect();

        let mut out = Vec::new();
        for key in all_keys {
            let in_anc = idx_anc.get(key).map(|&i| &anc[i]);
            let in_a = idx_a.get(key).map(|&i| &a[i]);
            let in_b = idx_b.get(key).map(|&i| &b[i]);

            match (in_anc, in_a, in_b) {
                // Identical on both sides — accept regardless of ancestor.
                (_, Some(elem_a), Some(elem_b)) if json_equal(elem_a, elem_b) => {
                    out.push(elem_a.clone());
                }
                // Changed only on A (B matches ancestor).
                (Some(ea), Some(elem_a), Some(elem_b)) if json_equal(ea, elem_b) => {
                    out.push(elem_a.clone());
                }
                // Changed only on B (A matches ancestor).
                (Some(ea), Some(elem_a), Some(elem_b)) if json_equal(ea, elem_a) => {
                    out.push(elem_b.clone());
                }
                (None, Some(elem_a), Some(elem_b))
                    if self.on_both_changed == OnBothChanged::Union
                        && self.on_both_added == OnBothAdded::Escalate
                        && !self.same_row(elem_a, elem_b) =>
                {
                    return Err(MergeOutcome::Conflict {
                        reason: format!("element '{key}' added divergently on both sides"),
                    });
                }
                // Changed on both, or added divergently on both.
                (in_anc, Some(elem_a), Some(elem_b)) => {
                    let conflict_msg = if in_anc.is_some() {
                        format!("element '{key}' changed on both sides")
                    } else {
                        format!("element '{key}' added divergently on both sides")
                    };
                    match self.on_both_changed {
                        OnBothChanged::OwnedByA => out.push(elem_a.clone()),
                        OnBothChanged::OwnedByB => out.push(elem_b.clone()),
                        OnBothChanged::Union => {
                            out.push(self.union_elements(in_anc, elem_a, elem_b)?);
                        }
                        OnBothChanged::Escalate => {
                            return Err(MergeOutcome::Conflict { reason: conflict_msg });
                        }
                    }
                }
                // Added on one side only.
                (None, Some(elem_a), None) => {
                    if self.on_added_in_a == OnAdded::Include {
                        out.push(elem_a.clone());
                    }
                }
                (None, None, Some(elem_b)) => {
                    if self.on_added_in_b == OnAdded::Include {
                        out.push(elem_b.clone());
                    }
                }
                // Removed in A — escalate if B touched it.
                (Some(ea), None, Some(elem_b)) => {
                    if !json_equal(ea, elem_b) && self.on_removed_in_a == OnRemoved::EscalateIfChanged {
                        return Err(MergeOutcome::Conflict {
                            reason: format!("element '{key}' removed in A but changed in B"),
                        });
                    }
                }
                // Removed in B — escalate if A touched it.
                (Some(ea), Some(elem_a), None) => {
                    if !json_equal(ea, elem_a) && self.on_removed_in_b == OnRemoved::EscalateIfChanged {
                        return Err(MergeOutcome::Conflict {
                            reason: format!("element '{key}' removed in B but changed in A"),
                        });
                    }
                }
                // Removed on both, or absent everywhere.
                (Some(_), None, None) => {}
                (None, None, None) => unreachable!("key not present anywhere"),
            }
        }

        // A row that one side renumbered can take the identity of another row.
        let mut seen = HashSet::new();
        for row in &out {
            if let Some(key) = seen.replace(composite_key(row, &self.identity)?) {
                return Err(duplicate_key(&key));
            }
        }

        // Preserve ancestor's order where possible.
        let identity = self.identity.clone();
        let anc_snapshot = anc.to_vec();
        out.sort_by_key(move |elem| {
            composite_key(elem, &identity)
                .ok()
                .and_then(|k| {
                    anc_snapshot
                        .iter()
                        .position(|a| composite_key(a, &identity).ok() == Some(k.clone()))
                })
                .unwrap_or(usize::MAX)
        });

        Ok(out)
    }

    /// Whether two rows with one identity are surely one row: they share an
    /// anchor value (a side holds the other side's ID, for example after a push
    /// whose response was lost), or they differ only in their anchors (one side
    /// has assigned its ID). An anchor that is also an identity field is equal
    /// in every such pair, so it proves nothing.
    fn same_row(&self, x: &Value, y: &Value) -> bool {
        let shared = [&self.a_anchor, &self.b_anchor]
            .into_iter()
            .filter(|anchor| !self.identity.contains(anchor))
            .any(|anchor| real_id(x, anchor).is_some_and(|id| real_id(y, anchor) == Some(id)));
        shared || json_equal(&self.without_anchors(x), &self.without_anchors(y))
    }

    /// `row` without its anchors and those of its nested rows.
    fn without_anchors(&self, row: &Value) -> Value {
        let mut row = row.clone();
        let Some(fields) = row.as_object_mut() else { return row };
        fields.retain(|field, _| self.identity.contains(field) || (*field != self.a_anchor && *field != self.b_anchor));
        for (field, sub_policy) in &self.nested {
            if let Some(rows) = fields.get_mut(field).and_then(Value::as_array_mut) {
                for inner in rows {
                    *inner = sub_policy.without_anchors(inner);
                }
            }
        }
        row
    }

    fn union_elements<'v>(
        &self,
        anc: Option<&'v Value>,
        a: &'v Value,
        b: &'v Value,
    ) -> Result<Value, MergeOutcome> {
        let mut out: Map<String, Value> = Map::new();
        let nested = &self.nested;

        // A side's changed value beats the agreed value; when both sides
        // changed it, the winner's value survives.
        let (winner, loser) = match self.field_owner {
            FieldOwner::A => (a, b),
            FieldOwner::B => (b, a),
        };
        let rows = anc.into_iter().chain([a, b]).filter_map(Value::as_object);
        for field in rows.flat_map(Map::keys).filter(|k| !nested.contains_key(*k)) {
            let agreed = anc.and_then(|v| v.get(field));
            let value = [winner, loser]
                .into_iter()
                .filter_map(|side| side.get(field))
                .find(|v| !agreed.is_some_and(|w| json_equal(v, w)))
                .or(agreed);
            if let Some(v) = value {
                out.insert(field.clone(), v.clone());
            }
        }

        for (field, sub_policy) in nested {
            let anc_field = anc.and_then(|v| v.get(field));
            let a_field = a.get(field);
            let b_field = b.get(field);
            // Skip when no side carries this field — avoids injecting an
            // empty array where none existed.
            if anc_field.is_none() && a_field.is_none() && b_field.is_none() {
                continue;
            }
            let in_anc = rows_or_none(anc_field.unwrap_or(&Value::Null), "ancestor")?;
            // A field that a side's row does not hold is not a change.
            let rows = |side: Option<&'v Value>, label: &str| match side {
                None => Ok(in_anc),
                Some(Value::Null) if in_anc.is_some_and(|rows| !rows.is_empty()) => Err(non_array(label)),
                Some(value) => rows_or_none(value, label),
            };
            let (in_a, in_b) = (rows(a_field, "a")?, rows(b_field, "b")?);
            if in_anc.is_none() && in_a.is_none() && in_b.is_none() {
                out.insert(field.clone(), Value::Null);
                continue;
            }
            let merged = sub_policy.merge_arrays(
                in_anc.unwrap_or_default(),
                in_a.unwrap_or_default(),
                in_b.unwrap_or_default(),
            )?;
            out.insert(field.clone(), Value::Array(merged));
        }

        Ok(Value::Object(out))
    }
}

/// Build the composite key by joining each identity field's stringified
/// value with a unit-separator that won't appear in normal input.
fn composite_key(elem: &Value, identity: &[String]) -> Result<String, MergeOutcome> {
    let mut parts = Vec::with_capacity(identity.len());
    for field in identity {
        match elem.get(field) {
            Some(Value::String(s)) => parts.push(s.clone()),
            Some(Value::Number(n)) => parts.push(number_key(n)),
            Some(Value::Bool(b)) => parts.push(b.to_string()),
            Some(v) => parts.push(v.to_string()),
            None => return Err(missing_identity(field)),
        }
    }
    Ok(parts.join("\u{1f}"))
}

fn number_key(n: &serde_json::Number) -> String {
    match n.as_f64() {
        Some(f) if n.is_f64() && f.fract() == 0.0 => format!("{:.0}", f + 0.0),
        _ => n.to_string(),
    }
}

fn duplicate_key(key: &str) -> MergeOutcome {
    MergeOutcome::Conflict {
        reason: format!("duplicate element key '{key}'"),
    }
}

/// The rows a document holds at a keyed array: none when missing or `null`.
fn rows_or_none<'a>(v: &'a Value, label: &str) -> Result<Option<&'a [Value]>, MergeOutcome> {
    match v {
        Value::Null => Ok(None),
        Value::Array(rows) => Ok(Some(rows)),
        _ => Err(non_array(label)),
    }
}

fn missing_identity(field: &str) -> MergeOutcome {
    MergeOutcome::Conflict {
        reason: format!("element missing identity field '{field}'"),
    }
}

fn index_by(arr: &[Value], identity: &[String]) -> Result<HashMap<String, usize>, MergeOutcome> {
    let mut out = HashMap::new();
    for (i, elem) in arr.iter().enumerate() {
        let key = composite_key(elem, identity)?;
        out.insert(key, i);
    }
    Ok(out)
}

/// Map an ancestor's anchor field value → ancestor's composite-identity
/// key. Empty when no ancestor element has the anchor populated (e.g.
/// pre-anchor rows still in ancestor storage). An anchor value that several
/// rows share (e.g. `""` on rows without an ID yet) identifies none of them
/// and is left out.
fn build_anchor_index(
    anc: &[Value],
    anchor: &str,
    identity: &[String],
) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut shared = HashSet::new();
    for elem in anc {
        let Some(anchor_val) = elem.get(anchor).and_then(anchor_to_string) else {
            continue;
        };
        let Ok(key) = composite_key(elem, identity) else {
            continue;
        };
        if map.insert(anchor_val.clone(), key).is_some() {
            shared.insert(anchor_val);
        }
    }
    map.retain(|anchor_val, _| !shared.contains(anchor_val));
    map
}

/// Index `side` rows by composite identity, but first try to rehome each
/// row to an ancestor key via the anchor field. Rows without an anchor
/// value fall through to composite identity — that's the normal case for
/// rows a side just created that haven't roundtripped yet. When an anchored
/// row already holds that identity's key, the row is new: it gets a key of
/// its own, the same on both sides. Two rows anchored to one ancestor row
/// are a conflict.
fn index_with_anchor(
    side: &[Value],
    identity: &[String],
    anchor: &str,
    anc_anchor_map: &HashMap<String, String>,
) -> Result<HashMap<String, usize>, MergeOutcome> {
    let mut out = HashMap::new();
    let mut unanchored = Vec::new();
    for (i, elem) in side.iter().enumerate() {
        let anchored = elem
            .get(anchor)
            .and_then(anchor_to_string)
            .and_then(|anchor_val| anc_anchor_map.get(&anchor_val));
        match anchored {
            Some(key) => {
                if out.insert(key.clone(), i).is_some() {
                    return Err(duplicate_key(key));
                }
            }
            None => unanchored.push((composite_key(elem, identity)?, i)),
        }
    }
    for (key, _) in &mut unanchored {
        if out.contains_key(key) {
            key.push_str("\u{1f}new");
        }
    }
    out.extend(unanchored);
    Ok(out)
}

fn anchor_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(number_key(n)),
        _ => None,
    }
}

/// The row's anchor value when it is an ID: `""` and `0` are placeholders of a
/// row that has none yet.
fn real_id(row: &Value, anchor: &str) -> Option<String> {
    row.get(anchor).and_then(anchor_to_string).filter(|id| !matches!(id.as_str(), "" | "0"))
}

fn non_array(side: &str) -> MergeOutcome {
    MergeOutcome::Conflict {
        reason: format!("set_by_key requires array values ({side} is not an array)"),
    }
}

/// Resolve one side's array, defaulting to ancestor when the side made no
/// move. Returns `Err` if the side is present but not an array.
fn side_array<'a>(
    side: Option<&'a Value>,
    anc: &'a [Value],
    label: &str,
) -> Result<&'a [Value], MergeOutcome> {
    match side {
        Some(v) => v.as_array().map(Vec::as_slice).ok_or_else(|| non_array(label)),
        None => Ok(anc),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::diff::three_way_diff_split;
    use crate::domain::diff::three_way_diff;
    use serde_json::json;

    fn ctx() -> MergeContext {
        MergeContext::new("a", "b")
    }

    /// Small helper: build a `SetByKey` keyed by a single field with
    /// identity-as-anchor (anchor rehoming collapses to a no-op when the
    /// test data doesn't carry separate local IDs).
    fn policy_by(id: &str) -> SetByKey {
        SetByKey::new(vec![id.to_string()], id, id)
    }

    #[test]
    fn additions_on_both_sides_merge() {
        let anc = json!({"items": [{"sku": "x", "q": 1}]});
        let a = json!({"items": [{"sku": "x", "q": 1}, {"sku": "y", "q": 2}]});
        let b = json!({"items": [{"sku": "x", "q": 1}, {"sku": "z", "q": 3}]});
        let log = three_way_diff(&anc, &a, &b);

        let policy = policy_by("sku");
        match policy.merge(&log.changes[0], &ctx()) {
            MergeOutcome::Resolved(Value::Array(arr)) => {
                let skus: Vec<_> = arr
                    .iter()
                    .map(|v| v["sku"].as_str().unwrap().to_string())
                    .collect();
                assert!(skus.contains(&"x".to_string()));
                assert!(skus.contains(&"y".to_string()));
                assert!(skus.contains(&"z".to_string()));
                assert_eq!(arr.len(), 3);
            }
            other => panic!("expected array, got {other:?}"),
        }
    }

    #[test]
    fn removal_in_a_unchanged_in_b_drops_element() {
        let anc = json!({"items": [{"sku": "x"}, {"sku": "y"}]});
        let a = json!({"items": [{"sku": "x"}]});
        let b = json!({"items": [{"sku": "x"}, {"sku": "y"}]});
        let log = three_way_diff(&anc, &a, &b);

        let policy = policy_by("sku");
        match policy.merge(&log.changes[0], &ctx()) {
            MergeOutcome::Resolved(Value::Array(arr)) => {
                assert_eq!(arr.len(), 1);
                assert_eq!(arr[0]["sku"], json!("x"));
            }
            other => panic!("expected array, got {other:?}"),
        }
    }

    #[test]
    fn removal_in_a_but_changed_in_b_escalates() {
        let anc = json!({"items": [{"sku": "x", "q": 1}]});
        let a = json!({"items": []});
        let b = json!({"items": [{"sku": "x", "q": 99}]});
        let log = three_way_diff(&anc, &a, &b);

        let policy = policy_by("sku");
        match policy.merge(&log.changes[0], &ctx()) {
            MergeOutcome::Conflict { reason } => {
                assert!(reason.contains("'x'"));
                assert!(reason.contains("removed in A"));
            }
            other => panic!("expected conflict, got {other:?}"),
        }
    }

    #[test]
    fn both_changed_escalates_by_default() {
        let anc = json!({"items": [{"sku": "x", "q": 1}]});
        let a = json!({"items": [{"sku": "x", "q": 10}]});
        let b = json!({"items": [{"sku": "x", "q": 20}]});
        let log = three_way_diff(&anc, &a, &b);

        let policy = policy_by("sku");
        match policy.merge(&log.changes[0], &ctx()) {
            MergeOutcome::Conflict { reason } => assert!(reason.contains("changed on both")),
            other => panic!("expected conflict, got {other:?}"),
        }
    }

    #[test]
    fn missing_identity_is_a_conflict() {
        let anc = json!({"items": [{"q": 1}]});
        let a = json!({"items": [{"q": 2}]});
        let b = json!({"items": [{"q": 1}]});
        let log = three_way_diff(&anc, &a, &b);

        let policy = policy_by("sku");
        assert!(matches!(
            policy.merge(&log.changes[0], &ctx()),
            MergeOutcome::Conflict { .. }
        ));
    }

    #[test]
    fn anchor_rehomes_row_across_identity_mutation() {
        // A renamed the identity field from "old" to "new" for the row
        // whose stable anchor is "id":1. Without anchor rehoming this
        // would look like "old" removed + "new" added; with anchor it's
        // a plain field edit.
        let anc = json!({
            "items": [{"sku": "old", "id": 1, "q": 5}]
        });
        let a = json!({
            "items": [{"sku": "new", "id": 1, "q": 5}]
        });
        let b = json!({
            "items": [{"sku": "old", "id": 1, "q": 5}]
        });
        let log = three_way_diff(&anc, &a, &b);

        let policy = SetByKey::new(vec!["sku".into()], "id", "id");
        match policy.merge(&log.changes[0], &ctx()) {
            MergeOutcome::Resolved(Value::Array(arr)) => {
                assert_eq!(arr.len(), 1);
                assert_eq!(arr[0]["sku"], json!("new"));
                assert_eq!(arr[0]["id"], json!(1));
            }
            other => panic!("expected merged array, got {other:?}"),
        }
    }

    #[test]
    fn union_strategy_merges_matched_element_fields() {
        // A added a field, B added a different field, both on the same
        // element. Union preserves both.
        let anc = json!({"items": [{"sku": "x", "q": 1}]});
        let a = json!({"items": [{"sku": "x", "q": 1, "a_extra": true}]});
        let b = json!({"items": [{"sku": "x", "q": 1, "b_extra": 42}]});
        let log = three_way_diff(&anc, &a, &b);

        let mut policy = policy_by("sku");
        policy.on_both_changed = OnBothChanged::Union;
        match policy.merge(&log.changes[0], &ctx()) {
            MergeOutcome::Resolved(Value::Array(arr)) => {
                assert_eq!(arr.len(), 1);
                assert_eq!(arr[0]["a_extra"], json!(true));
                assert_eq!(arr[0]["b_extra"], json!(42));
            }
            other => panic!("expected merged array, got {other:?}"),
        }
    }

    #[test]
    fn validate_against_element_schema_passes_when_anchors_declared() {
        let schema = json!({
            "externalId": {"type": "string", "anchor": "a"},
            "internalId": {"type": "string", "anchor": "b"},
            "sku": {"type": "string"},
            "uom": {"type": "string"}
        });
        let policy = SetByKey::new(vec!["sku".into(), "uom".into()], "externalId", "internalId");
        assert!(policy.validate_against_element_schema(&schema).is_empty());
    }

    #[test]
    fn validate_against_element_schema_flags_missing_anchor() {
        let schema = json!({
            "externalId": {"type": "string", "anchor": "a"},
            // missing internalId anchor
            "sku": {"type": "string"}
        });
        let policy = SetByKey::new(vec!["sku".into()], "externalId", "internalId");
        let errs = policy.validate_against_element_schema(&schema);
        assert_eq!(errs.len(), 1);
        assert!(errs[0].contains("b_anchor 'internalId'"));
    }

    #[test]
    fn validate_against_element_schema_flags_wrong_anchor_role() {
        let schema = json!({
            "externalId": {"type": "string", "anchor": "b"}, // role flipped
            "internalId": {"type": "string", "anchor": "a"}, // role flipped
            "sku": {"type": "string"}
        });
        let policy = SetByKey::new(vec!["sku".into()], "externalId", "internalId");
        let errs = policy.validate_against_element_schema(&schema);
        assert_eq!(errs.len(), 2);
        assert!(errs.iter().any(|e| e.contains("expected 'a'")));
        assert!(errs.iter().any(|e| e.contains("expected 'b'")));
    }

    #[test]
    fn validate_against_element_schema_recurses_into_nested() {
        let schema = json!({
            "externalId": {"type": "string", "anchor": "a"},
            "internalId": {"type": "string", "anchor": "b"},
            "sku": {"type": "string"},
            "subLines": {
                "type": "array",
                "element": {
                    "extSubId": {"type": "string", "anchor": "a"},
                    "intSubId": {"type": "string", "anchor": "b"},
                    "sku": {"type": "string"}
                }
            }
        });
        let mut policy = SetByKey::new(vec!["sku".into()], "externalId", "internalId");
        policy.nested.insert(
            "subLines".into(),
            SetByKey::new(vec!["sku".into()], "extSubId", "intSubId"),
        );
        assert!(policy.validate_against_element_schema(&schema).is_empty());
    }

    #[test]
    fn nested_policy_merges_sub_array_recursively() {
        // Both sides added distinct items under the same parent element.
        // Nested SetByKey on "items" reconciles them; outer Union keeps
        // the parent record.
        let anc = json!({
            "groups": [
                {"gid": "G1", "items": [{"sku": "A", "q": 1}]}
            ]
        });
        let a = json!({
            "groups": [
                {"gid": "G1", "items": [{"sku": "A", "q": 1}, {"sku": "B", "q": 2}]}
            ]
        });
        let b = json!({
            "groups": [
                {"gid": "G1", "items": [{"sku": "A", "q": 1}, {"sku": "C", "q": 3}]}
            ]
        });
        let log = three_way_diff(&anc, &a, &b);

        let mut outer = policy_by("gid");
        outer.on_both_changed = OnBothChanged::Union;
        outer.nested.insert("items".into(), policy_by("sku"));

        match outer.merge(&log.changes[0], &ctx()) {
            MergeOutcome::Resolved(Value::Array(arr)) => {
                assert_eq!(arr.len(), 1);
                let items = arr[0]["items"].as_array().unwrap();
                let skus: Vec<_> = items.iter().map(|v| v["sku"].as_str().unwrap()).collect();
                assert!(skus.contains(&"A") && skus.contains(&"B") && skus.contains(&"C"));
                assert_eq!(items.len(), 3);
            }
            other => panic!("expected merged array, got {other:?}"),
        }
    }


    // --- Keyed changes against each side's own base ------------

    #[test]
    fn diverged_base_applies_only_the_side_row_changes() {
        // agreed has rows x and y; B's base predates y. B edits row x.
        // Row y must survive (B never removed it, it never had it).
        let agreed = json!({"items": [{"sku": "x", "q": 1}, {"sku": "y", "q": 2}]});
        let log = three_way_diff_split(
            &agreed, &agreed, &agreed,
            &json!({"items": [{"sku": "x", "q": 1}]}),
            &json!({"items": [{"sku": "x", "q": 5}]}),
        );
        match policy_by("sku").merge(&log.changes[0], &ctx()) {
            MergeOutcome::Resolved(Value::Array(arr)) => {
                assert_eq!(arr.len(), 2, "{arr:?}");
                let x = arr.iter().find(|r| r["sku"] == json!("x")).unwrap();
                assert_eq!(x["q"], json!(5));
            }
            other => panic!("expected Resolved, got {other:?}"),
        }
    }
}
