//! `SystemPort` — the seam between the orchestrator and any single external
//! system.
//!
//! Every system (ERP, internal service, third-party API) implements the same
//! trait. Code above the port never branches on system identity; per-system
//! quirks are hidden inside the adapter.
//!
//! # Canonical-only
//!
//! The trait deals exclusively in canonical JSON values. Bidirectional
//! transformation (external shape ↔ canonical) is the adapter's private
//! concern. This keeps the orchestrator format-agnostic.
//!
//! # Optimistic concurrency
//!
//! Every [`SystemPort::upsert`] takes an `expect_version`. If the external
//! system moved since the orchestrator last fetched, the adapter returns
//! [`SyncError::StaleWrite`] and the cycle restarts. Only a check the
//! system makes atomically with the write is safe
//! ([`ConditionalWrites::Strong`]). A read-before-write check in the adapter
//! is best effort ([`ConditionalWrites::Weak`]): another writer can land
//! between the read and the write. Declare what the system really does in
//! [`SystemPort::capabilities`] (plan § 1.7).
//!
//! # Idempotency
//!
//! Every upsert takes a deterministic 32-byte idempotency key
//! (see [`crate::idempotency`]). Adapters must forward it to the external
//! system's idempotency mechanism when supported, or maintain their own
//! dedup table when not.

use crate::domain::error::SyncError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Identifies an entity in an external system.
///
/// `version` is whatever the external system uses to detect concurrent
/// modifications — a revision number, an HTTP ETag, a commit hash. It's
/// opaque to the orchestrator; only the adapter knows how to compare them.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ExternalRef {
    pub system: String,
    pub external_id: String,
    pub version: Option<String>,
}

impl ExternalRef {
    pub fn new(
        system: impl Into<String>,
        external_id: impl Into<String>,
        version: Option<String>,
    ) -> Self {
        Self {
            system: system.into(),
            external_id: external_id.into(),
            version,
        }
    }
}

/// The adapter trait. Implementors are expected to be cheap to clone
/// (usually `Arc<Inner>`) so the orchestrator can hold one across cycles.
/// What [`SystemPort::upsert`] writes (plan § 1.6).
#[derive(Debug, Clone, PartialEq)]
pub enum UpsertPayload {
    /// The whole canonical document. Sent only to adapters that declare
    /// [`SystemPort::wants_full_document`].
    Full(Value),
    /// Only the dotted paths where the side differs from the decision,
    /// with their new values. Fields the push does not name are left alone,
    /// so a concurrent edit to them survives even without conditional writes.
    Patch(Vec<(String, Value)>),
}

impl UpsertPayload {
    /// The document after applying this payload onto `current`: `Full`
    /// replaces it; `Patch` sets each path.
    pub fn apply_to(&self, current: &Value) -> Value {
        match self {
            UpsertPayload::Full(v) => v.clone(),
            UpsertPayload::Patch(changes) => {
                let mut out = current.clone();
                for (path, value) in changes {
                    crate::domain::json_path::set_at_path(&mut out, path, value.clone());
                }
                out
            }
        }
    }
}

/// How a system enforces `expect_version` on writes (plan § 1.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionalWrites {
    /// The system rejects a stale version atomically with the write (ETag /
    /// `If-Match`, a `rev` field, a version column checked in one
    /// statement).
    Strong,
    /// The adapter reads the version, then writes: best effort. Another
    /// writer can land in between.
    Weak,
    /// `expect_version` is ignored.
    None,
}

/// What a system supports. See [`SystemPort::capabilities`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub conditional_writes: ConditionalWrites,
}

/// Result of [`SystemPort::upsert`] (plan § 1.4).
#[derive(Debug, Clone, PartialEq)]
pub struct UpsertOutcome {
    /// The ref after the write, with the post-write version.
    pub ext_ref: ExternalRef,
    /// The record as saved, in canonical form, when the system returns it.
    /// Systems reformat values (trim, round); the orchestrator stores this
    /// as the side's base so the reformatting is not seen as a user edit.
    /// `None`: the orchestrator uses [`SystemPort::normalize`] of the sent
    /// value instead.
    pub confirmed: Option<Value>,
}

impl UpsertOutcome {
    /// Outcome without a confirmed value.
    pub fn new(ext_ref: ExternalRef) -> Self {
        Self { ext_ref, confirmed: None }
    }
}

#[async_trait]
pub trait SystemPort: Send + Sync {
    /// Stable identifier for this system — used in logs, policy contexts,
    /// and `ExternalRef::system`.
    fn system_type(&self) -> &str;

    /// Fetch the current canonical view for the given external ref.
    async fn fetch(
        &self,
        entity_type: &str,
        ext: &ExternalRef,
    ) -> Result<(Value, ExternalRef), SyncError>;

    /// Reverse lookup: find the external ref for a canonical id.
    ///
    /// This is the "findByCanonicalId" method whose absence causes most of
    /// the duplicate-record class of bugs — when a webhook fires mid-cycle
    /// and the adapter can't tell whether the entity already exists
    /// externally, it creates a second record.
    async fn find_by_canonical_id(
        &self,
        entity_type: &str,
        canonical_id: &str,
    ) -> Result<Option<ExternalRef>, SyncError>;

    /// Upsert canonical state. Returns the new [`ExternalRef`] (with the
    /// post-write version) and, when the system reports it, the saved
    /// record in canonical form ([`UpsertOutcome::confirmed`]). The `idempotency_key` is supplied by the
    /// orchestrator via [`crate::domain::idempotency::idempotency_key`].
    ///
    /// `expect_version` is the orchestrator's assertion about the version it
    /// last saw. When it mismatches, adapters MUST return
    /// [`SyncError::StaleWrite`] rather than silently overwriting.
    async fn upsert(
        &self,
        entity_type: &str,
        canonical_id: &str,
        payload: &UpsertPayload,
        expect_version: Option<&str>,
        idempotency_key: &[u8; 32],
    ) -> Result<UpsertOutcome, SyncError>;

    /// What this system supports. Default: no conditional writes. The
    /// orchestrator refuses a shared (non-`OwnedBy`) field unless both
    /// sides are [`ConditionalWrites::Strong`] (plan § 1.7).
    fn capabilities(&self) -> Capabilities {
        Capabilities { conditional_writes: ConditionalWrites::None }
    }

    /// True when this system can only write whole documents; the
    /// orchestrator then sends [`UpsertPayload::Full`]. Default: patches.
    fn wants_full_document(&self) -> bool {
        false
    }

    /// The canonical value this system would save for `value` (plan § 1.4).
    /// Used when `upsert` returns no confirmed value. Default: identity.
    fn normalize(&self, value: &Value) -> Value {
        value.clone()
    }

    /// Whether an earlier upsert carrying `idempotency_key` was applied.
    ///
    /// The orchestrator calls this for writes whose outcome it does not
    /// know (a failed push, a lost response). `Some(true)` / `Some(false)`
    /// is an exact answer. `None` (the default) means the system cannot
    /// tell; the orchestrator then falls back to comparing the side's
    /// current value with the pushed value, which is **best effort**: a
    /// user edit that happens to equal the pushed value is mistaken for
    /// the write (see `spec/tla/README.md`, `SyncCycle_EchoValue`).
    async fn was_applied(
        &self,
        _entity_type: &str,
        _canonical_id: &str,
        _idempotency_key: &[u8; 32],
    ) -> Result<Option<bool>, SyncError> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_ref_basics() {
        let r = ExternalRef::new("netsuite", "PO-42", Some("v7".into()));
        assert_eq!(r.system, "netsuite");
        assert_eq!(r.external_id, "PO-42");
        assert_eq!(r.version.as_deref(), Some("v7"));
    }
}
