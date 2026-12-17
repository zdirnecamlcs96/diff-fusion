//! `decide_batch` (plan § 4.1): the per-record kernel decision (split diff,
//! resolve, apply) over many records in one call. Pure: no I/O, clock or
//! randomness.
//!
//! Lives in `application` rather than `domain` because it uses the policy
//! resolver (`application::policy`); `domain` does not depend on
//! `application`.

use crate::application::orchestrator::apply_resolution;
use crate::application::policy::{MergeContext, PolicyMap, Resolution, resolve};
use crate::domain::compare::compare_json;
use crate::domain::diff::{Changelog, three_way_diff_split};
use serde_json::Value;

/// One record's inputs: the sync state's `agreed` and per-side bases, and
/// each side as read.
#[derive(Debug, Clone, PartialEq)]
pub struct DecideInput {
    pub canonical_id: String,
    pub agreed: Value,
    pub base_a: Value,
    pub a: Value,
    pub base_b: Value,
    pub b: Value,
}

/// A path and the value a side must take there.
pub type Patch = Vec<(String, Value)>;

/// One record's decision.
#[derive(Debug, Clone, PartialEq)]
pub struct DecideOutput {
    pub canonical_id: String,
    pub changelog: Changelog,
    pub resolution: Resolution,
    /// The new agreed value; `None` when a conflict is unresolved.
    pub agreed_new: Option<Value>,
    /// Paths where A differs from `agreed_new`; `None` when nothing to push.
    pub push_a: Option<Patch>,
    pub push_b: Option<Patch>,
}

/// The single-record decision.
pub fn decide(input: &DecideInput, policies: &PolicyMap, ctx: &MergeContext) -> DecideOutput {
    let changelog =
        three_way_diff_split(&input.agreed, &input.base_a, &input.a, &input.base_b, &input.b);
    let resolution = resolve(&changelog, policies, ctx);
    let agreed_new = resolution.is_clean().then(|| apply_resolution(&input.agreed, &resolution));
    let patch = |side: &Value| -> Option<Patch> {
        let target = agreed_new.as_ref()?;
        let changes: Patch =
            compare_json(side, target).into_iter().map(|(path, (_, new))| (path, new)).collect();
        (!changes.is_empty()).then_some(changes)
    };
    DecideOutput {
        canonical_id: input.canonical_id.clone(),
        push_a: patch(&input.a),
        push_b: patch(&input.b),
        changelog,
        resolution,
        agreed_new,
    }
}

/// [`decide`] for each record. Outputs are positional.
pub fn decide_batch(
    items: &[DecideInput],
    policies: &PolicyMap,
    ctx: &MergeContext,
) -> Vec<DecideOutput> {
    items.iter().map(|i| decide(i, policies, ctx)).collect()
}
