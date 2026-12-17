//! `EscalationQueue` port — where unresolved conflicts go for human review.
//!
//! App.md § 03 is explicit: ~5% of conflicts cannot be auto-resolved, and
//! throwing them away (or silently picking a winner) is worse than not
//! reconciling at all. The orchestrator routes these to an
//! [`EscalationQueue`] with full provenance so a reviewer can see
//! *exactly* what each side claimed and choose.
//!
//! This module defines the interface only. Concrete queues live in
//! [`crate::adapters`] — an in-memory reference impl is available at
//! [`crate::adapters::in_memory_escalation::InMemoryEscalationQueue`].

use crate::application::policy::UnresolvedConflict;
use crate::domain::idempotency::idempotency_key;
use serde_json::{Value, json};

/// Identifies one escalation: one conflicted path of one entity (plan § 1.8).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EscalationKey {
    pub entity_type: String,
    pub canonical_id: String,
    pub path: String,
}

/// One pending escalation: one conflicted path, with the full
/// [`UnresolvedConflict`] so the reviewer can see what each side claimed.
#[derive(Debug, Clone, PartialEq)]
pub struct EscalationItem {
    pub entity_type: String,
    pub canonical_id: String,
    pub conflict: UnresolvedConflict,
    /// Hash of the conflicting values (base, A, B). The same conflict seen
    /// again has the same hash, so [`EscalationQueue::upsert`] keeps one item.
    pub values_hash: [u8; 32],
    /// The value a reviewer chose ([`EscalationQueue::resolve`]). The next
    /// cycle writes it to both sides, then removes the item.
    pub resolution: Option<Value>,
    pub created_at_ms: u64,
}

impl EscalationItem {
    pub fn new(
        entity_type: impl Into<String>,
        canonical_id: impl Into<String>,
        conflict: UnresolvedConflict,
        created_at_ms: u64,
    ) -> Self {
        let c = &conflict.change;
        let values = json!([c.old_value, c.new_from_a, c.new_from_b]);
        let values_hash = idempotency_key(&conflict.path, "escalation", "conflict", None, &values);
        Self {
            entity_type: entity_type.into(),
            canonical_id: canonical_id.into(),
            conflict,
            values_hash,
            resolution: None,
            created_at_ms,
        }
    }

    pub fn key(&self) -> EscalationKey {
        EscalationKey {
            entity_type: self.entity_type.clone(),
            canonical_id: self.canonical_id.clone(),
            path: self.conflict.path.clone(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EscalationError {
    #[error("escalation queue backend failure: {0}")]
    Backend(String),
    #[error("no escalation for {0:?}")]
    NotFound(EscalationKey),
}

/// Unresolved conflicts, at most one item per [`EscalationKey`].
pub trait EscalationQueue: Send + Sync {
    /// Insert `item`. If an item with the same key exists: keep it when its
    /// `values_hash` is the same (the same conflict, seen again), else
    /// replace it (the conflicting values changed).
    fn upsert(&self, item: EscalationItem) -> Result<(), EscalationError>;
    fn len(&self) -> usize;
    /// The items of one entity.
    fn open_for(
        &self,
        entity_type: &str,
        canonical_id: &str,
    ) -> Result<Vec<EscalationItem>, EscalationError>;
    /// Record the value a reviewer chose for `key`.
    fn resolve(&self, key: &EscalationKey, chosen: Value) -> Result<(), EscalationError>;
    /// Remove the item for `key`, if any.
    fn remove(&self, key: &EscalationKey) -> Result<(), EscalationError>;
}
