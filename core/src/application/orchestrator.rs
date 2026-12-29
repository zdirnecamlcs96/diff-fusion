//! The cycle — one pass of pull → three-way diff → resolve → push → commit.
//!
//! Implements the seven steps from `App.md` § 05 in their canonical order.
//! The ancestor update is always **last**: if any push fails, the ancestor
//! stays put and the next cycle retries cleanly. Advancing the ancestor
//! before pushes confirm is how silent drift creeps in over time.
//!
//! # Guarantees
//!
//! - An empty changelog (no side moved) never writes to a system, and stores
//!   no state except on a first sync.
//! - Unresolved conflicts block both the pushes *and* the ancestor update.
//! - Every push carries a deterministic idempotency key so retries collapse.
//! - Every push asserts the version the orchestrator last observed; mismatch
//!   raises [`SyncError::StaleWrite`] and the cycle aborts.
//!
//! # Shadow mode
//!
//! [`Orchestrator::run_shadow`] performs the diff and resolution but skips
//! the push and ancestor update. Use it to let a new adapter run alongside
//! production for a week and review the changelog it *would* have applied.

use crate::ports::ancestor::{AncestorKey, AncestorStore, AncestorStoreError, Pending, SyncState};
use crate::domain::diff::{Changelog, three_way_diff_split};
use crate::domain::error::SyncError;
use crate::ports::escalation::{EscalationItem, EscalationKey, EscalationQueue};
use crate::ports::policy_store::PolicyStore;
use crate::domain::idempotency::idempotency_key;
use crate::application::policy::{
    InvariantOutcome, InvariantSet, MergeContext, OwnedBy, PolicyMap, Resolution,
    UnresolvedConflict, resolve,
};
use crate::domain::compare::{json_equal, write_list};
use crate::domain::json_path::{get_at_path, set_at_path};
use crate::ports::system::{ConditionalWrites, ExternalRef, SystemPort, UpsertPayload};
use serde_json::Value;
use std::sync::Arc;

/// Terminal result of one cycle.
#[derive(Debug, Clone, PartialEq)]
pub enum CycleOutcome {
    /// Neither side moved since the ancestor — skipped without any system
    /// writes; a first cycle still stores the state.
    NoOp,
    /// Cycle completed cleanly. `pushed_to` lists the system types that
    /// received a write (may be empty if resolution happened to match both
    /// current views).
    Synced { pushed_to: Vec<String> },
    /// Resolution surfaced conflicts. The ancestor was not advanced and
    /// nothing was pushed. The orchestrator already enqueued the item in
    /// the escalation queue.
    Escalated { conflicts: Vec<UnresolvedConflict> },
}

/// Output of shadow mode — what the cycle *would* have done.
#[derive(Debug, Clone, PartialEq)]
pub struct ShadowReport {
    pub changelog: Changelog,
    pub resolution: Resolution,
    /// Canonical value the cycle would have written, or `None` if it would
    /// have escalated.
    pub would_write: Option<Value>,
}

/// Construction options.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OrchestratorOptions {
    /// Allow shared (non-`OwnedBy`) fields on a side without
    /// [`ConditionalWrites::Strong`]. Such fields are then best effort: a
    /// concurrent write on that side can be lost.
    pub allow_best_effort_shared_fields: bool,
}

/// A shared field targets a side without strong conditional writes, and
/// [`OrchestratorOptions::allow_best_effort_shared_fields`] is not set.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "field '{path}' uses policy '{policy}', which writes to both sides, but system \
     '{system}' declares {strength:?} conditional writes; a concurrent write there can \
     be lost. Use a Strong adapter, make the field OwnedBy, or set \
     allow_best_effort_shared_fields"
)]
pub struct CapabilityError {
    pub path: String,
    pub policy: &'static str,
    pub system: String,
    pub strength: ConditionalWrites,
}

/// Refuse the first shared field when a side is not Strong.
fn check_capabilities(
    policies: &PolicyMap,
    sides: [(&str, ConditionalWrites); 2],
) -> Result<(), CapabilityError> {
    let Some((path, policy)) = policies.shared_fields().into_iter().next() else {
        return Ok(());
    };
    match sides.into_iter().find(|(_, s)| *s != ConditionalWrites::Strong) {
        Some((system, strength)) => {
            Err(CapabilityError { path, policy, system: system.into(), strength })
        }
        None => Ok(()),
    }
}

/// What a cycle does with a conflict it cannot resolve.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConflictMode {
    /// Nothing is committed or pushed for the entity until the conflict is
    /// resolved.
    #[default]
    BlockEntity,
    /// Clean paths sync. A conflicted path keeps `agreed`, and each side
    /// keeps its own value there. On a first sync, a conflict at or above
    /// the path of a [`MergePolicy::first_sync_aware`] policy blocks the
    /// entity instead.
    ///
    /// [`MergePolicy::first_sync_aware`]: crate::application::policy::MergePolicy::first_sync_aware
    BlockField,
}

/// Holds the two sides, the ancestor store, the policy map, and the
/// escalation queue. A single [`Orchestrator`] runs many cycles over time.
pub struct Orchestrator<A: SystemPort, B: SystemPort> {
    pub side_a: A,
    pub side_b: B,
    pub ancestor: Arc<dyn AncestorStore>,
    pub policies: PolicyMap,
    pub escalation: Arc<dyn EscalationQueue>,
    /// Tier-2 post-merge invariants. Defaults to an empty set; add one
    /// via [`Orchestrator::with_invariants`].
    pub invariants: InvariantSet,
    /// Host-backed policy source. When set, loaded fresh once per cycle
    /// and used in place of `policies` — see [`Orchestrator::with_policy_store`].
    pub policy_store: Option<Arc<dyn PolicyStore>>,
    /// Default [`ConflictMode::BlockEntity`].
    pub conflict_mode: ConflictMode,
}

impl<A: SystemPort, B: SystemPort> Orchestrator<A, B> {
    /// Fails when a shared field targets a side without strong conditional
    /// writes; see [`Orchestrator::with_options`].
    pub fn new(
        side_a: A,
        side_b: B,
        ancestor: Arc<dyn AncestorStore>,
        policies: PolicyMap,
        escalation: Arc<dyn EscalationQueue>,
    ) -> Result<Self, CapabilityError> {
        Self::with_options(side_a, side_b, ancestor, policies, escalation, OrchestratorOptions::default())
    }

    /// [`Orchestrator::new`] with options.
    pub fn with_options(
        side_a: A,
        side_b: B,
        ancestor: Arc<dyn AncestorStore>,
        policies: PolicyMap,
        escalation: Arc<dyn EscalationQueue>,
        options: OrchestratorOptions,
    ) -> Result<Self, CapabilityError> {
        if !options.allow_best_effort_shared_fields {
            check_capabilities(
                &policies,
                [
                    (side_a.system_type(), side_a.capabilities().conditional_writes),
                    (side_b.system_type(), side_b.capabilities().conditional_writes),
                ],
            )?;
        }
        Ok(Self::unchecked(side_a, side_b, ancestor, policies, escalation))
    }

    fn unchecked(
        side_a: A,
        side_b: B,
        ancestor: Arc<dyn AncestorStore>,
        policies: PolicyMap,
        escalation: Arc<dyn EscalationQueue>,
    ) -> Self {
        Self {
            side_a,
            side_b,
            ancestor,
            policies,
            escalation,
            invariants: InvariantSet::default(),
            policy_store: None,
            conflict_mode: ConflictMode::default(),
        }
    }

    /// Attach a set of Tier-2 invariants. They run after Tier-1 resolution
    /// produces a candidate merged value: a `Reject` blocks the cycle and
    /// escalates; a `Transform` rewrites the value before push.
    pub fn with_invariants(mut self, invariants: InvariantSet) -> Self {
        self.invariants = invariants;
        self
    }

    /// Attach a host-backed policy store. When set, every cycle loads a
    /// fresh [`PolicyMap`] from it and uses that in place of `policies` —
    /// the store fully replaces the static map, it does not merge with it.
    pub fn with_policy_store(mut self, store: Arc<dyn PolicyStore>) -> Self {
        self.policy_store = Some(store);
        self
    }

    /// Set what a cycle does with an unresolved conflict.
    pub fn with_conflict_mode(mut self, mode: ConflictMode) -> Self {
        self.conflict_mode = mode;
        self
    }

    /// Record a reviewer's choice for an escalated path. The next cycle for
    /// the entity uses `chosen` at that path (in place of its policy),
    /// writes it to both sides, and removes the item.
    pub fn resolve_escalation(&self, key: &EscalationKey, chosen: Value) -> Result<(), SyncError> {
        self.escalation.resolve(key, chosen).map_err(|e| SyncError::transient(e.to_string()))
    }

    /// Construct a one-way orchestrator: `side_a` is the source of truth,
    /// `side_b` mirrors it. Target-side edits revert on the next cycle
    /// (Synology's "download only" semantics, expressed as an
    /// [`crate::application::policy::OwnedBy`] default).
    ///
    /// Call [`PolicyMap::with`] on the returned orchestrator's `policies`
    /// field before construction if you want per-path exceptions.
    pub fn one_way(
        side_a: A,
        side_b: B,
        ancestor: Arc<dyn AncestorStore>,
        escalation: Arc<dyn EscalationQueue>,
    ) -> Self {
        let source_name = side_a.system_type().to_string();
        let policies = PolicyMap::new().with_default(Box::new(OwnedBy::new(source_name)));
        // Only OwnedBy: nothing to check.
        Self::unchecked(side_a, side_b, ancestor, policies, escalation)
    }

    /// Execute one full cycle. `now_ms` is the wall-clock timestamp
    /// stamped onto the sync state; tests pass a fixed value.
    ///
    /// Each step names the action it implements in `spec/tla/SyncCycle.tla`.
    pub async fn run_cycle_at(
        &self,
        entity_type: &str,
        canonical_id: &str,
        now_ms: u64,
    ) -> Result<CycleOutcome, SyncError> {
        let key = AncestorKey::new(entity_type, canonical_id);

        // TLA+: ReadState. The state is read BEFORE either side; reading it
        // last lets a concurrent commit slip in (spec: SyncCycle_StateLast).
        let stored = self.ancestor.get(&key).map_err(store_err)?;

        // TLA+: ReadA / ReadB
        let views = self.read_sides(entity_type, canonical_id).await?;

        // Bootstrap: no state yet means A's current view is the baseline, so
        // B's differing values merge onto it. A keyed array has no agreed rows
        // on this first sync: each side's rows are additions.
        let first_sync = stored.is_none();
        let mut state = stored
            .clone()
            .unwrap_or_else(|| SyncState::new(views.a.clone(), now_ms));

        // TLA+: EchoCheck
        self.echo_checks(entity_type, canonical_id, &views, &mut state).await?;

        // Split diff + resolve.
        let changelog = three_way_diff_split(
            &state.agreed, &state.base_a, &views.a, &state.base_b, &views.b,
        );
        let (merged, blocked, chosen) = if changelog.is_empty() {
            (state.agreed.clone(), Vec::new(), Vec::new())
        } else {
            match self.decide(entity_type, canonical_id, &state.agreed, &changelog, first_sync, now_ms)? {
                Decision::Merged { value, blocked, chosen } => (value, blocked, chosen),
                Decision::Escalated(conflicts) => return Ok(CycleOutcome::Escalated { conflicts }),
            }
        };
        // BlockField: at a blocked path each side keeps its own
        // value (it is not pushed), and its base keeps the old value there,
        // so the next cycle sees the same conflict again.
        let target_a = keep_blocked(&merged, &views.a, &blocked);
        let target_b = keep_blocked(&merged, &views.b, &blocked);
        let base_a = keep_blocked(&views.a, &state.base_a, &blocked);
        let base_b = keep_blocked(&views.b, &state.base_b, &blocked);

        // TLA+: CommitDecision. Bases become what we
        // read; every side that does not hold the decision gets a pending
        // write. A side holds it when it equals the decision, or when it is
        // unchanged, the decision is unchanged and it already held `agreed`
        // in its own (possibly reformatted) form.
        let holds = |view: &Value, target: &Value, base: &Value, held: bool| {
            same(view, target) || (json_equal(&merged, &state.agreed) && same(view, base) && held)
        };
        let holds_a = holds(&views.a, &target_a, &state.base_a, state.holds_agreed_a);
        let holds_b = holds(&views.b, &target_b, &state.base_b, state.holds_agreed_b);
        let mut next = state.clone();
        next.holds_agreed_a = holds_a;
        next.holds_agreed_b = holds_b;
        next.agreed = merged.clone();
        next.base_a = base_a;
        next.base_b = base_b;
        next.version_a = views.ref_a.version.clone();
        next.version_b = views.ref_b.version.clone();
        let push_a =
            (!holds_a).then(|| new_pending(&self.side_a, canonical_id, &target_a, &views.ref_a));
        let push_b =
            (!holds_b).then(|| new_pending(&self.side_b, canonical_id, &target_b, &views.ref_b));
        next.pending_a.extend(push_a.clone());
        next.pending_b.extend(push_b.clone());

        let idle = match &stored {
            Some(old) => same_content(old, &next),
            None => changelog.is_empty() && next.is_settled(),
        };
        // A first cycle stores its state even when idle: without one, the next
        // cycle is a first sync again and brings removed rows back.
        if idle && stored.is_some() {
            return Ok(CycleOutcome::NoOp);
        }
        let expected_seq = stored.as_ref().map(|s| s.seq);
        next.seq = expected_seq.map_or(0, |s| s) + 1;
        next.updated_at_ms = now_ms;
        // Compare-and-swap: if another cycle committed since
        // ReadState, this one lost; it pushes nothing and reports StaleWrite.
        self.ancestor
            .compare_and_put(key.clone(), expected_seq, next.clone())
            .map_err(store_err)?;
        // The reviewer's choices are now in `agreed`: their items are done.
        for path in chosen {
            let done = EscalationKey {
                entity_type: entity_type.into(),
                canonical_id: canonical_id.into(),
                path,
            };
            self.escalation.remove(&done).map_err(|e| SyncError::transient(e.to_string()))?;
        }
        if idle {
            return Ok(CycleOutcome::NoOp);
        }

        // TLA+: PushA / PushB. Both sides are attempted;
        // a failed side keeps its pending write for the next cycle.
        let mut pushed_to = Vec::new();
        // (side, pending, the value the side saved)
        let mut confirmed: Vec<(Side, Pending, Value)> = Vec::new();
        let mut first_err = None;
        for (side, pending) in [(Side::A, push_a), (Side::B, push_b)] {
            let Some(pending) = pending else { continue };
            let result = match side {
                Side::A => push(&self.side_a, entity_type, canonical_id, &views.a, &pending).await,
                Side::B => push(&self.side_b, entity_type, canonical_id, &views.b, &pending).await,
            };
            match result {
                Ok(saved) => {
                    pushed_to.push(self.system_type(side).to_string());
                    confirmed.push((side, pending, saved));
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }

        // TLA+: Confirm: base_x = the value the side
        // saved, clear pending_x, compare-and-swap on our own
        // commit. Skipped if another
        // cycle wrote meanwhile; the next cycle's echo check then confirms
        // via the idempotency key.
        if !confirmed.is_empty() {
            let mut done = next.clone();
            for (side, pending, saved) in confirmed {
                let (base, held, list) = match side {
                    Side::A => (&mut done.base_a, &mut done.holds_agreed_a, &mut done.pending_a),
                    Side::B => (&mut done.base_b, &mut done.holds_agreed_b, &mut done.pending_b),
                };
                *base = keep_blocked(&saved, base, &blocked);
                *held = true;
                list.retain(|p| p.idempotency_key != pending.idempotency_key);
            }
            done.seq += 1;
            match self.ancestor.compare_and_put(key, Some(next.seq), done) {
                Ok(()) | Err(AncestorStoreError::Conflict { .. }) => {}
                Err(e) => return Err(store_err(e)),
            }
        }

        match first_err {
            Some(e) => Err(e),
            None => Ok(CycleOutcome::Synced { pushed_to }),
        }
    }

    async fn echo_checks(
        &self,
        entity_type: &str,
        canonical_id: &str,
        views: &SideViews,
        state: &mut SyncState,
    ) -> Result<(), SyncError> {
        let agreed = state.agreed.clone();
        echo_check(&self.side_a, entity_type, canonical_id, &views.a, &views.ref_a, &agreed,
                   &mut state.base_a, &mut state.holds_agreed_a, &mut state.pending_a).await?;
        echo_check(&self.side_b, entity_type, canonical_id, &views.b, &views.ref_b, &agreed,
                   &mut state.base_b, &mut state.holds_agreed_b, &mut state.pending_b).await
    }

    fn system_type(&self, side: Side) -> &str {
        match side {
            Side::A => self.side_a.system_type(),
            Side::B => self.side_b.system_type(),
        }
    }

    /// Resolve a non-empty changelog against `agreed`, apply Tier-2
    /// invariants, and escalate on any conflict.
    fn decide(
        &self,
        entity_type: &str,
        canonical_id: &str,
        agreed: &Value,
        changelog: &Changelog,
        first_sync: bool,
        now_ms: u64,
    ) -> Result<Decision, SyncError> {
        let ctx = self.merge_context(first_sync);
        let loaded = self.load_policy_override(entity_type)?;
        let policies = loaded.as_ref().unwrap_or(&self.policies);
        let mut resolution = resolve(changelog, policies, &ctx);

        // A reviewer's choice replaces the policy for its path.
        let chosen: Vec<(String, Value)> = self
            .escalation
            .open_for(entity_type, canonical_id)
            .map_err(|e| SyncError::transient(e.to_string()))?
            .into_iter()
            .filter_map(|i| i.resolution.map(|v| (i.conflict.path, v)))
            .collect();
        let is_chosen = |path: &str| chosen.iter().any(|(p, _)| p == path);
        resolution.conflicts.retain(|c| !is_chosen(&c.path));
        resolution.resolved.retain(|(p, _)| !is_chosen(p));
        resolution.resolved.extend(chosen.iter().cloned());
        let chosen: Vec<String> = chosen.into_iter().map(|(p, _)| p).collect();

        if !resolution.is_clean() {
            self.enqueue_escalation(entity_type, canonical_id, resolution.conflicts.clone(), now_ms)?;
            // Storing a state would end the first sync with the conflicted
            // rows unmerged.
            let stays_first_sync = first_sync
                && resolution
                    .conflicts
                    .iter()
                    .any(|c| policies.first_sync_aware_within(&c.path));
            if self.conflict_mode == ConflictMode::BlockEntity || stays_first_sync {
                return Ok(Decision::Escalated(resolution.conflicts));
            }
        }
        // BlockField: conflicted paths are not in `resolved`, so they keep
        // `agreed`.
        let blocked: Vec<String> = resolution.conflicts.iter().map(|c| c.path.clone()).collect();

        let candidate = apply_resolution(agreed, &resolution);

        // Tier-2: post-merge invariants. A Transform rewrites the value;
        // a Reject blocks the cycle — the Tier-1 result was structurally
        // valid but violated a rule about entity state.
        match self.invariants.apply(agreed, &candidate) {
            InvariantOutcome::Pass => Ok(Decision::Merged { value: candidate, blocked, chosen }),
            InvariantOutcome::Transform(v) => Ok(Decision::Merged { value: v, blocked, chosen }),
            InvariantOutcome::Reject { reason } => {
                let conflicts = vec![invariant_conflict(reason, agreed, &candidate)];
                self.enqueue_escalation(entity_type, canonical_id, conflicts.clone(), now_ms)?;
                Ok(Decision::Escalated(conflicts))
            }
        }
    }

    fn merge_context(&self, first_sync: bool) -> MergeContext {
        MergeContext {
            first_sync,
            ..MergeContext::new(self.side_a.system_type(), self.side_b.system_type())
        }
    }

    /// Fresh policy map from `policy_store` for this cycle, or `None` if
    /// no store is configured — callers fall back to `self.policies`. The
    /// store fully replaces the static map; there is no merge between the
    /// two, and nothing is cached across cycles.
    fn load_policy_override(&self, entity_type: &str) -> Result<Option<PolicyMap>, SyncError> {
        match &self.policy_store {
            Some(store) => Ok(Some(
                store
                    .load(entity_type)
                    .map_err(|e| SyncError::transient(e.to_string()))?,
            )),
            None => Ok(None),
        }
    }

    fn enqueue_escalation(
        &self,
        entity_type: &str,
        canonical_id: &str,
        conflicts: Vec<UnresolvedConflict>,
        now_ms: u64,
    ) -> Result<(), SyncError> {
        // One item per path; the same conflict seen again is not added twice.
        for conflict in conflicts {
            self.escalation
                .upsert(EscalationItem::new(entity_type, canonical_id, conflict, now_ms))
                .map_err(|e| SyncError::transient(e.to_string()))?;
        }
        Ok(())
    }

    /// Shadow mode — reports what a cycle would do without writing anywhere.
    pub async fn run_shadow(
        &self,
        entity_type: &str,
        canonical_id: &str,
    ) -> Result<ShadowReport, SyncError> {
        let key = AncestorKey::new(entity_type, canonical_id);
        let stored = self.ancestor.get(&key).map_err(store_err)?;
        let views = self.read_sides(entity_type, canonical_id).await?;
        let first_sync = stored.is_none();
        let mut state = stored.unwrap_or_else(|| SyncState::new(views.a.clone(), 0));
        self.echo_checks(entity_type, canonical_id, &views, &mut state).await?;
        let changelog = three_way_diff_split(
            &state.agreed, &state.base_a, &views.a, &state.base_b, &views.b,
        );

        if changelog.is_empty() {
            return Ok(ShadowReport {
                changelog,
                resolution: Resolution::default(),
                would_write: None,
            });
        }

        let ctx = self.merge_context(first_sync);
        let loaded = self.load_policy_override(entity_type)?;
        let resolution = resolve(&changelog, loaded.as_ref().unwrap_or(&self.policies), &ctx);

        let would_write = if resolution.is_clean() {
            Some(apply_resolution(&state.agreed, &resolution))
        } else {
            None
        };

        Ok(ShadowReport {
            changelog,
            resolution,
            would_write,
        })
    }

    async fn read_sides(
        &self,
        entity_type: &str,
        canonical_id: &str,
    ) -> Result<SideViews, SyncError> {
        let ref_a = self
            .side_a
            .find_by_canonical_id(entity_type, canonical_id)
            .await?
            .ok_or_else(|| {
                SyncError::transient(format!(
                    "entity {canonical_id} not found on {}",
                    self.side_a.system_type()
                ))
            })?;
        let ref_b = self
            .side_b
            .find_by_canonical_id(entity_type, canonical_id)
            .await?
            .ok_or_else(|| {
                SyncError::transient(format!(
                    "entity {canonical_id} not found on {}",
                    self.side_b.system_type()
                ))
            })?;

        let (a, ref_a) = self.side_a.fetch(entity_type, &ref_a).await?;
        let (b, ref_b) = self.side_b.fetch(entity_type, &ref_b).await?;
        Ok(SideViews { a, b, ref_a, ref_b })
    }
}

#[derive(Debug, Clone, Copy)]
enum Side {
    A,
    B,
}

enum Decision {
    /// `blocked`: conflicted paths left at `agreed` (BlockField).
    /// `chosen`: paths set from a reviewer's choice.
    Merged { value: Value, blocked: Vec<String>, chosen: Vec<String> },
    Escalated(Vec<UnresolvedConflict>),
}

/// `into` with the value of `from` at each blocked path.
fn keep_blocked(into: &Value, from: &Value, blocked: &[String]) -> Value {
    let mut out = into.clone();
    for path in blocked {
        set_at_path(&mut out, path, get_at_path(from, path));
    }
    out
}

struct SideViews {
    a: Value,
    b: Value,
    ref_a: ExternalRef,
    ref_b: ExternalRef,
}

/// A lost compare-and-swap means another actor moved first: StaleWrite
/// (restart the cycle). Anything else is a transient backend failure.
fn store_err(e: AncestorStoreError) -> SyncError {
    match e {
        AncestorStoreError::Conflict { .. } => SyncError::stale("sync_state", None, e.to_string()),
        AncestorStoreError::Backend(_)
        | AncestorStoreError::LeaseLost(_)
        | AncestorStoreError::Unsupported(_) => SyncError::transient(e.to_string()),
    }
}

/// "This cycle changes nothing": same decision, bases and pending writes.
/// Recorded versions alone do not justify a write.
pub(crate) fn same_content(old: &SyncState, new: &SyncState) -> bool {
    old.agreed == new.agreed
        && old.base_a == new.base_a
        && old.base_b == new.base_b
        && old.pending_a == new.pending_a
        && old.pending_b == new.pending_b
        && old.holds_agreed_a == new.holds_agreed_a
        && old.holds_agreed_b == new.holds_agreed_b
}

/// The write a side needs: the full merged value, asserting the version just read.
pub(crate) fn new_pending<P: SystemPort + ?Sized>(
    side: &P,
    canonical_id: &str,
    merged: &Value,
    fresh: &ExternalRef,
) -> Pending {
    let expect_version = fresh.version.clone();
    Pending {
        value: merged.clone(),
        idempotency_key: idempotency_key(
            canonical_id,
            side.system_type(),
            "upsert",
            expect_version.as_deref(),
            merged,
        ),
        expect_version,
    }
}

/// No write needed ([`write_list`]: `5` equals `5.0`), so a
/// side with nothing to write is not pushed again.
pub(crate) fn same(x: &Value, y: &Value) -> bool {
    write_list(x, y).is_empty()
}

/// Push a pending write. Sends only the paths where the side (as read,
/// `view`) differs from the decision, unless the side wants
/// whole documents. Returns the value the side saved: the confirmed value
/// when the side reports it, else `normalize` of the decision.
async fn push<P: SystemPort>(
    side: &P,
    entity_type: &str,
    canonical_id: &str,
    view: &Value,
    pending: &Pending,
) -> Result<Value, SyncError> {
    let payload = payload_for(side, view, &pending.value);
    let out = side
        .upsert(
            entity_type,
            canonical_id,
            &payload,
            pending.expect_version.as_deref(),
            &pending.idempotency_key,
        )
        .await?;
    Ok(out.confirmed.unwrap_or_else(|| side.normalize(&pending.value)))
}

/// What to send a side: only the paths where it (as read)
/// differs from `value`, unless it wants whole documents. A root-level
/// difference (a side that is not an object) has no path to patch; send
/// the whole document.
pub(crate) fn payload_for<P: SystemPort + ?Sized>(side: &P, view: &Value, value: &Value) -> UpsertPayload {
    let changes = write_list(view, value);
    if side.wants_full_document() || changes.iter().any(|(p, _)| p.is_empty()) {
        UpsertPayload::Full(value.clone())
    } else {
        UpsertPayload::Patch(changes)
    }
}

/// The echo check, as model-checked in `spec/tla/SyncCycle.tla`.
///
/// For each pending write to this side:
/// - the side reports the key applied (or, when it cannot tell, the side
///   now equals the pushed value as the side would save it): the write
///   landed, so the base moves to that saved value;
/// - it did not land and the side's version still equals the version the
///   write asserted: it may still land, keep it;
/// - otherwise it can never land: drop it.
pub(crate) async fn echo_check<P: SystemPort + ?Sized>(
    side: &P,
    entity_type: &str,
    canonical_id: &str,
    view: &Value,
    fresh: &ExternalRef,
    agreed: &Value,
    base: &mut Value,
    holds_agreed: &mut bool,
    pending: &mut Vec<Pending>,
) -> Result<(), SyncError> {
    let mut kept = Vec::new();
    for p in pending.drain(..) {
        let saved = side.normalize(&p.value);
        let landed = match side
            .was_applied(entity_type, canonical_id, &p.idempotency_key)
            .await?
        {
            Some(applied) => applied,
            // Best effort (see SystemPort::was_applied).
            None => same(view, &saved),
        };
        if landed {
            *holds_agreed = json_equal(&p.value, agreed);
            *base = saved;
        } else if fresh.version.is_some() && fresh.version == p.expect_version {
            kept.push(p);
        }
    }
    *pending = kept;
    Ok(())
}

/// Wall-clock helper for tests that don't care about determinism. Real
/// callers should supply their own timestamps.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}


/// Start from the ancestor and overlay every `(path, value)` resolved by the
/// policies. Paths are dotted object keys (matching the three-way diff's
/// output). Intermediate objects are created when missing so resolutions
/// onto previously-unset nested fields work.
pub(crate) fn apply_resolution(base: &Value, resolution: &Resolution) -> Value {
    let mut out = base.clone();
    for (path, value) in &resolution.resolved {
        crate::domain::json_path::set_at_path(&mut out, path, value.clone());
    }
    out
}

/// Build the synthetic conflict that represents a Tier-2 invariant rejection.
fn invariant_conflict(
    reason: String,
    ancestor_view: &Value,
    candidate: &Value,
) -> UnresolvedConflict {
    UnresolvedConflict {
        path: String::new(),
        reason,
        class: crate::application::policy::ConflictClass::InvariantViolation,
        change: crate::domain::diff::FieldChange {
            path: String::new(),
            old_value: ancestor_view.clone(),
            new_from_a: Some(candidate.clone()),
            new_from_b: None,
            source: crate::domain::diff::ChangeSource::Both,
            base_from_a: None,
            base_from_b: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // set_at_path primitives are tested in crate::domain::json_path; this
    // module tests only the orchestrator-specific overlay logic.

    #[test]
    fn apply_resolution_overlays_multiple_paths() {
        let base = json!({"price": 10, "qty": 5});
        let res = Resolution {
            resolved: vec![
                ("price".into(), json!(20)),
                ("qty".into(), json!(8.0)),
            ],
            conflicts: vec![],
        };
        assert_eq!(
            apply_resolution(&base, &res),
            json!({"price": 20, "qty": 8.0})
        );
    }

    #[test]
    fn apply_resolution_is_a_noop_on_empty_resolution() {
        let base = json!({"price": 10});
        let res = Resolution::default();
        assert_eq!(apply_resolution(&base, &res), base);
    }

    #[test]
    fn apply_resolution_creates_nested_paths() {
        let base = json!({});
        let res = Resolution {
            resolved: vec![("pricing.amount".into(), json!(42))],
            conflicts: vec![],
        };
        assert_eq!(
            apply_resolution(&base, &res),
            json!({"pricing": {"amount": 42}})
        );
    }

    // -- policy_store seam ---------------------------------------------
    // Minimal stubs (never invoked) so an Orchestrator can be constructed
    // without depending on the adapters layer.

    use crate::ports::policy_store::PolicyStoreError;

    struct StubSystem;
    #[async_trait::async_trait]
    impl SystemPort for StubSystem {
        fn system_type(&self) -> &str {
            "stub"
        }
        async fn fetch(
            &self,
            _entity_type: &str,
            _ext: &ExternalRef,
        ) -> Result<(Value, ExternalRef), SyncError> {
            unimplemented!("not exercised by load_policy_override tests")
        }
        async fn find_by_canonical_id(
            &self,
            _entity_type: &str,
            _canonical_id: &str,
        ) -> Result<Option<ExternalRef>, SyncError> {
            unimplemented!("not exercised by load_policy_override tests")
        }
        async fn upsert(
            &self,
            _entity_type: &str,
            _canonical_id: &str,
            _canonical: &crate::ports::system::UpsertPayload,
            _expect_version: Option<&str>,
            _idempotency_key: &[u8; 32],
        ) -> Result<crate::ports::system::UpsertOutcome, SyncError> {
            unimplemented!("not exercised by load_policy_override tests")
        }
    }

    struct StubAncestor;
    impl AncestorStore for StubAncestor {
        fn get(&self, _key: &AncestorKey) -> Result<Option<SyncState>, AncestorStoreError> {
            unimplemented!()
        }
        fn compare_and_put(
            &self,
            _key: AncestorKey,
            _expected_seq: Option<u64>,
            _entry: SyncState,
        ) -> Result<(), AncestorStoreError> {
            unimplemented!()
        }
    }

    struct StubPolicyStore;
    impl PolicyStore for StubPolicyStore {
        fn load(&self, entity_type: &str) -> Result<PolicyMap, PolicyStoreError> {
            Ok(PolicyMap::new().with_default(Box::new(OwnedBy::new(entity_type))))
        }
    }

    fn build_orchestrator() -> Orchestrator<StubSystem, StubSystem> {
        Orchestrator::new(
            StubSystem,
            StubSystem,
            Arc::new(StubAncestor),
            PolicyMap::new(),
            Arc::new(crate::adapters::in_memory_escalation::InMemoryEscalationQueue::new()),
        ).unwrap()
    }

    #[test]
    fn load_policy_override_is_none_without_a_configured_store() {
        let orch = build_orchestrator();
        assert!(
            orch.load_policy_override("purchase_order")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn load_policy_override_loads_from_the_store_when_configured() {
        let orch = build_orchestrator().with_policy_store(Arc::new(StubPolicyStore));
        assert!(
            orch.load_policy_override("purchase_order")
                .unwrap()
                .is_some()
        );
    }
}
