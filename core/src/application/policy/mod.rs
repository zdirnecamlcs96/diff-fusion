//! Per-field merge policies — Tier 1 of the policy stack.
//!
//! Each [`MergePolicy`] decides how to reconcile one [`FieldChange`] from the
//! three-way diff. Policies are declarative and pure: given a change and a
//! context, they return a [`MergeOutcome`]. They never throw, never write,
//! never observe the clock.
//!
//! # Strategies in this tier
//!
//! | Strategy | Use case | Module |
//! | -------- | -------- | ------ |
//! | [`OwnedBy`]       | One system is authoritative for the field | [`owned_by`] |
//! | [`Additive`]      | Counters / quantities where both sides contribute | [`additive`] |
//! | [`Append`]        | Lists / notes — concatenate both sides | [`append`] |
//! | [`StateMachine`]  | Enums with allowed transitions | [`state_machine`] |
//!
//! [`escape_hatch::LastWriteWins`] lives in a separate module on purpose —
//! timestamp-based resolution is a known anti-pattern at scale and must be
//! opted into explicitly with a written justification.
//!
//! # Resolving a whole changelog
//!
//! [`resolve`] dispatches each [`FieldChange`] to the [`MergePolicy`] that
//! applies to its path. Unresolved paths (no policy, or policy returns
//! [`MergeOutcome::Conflict`]) accumulate in [`Resolution::conflicts`] for the
//! escalation queue.

pub mod additive;
pub mod append;
pub mod declaration;
pub mod escape_hatch;
pub mod invariants;
pub mod owned_by;
pub mod state_machine;
pub mod structural;

pub use additive::Additive;
pub use append::Append;
pub use declaration::{MergePolicyRef, PolicyDocument, TransitionRef};
pub use escape_hatch::LastWriteWins;
pub use invariants::{Invariant, InvariantOutcome, InvariantSet};
pub use owned_by::OwnedBy;
pub use state_machine::{StateMachine, StateTransition};
pub use structural::{FieldOwner, OnAdded, OnBothAdded, OnBothChanged, OnRemoved, SetByKey};

use crate::domain::diff::{Changelog, FieldChange};
use crate::domain::json_path::separators;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};

/// Labels for the two sides of a three-way diff, so per-field policies can
/// tell "A" and "B" apart by name (e.g. "netsuite" vs "our_inventory").
#[derive(Debug, Clone)]
pub struct MergeContext {
    pub system_a: String,
    pub system_b: String,
    /// The entity has no stored state, so there are no agreed rows.
    pub first_sync: bool,
}

impl MergeContext {
    pub fn new(system_a: impl Into<String>, system_b: impl Into<String>) -> Self {
        Self {
            system_a: system_a.into(),
            system_b: system_b.into(),
            first_sync: false,
        }
    }
}

/// The outcome of applying one policy to one [`FieldChange`].
#[derive(Debug, Clone, PartialEq)]
pub enum MergeOutcome {
    /// Policy produced a merged value. Use it.
    Resolved(Value),
    /// Policy cannot decide this change — escalate with the given reason.
    Conflict { reason: String },
}

/// Pure per-field merge rule. Implementors are stateless and cheap to clone
/// (usually empty structs or small config).
pub trait MergePolicy: Send + Sync {
    /// Stable name for logging, error messages, and the policy registry.
    fn name(&self) -> &'static str;

    /// Apply this policy to a single change.
    fn merge(&self, change: &FieldChange, ctx: &MergeContext) -> MergeOutcome;

    /// Whether this policy merges a first sync by its own rule. A conflict of
    /// such a policy on a first sync blocks the whole entity.
    fn first_sync_aware(&self) -> bool {
        false
    }

    /// Validate this policy's config against the CIF schema definition for
    /// the field it will govern. `field_schema` is the value at
    /// `schema.cif_schema.<path>` — policies that care about element
    /// structure (e.g. `SetByKey`) read `.element` from it and verify
    /// their anchor / identity fields are declared there. Default impl
    /// returns no errors; policies with no schema-level invariants can
    /// ignore this entirely.
    fn validate_against_schema(&self, _field_schema: &Value) -> Vec<String> {
        Vec::new()
    }
}

/// Map from canonical field path to the policy that governs it.
///
/// An entry applies to its own path: `supplier` does not cover
/// `supplier.name`, but the wildcard entry `supplier.*` covers `supplier` and
/// every path inside it. Lookup takes the exact entry, else the wildcard entry
/// with the longest prefix, else the `default`; a path with none of these
/// becomes a [`ConflictClass::NoPolicy`] conflict and escalates.
pub struct PolicyMap {
    by_path: HashMap<String, Box<dyn MergePolicy>>,
    default: Option<Box<dyn MergePolicy>>,
    wildcards: HashMap<String, Box<dyn MergePolicy>>,
    wildcard_lengths: BTreeSet<usize>,
}

impl PolicyMap {
    pub fn new() -> Self {
        Self {
            by_path: HashMap::new(),
            default: None,
            wildcards: HashMap::new(),
            wildcard_lengths: BTreeSet::new(),
        }
    }

    pub fn with(mut self, path: impl Into<String>, policy: Box<dyn MergePolicy>) -> Self {
        let path = path.into();
        match separators(&path).last().filter(|&i| i > 0).map(|i| path.split_at(i)) {
            Some((prefix, ".*")) => {
                self.wildcard_lengths.insert(prefix.len());
                self.wildcards.insert(prefix.to_string(), policy);
            }
            Some((prefix, r".\*")) => {
                self.by_path.insert(format!("{prefix}.*"), policy);
            }
            _ => {
                self.by_path.insert(path, policy);
            }
        }
        self
    }

    pub fn with_default(mut self, policy: Box<dyn MergePolicy>) -> Self {
        self.default = Some(policy);
        self
    }

    fn lookup(&self, path: &str) -> Option<&dyn MergePolicy> {
        self.by_path
            .get(path)
            .map(|b| b.as_ref())
            .or_else(|| self.wildcard(path))
            .or(self.default.as_deref())
    }

    fn wildcard(&self, path: &str) -> Option<&dyn MergePolicy> {
        self.wildcard_lengths
            .iter()
            .rev()
            .filter(|&&len| len == path.len() || path.as_bytes().get(len) == Some(&b'.'))
            .find_map(|&len| self.wildcards.get(&path[..len]))
            .map(|b| b.as_ref())
    }

    /// Whether a [`MergePolicy::first_sync_aware`] policy governs `path` or a
    /// path inside it.
    pub(crate) fn first_sync_aware_within(&self, path: &str) -> bool {
        let inside = format!("{path}.");
        self.lookup(path).is_some_and(|p| p.first_sync_aware())
            || self.entries().any(|(at, p)| at.starts_with(&inside) && p.first_sync_aware())
    }

    fn entries(&self) -> impl Iterator<Item = (String, &dyn MergePolicy)> {
        let exact = self.by_path.iter().map(|(path, p)| (path.clone(), p.as_ref()));
        let wildcard = self.wildcards.iter().map(|(prefix, p)| (format!("{prefix}.*"), p.as_ref()));
        exact.chain(wildcard)
    }

    /// Validate every registered policy against a full CIF schema JSON
    /// (the structure with a top-level `cif_schema` object). Returns an
    /// aggregated list of problems with each entry prefixed by its path.
    /// An empty vec means everything lines up.
    /// Paths whose policy can write to both sides (any policy but
    /// `owned_by`), sorted, with the policy name. The default policy is
    /// listed as `"*"`.
    pub fn shared_fields(&self) -> Vec<(String, &'static str)> {
        let mut out: Vec<(String, &'static str)> = self
            .entries()
            .filter(|(_, p)| p.name() != "owned_by")
            .map(|(path, p)| (path, p.name()))
            .collect();
        out.sort();
        if let Some(p) = self.default.as_ref().filter(|p| p.name() != "owned_by") {
            out.push(("*".into(), p.name()));
        }
        out
    }

    pub fn validate_against_schema(&self, schema: &Value) -> Vec<String> {
        let mut errors = Vec::new();
        let cif_schema = schema.get("cif_schema");
        for (path, policy) in self.entries() {
            let field_schema = cif_schema
                .and_then(|s| s.get(&path))
                .cloned()
                .unwrap_or(Value::Null);
            for e in policy.validate_against_schema(&field_schema) {
                errors.push(format!("{path}: {e}"));
            }
        }
        errors
    }
}

impl Default for PolicyMap {
    fn default() -> Self {
        Self::new()
    }
}

/// Cause category for an unresolved conflict. Enables per-class
/// disposition (reject / escalate / preserve-both) at the user layer,
/// per the Dropbox/Synology conflict-visibility pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictClass {
    /// No merge policy declared for the path. Caller misconfiguration —
    /// the orchestrator chose not to guess.
    NoPolicy,
    /// A declared policy ran and explicitly returned [`MergeOutcome::Conflict`]
    /// (e.g. `StateMachine` rejecting an illegal transition, `SetByKey`
    /// seeing a divergent element, `Additive` seeing non-numeric input).
    PolicyConflict,
    /// Tier-2 invariant rejected the merged candidate. Tier-1 produced
    /// a value, but the value violates a rule about valid entity state.
    /// Tagged by the orchestrator, not the resolver.
    InvariantViolation,
}

/// A conflict that survived resolution and must go to the escalation queue.
#[derive(Debug, Clone, PartialEq)]
pub struct UnresolvedConflict {
    pub path: String,
    pub reason: String,
    pub class: ConflictClass,
    pub change: FieldChange,
}

/// Per-path resolution result. `resolved` lists fields the orchestrator
/// should write; `conflicts` lists fields to escalate.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Resolution {
    pub resolved: Vec<(String, Value)>,
    pub conflicts: Vec<UnresolvedConflict>,
}

impl Resolution {
    pub fn is_clean(&self) -> bool {
        self.conflicts.is_empty()
    }
}

/// Apply a [`PolicyMap`] to every change in a [`Changelog`].
///
/// A change with [`ChangeSource::A`] or [`ChangeSource::B`] alone is always
/// resolvable by trivial rule — one side moved, the other did not, so the
/// mover wins *unless* an owner-based policy says otherwise. This function
/// defers the decision to the policy in all cases so overrides like
/// [`OwnedBy`] (which can veto a non-owner's change) work uniformly.
pub fn resolve(
    changelog: &Changelog,
    policies: &PolicyMap,
    ctx: &MergeContext,
) -> Resolution {
    let mut out = Resolution::default();

    for change in &changelog.changes {
        let Some(policy) = policies.lookup(&change.path) else {
            out.conflicts.push(UnresolvedConflict {
                path: change.path.clone(),
                reason: format!("no policy declared for path '{}'", change.path),
                class: ConflictClass::NoPolicy,
                change: change.clone(),
            });
            continue;
        };

        match policy.merge(change, ctx) {
            MergeOutcome::Resolved(v) => out.resolved.push((change.path.clone(), v)),
            MergeOutcome::Conflict { reason } => out.conflicts.push(UnresolvedConflict {
                path: change.path.clone(),
                reason: format!("{}: {}", policy.name(), reason),
                class: ConflictClass::PolicyConflict,
                change: change.clone(),
            }),
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::diff::three_way_diff;
    use serde_json::json;

    struct AlwaysResolveToA;
    impl MergePolicy for AlwaysResolveToA {
        fn name(&self) -> &'static str {
            "always_a"
        }
        fn merge(&self, change: &FieldChange, _ctx: &MergeContext) -> MergeOutcome {
            match &change.new_from_a {
                Some(v) => MergeOutcome::Resolved(v.clone()),
                None => MergeOutcome::Resolved(change.old_value.clone()),
            }
        }
    }

    struct AlwaysConflict;
    impl MergePolicy for AlwaysConflict {
        fn name(&self) -> &'static str {
            "always_conflict"
        }
        fn merge(&self, _c: &FieldChange, _ctx: &MergeContext) -> MergeOutcome {
            MergeOutcome::Conflict {
                reason: "by design".into(),
            }
        }
    }

    struct Tag(&'static str);
    impl MergePolicy for Tag {
        fn name(&self) -> &'static str {
            self.0
        }
        fn merge(&self, _c: &FieldChange, _ctx: &MergeContext) -> MergeOutcome {
            MergeOutcome::Resolved(Value::Null)
        }
        fn validate_against_schema(&self, field_schema: &Value) -> Vec<String> {
            vec![format!("{} saw {field_schema}", self.0)]
        }
    }

    fn found(map: &PolicyMap, path: &str) -> Option<&'static str> {
        map.lookup(path).map(|p| p.name())
    }

    fn tagged(paths: &[&'static str]) -> PolicyMap {
        paths
            .iter()
            .fold(PolicyMap::new(), |map, &path| map.with(path, Box::new(Tag(path))))
    }

    #[test]
    fn wildcard_covers_its_prefix_and_everything_inside() {
        let map = tagged(&["supplier.*"]);
        for path in ["supplier", "supplier.name", "supplier.extra.code", "supplier."] {
            assert_eq!(found(&map, path), Some("supplier.*"), "{path}");
        }
        for path in ["supplie", "suppliers", "supplier\\.name", "note", ""] {
            assert_eq!(found(&map, path), None, "{path}");
        }
    }

    #[test]
    fn exact_beats_wildcard_and_longest_wildcard_beats_shorter() {
        let map = tagged(&["s.*", "s.address.*", "s.address.city"])
            .with_default(Box::new(Tag("default")));
        assert_eq!(found(&map, "s.address.city"), Some("s.address.city"));
        assert_eq!(found(&map, "s.address.zip"), Some("s.address.*"));
        assert_eq!(found(&map, "s.address"), Some("s.address.*"));
        assert_eq!(found(&map, "s.addresses"), Some("s.*"));
        assert_eq!(found(&map, "t"), Some("default"));
    }

    #[test]
    fn star_alone_and_escaped_star_are_exact_entries() {
        let map = tagged(&["*", r"\*", r"s.\*", r"t\.*", ".*"]);
        assert_eq!(found(&map, "*"), Some("*"));
        assert_eq!(found(&map, "s"), None);
        assert_eq!(found(&map, "s.name"), None);
        assert_eq!(found(&map, "s.*"), Some(r"s.\*"));
        assert_eq!(found(&map, "t"), None);
        assert_eq!(found(&map, r"t\.*"), Some(r"t\.*"));
        assert_eq!(found(&map, ".*"), Some(".*"));
        assert_eq!(found(&map, "x"), None);
    }

    #[test]
    fn star_is_ordinary_before_the_last_segment() {
        let map = tagged(&["a.*.b", r"c\\.*"]);
        assert_eq!(found(&map, "a.*.b"), Some("a.*.b"));
        assert_eq!(found(&map, "a.x.b"), None);
        assert_eq!(found(&map, r"c\\.d"), Some(r"c\\.*"));
    }

    #[test]
    fn shared_fields_and_schema_validation_name_wildcards_by_their_key() {
        let map = tagged(&["s.*", "a"])
            .with("o.*", Box::new(OwnedBy::new("x")))
            .with_default(Box::new(Tag("default")));
        assert_eq!(
            map.shared_fields(),
            vec![("a".into(), "a"), ("s.*".into(), "s.*"), ("*".into(), "default")]
        );

        let mut errors = tagged(&["s.*"])
            .validate_against_schema(&json!({"cif_schema": {"s": {"type": "object"}}}));
        errors.sort();
        assert_eq!(errors, vec!["s.*: s.* saw null"]);
    }

    #[test]
    fn unregistered_path_becomes_conflict() {
        let anc = json!({"x": 1});
        let a = json!({"x": 2});
        let b = json!({"x": 1});

        let log = three_way_diff(&anc, &a, &b);
        let policies = PolicyMap::new();
        let ctx = MergeContext::new("sys_a", "sys_b");

        let r = resolve(&log, &policies, &ctx);
        assert_eq!(r.resolved.len(), 0);
        assert_eq!(r.conflicts.len(), 1);
        assert!(r.conflicts[0].reason.contains("no policy"));
    }

    #[test]
    fn default_policy_catches_unregistered() {
        let anc = json!({"x": 1, "y": 2});
        let a = json!({"x": 10, "y": 20});
        let b = json!({"x": 1, "y": 2});

        let log = three_way_diff(&anc, &a, &b);
        let policies = PolicyMap::new().with_default(Box::new(AlwaysResolveToA));
        let ctx = MergeContext::new("sys_a", "sys_b");

        let r = resolve(&log, &policies, &ctx);
        assert_eq!(r.resolved.len(), 2);
        assert!(r.conflicts.is_empty());
    }

    #[test]
    fn explicit_policy_overrides_default() {
        let anc = json!({"x": 1, "y": 2});
        let a = json!({"x": 10, "y": 20});
        let b = json!({"x": 1, "y": 2});

        let log = three_way_diff(&anc, &a, &b);
        let policies = PolicyMap::new()
            .with_default(Box::new(AlwaysResolveToA))
            .with("y", Box::new(AlwaysConflict));
        let ctx = MergeContext::new("sys_a", "sys_b");

        let r = resolve(&log, &policies, &ctx);
        assert_eq!(r.resolved.len(), 1);
        assert_eq!(r.resolved[0].0, "x");
        assert_eq!(r.conflicts.len(), 1);
        assert_eq!(r.conflicts[0].path, "y");
    }

    #[test]
    fn conflict_reason_includes_policy_name() {
        let anc = json!({"x": 1});
        let a = json!({"x": 2});
        let b = json!({"x": 1});

        let log = three_way_diff(&anc, &a, &b);
        let policies = PolicyMap::new().with("x", Box::new(AlwaysConflict));
        let ctx = MergeContext::new("sys_a", "sys_b");

        let r = resolve(&log, &policies, &ctx);
        assert!(r.conflicts[0].reason.starts_with("always_conflict:"));
    }
}
