//! `AncestorStore` port — trait + shared types.
//!
//! The store holds one [`SyncState`] per entity (plan § 1.2): the last
//! merged decision (`agreed`), the last value of each side already
//! reflected in it (`base_a`, `base_b`), and the writes decided but not yet
//! confirmed on each side (`pending_a`, `pending_b`). A single shared
//! ancestor cannot record that one side's change was merged while the push
//! to the other side failed; that is what made a retry double-apply
//! Additive and Append changes.
//!
//! This module defines the interface only. Concrete stores live in
//! [`crate::adapters`] — an in-memory reference impl is available at
//! [`crate::adapters::in_memory_ancestor::InMemoryAncestorStore`].

use serde::{Deserialize, Serialize};
use crate::ports::batch_system::Cursor;
use serde_json::Value;

/// Composite key for a sync state.
///
/// `entity_type` keeps different canonical shapes in the same store from
/// colliding (e.g. a `PurchaseOrder` with the same id as an `InventoryItem`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AncestorKey {
    pub entity_type: String,
    pub canonical_id: String,
}

impl AncestorKey {
    pub fn new(entity_type: impl Into<String>, canonical_id: impl Into<String>) -> Self {
        Self {
            entity_type: entity_type.into(),
            canonical_id: canonical_id.into(),
        }
    }
}

/// A write decided by a cycle but not yet confirmed on its target side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    /// The canonical value pushed to the side.
    pub value: Value,
    /// Key the push carried. The next cycle asks the side whether it was
    /// applied ([`crate::ports::system::SystemPort::was_applied`]).
    #[serde(with = "hex32")]
    pub idempotency_key: [u8; 32],
    /// The version the push asserted. Once the side's version moves past
    /// it without the key having been applied, the write can never land
    /// (on an adapter that enforces versions) and is dropped.
    pub expect_version: Option<String>,
}

/// Per-entity sync state (plan § 1.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncState {
    /// The last merged decision.
    pub agreed: Value,
    /// The last A value already reflected in `agreed`.
    pub base_a: Value,
    /// The last B value already reflected in `agreed`.
    pub base_b: Value,
    /// Writes to A decided but not confirmed. More than one can be
    /// outstanding when a write's outcome is unknown (lost response, or a
    /// concurrent runner) — see `spec/tla/README.md`.
    #[serde(default)]
    pub pending_a: Vec<Pending>,
    #[serde(default)]
    pub pending_b: Vec<Pending>,
    /// True when `base_a` is A's own form of `agreed` (A holds the decision,
    /// possibly reformatted, plan § 1.4). An unchanged side that holds
    /// `agreed` is not pushed again. Missing in older files: `false`, which
    /// costs at most one extra push.
    #[serde(default)]
    pub holds_agreed_a: bool,
    #[serde(default)]
    pub holds_agreed_b: bool,
    /// Versions of A and B observed when this state was written.
    #[serde(default)]
    pub version_a: Option<String>,
    #[serde(default)]
    pub version_b: Option<String>,
    /// Incremented on every write. Used by compare-and-swap (plan § 1.3).
    #[serde(default)]
    pub seq: u64,
    /// Milliseconds since unix epoch. The caller supplies this so tests and
    /// deterministic replays can seed fixed timestamps.
    pub updated_at_ms: u64,
}

impl SyncState {
    /// A state where both sides are known to hold `agreed`, nothing pending.
    /// This is also how a pre-0.2 ancestor entry migrates.
    pub fn new(agreed: Value, updated_at_ms: u64) -> Self {
        Self {
            base_a: agreed.clone(),
            base_b: agreed.clone(),
            agreed,
            pending_a: Vec::new(),
            pending_b: Vec::new(),
            holds_agreed_a: true,
            holds_agreed_b: true,
            version_a: None,
            version_b: None,
            seq: 0,
            updated_at_ms,
        }
    }

    /// True when both sides are known to hold `agreed` and nothing is pending.
    pub fn is_settled(&self) -> bool {
        self.base_a == self.agreed
            && self.base_b == self.agreed
            && self.pending_a.is_empty()
            && self.pending_b.is_empty()
    }
}

/// The pre-0.2 ancestor shape, kept only so stores can read and migrate old
/// data: it becomes `agreed = base_a = base_b = canonical`, no pending,
/// `seq = 0`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LegacyAncestorEntry {
    pub canonical: Value,
    pub updated_at_ms: u64,
}

impl From<LegacyAncestorEntry> for SyncState {
    fn from(old: LegacyAncestorEntry) -> Self {
        SyncState::new(old.canonical, old.updated_at_ms)
    }
}

/// Serde for `[u8; 32]` as 64 lowercase hex chars (readable on disk, and
/// identical to what the TypeScript store writes).
mod hex32 {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(bytes: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        s.serialize_str(&hex)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        let hex = String::deserialize(d)?;
        if hex.len() != 64 || !hex.is_ascii() {
            return Err(D::Error::custom("idempotency_key must be 64 hex chars"));
        }
        let mut out = [0u8; 32];
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(D::Error::custom)?;
        }
        Ok(out)
    }
}

/// Errors the store may raise. Kept narrow on purpose — real persistence
/// adapters can wrap I/O failures as
/// [`crate::domain::error::SyncError::Transient`].
#[derive(Debug, thiserror::Error)]
pub enum AncestorStoreError {
    #[error("ancestor store backend failure: {0}")]
    Backend(String),

    /// [`AncestorStore::compare_and_put`] found a different `seq` than the
    /// caller expected (`None` = missing). Another writer got there first;
    /// re-read and retry.
    #[error("sync state changed concurrently (expected seq {expected:?}, found {actual:?})")]
    Conflict {
        expected: Option<u64>,
        actual: Option<u64>,
    },

    /// The writer's [`Fence`] no longer matches the live lease: another
    /// runner took over (plan § 3.4).
    #[error("lease '{0}' is no longer held by this runner")]
    LeaseLost(String),

    /// The store does not implement this optional method.
    #[error("not supported by this store: {0}")]
    Unsupported(String),
}

/// A batch runner's proof that it holds the lease `name` (plan § 3.4). A
/// commit with a fence succeeds only while that lease is live and its token
/// is still `token` (`spec/tla/BatchLease.tla`, `FenceCheck = "Current"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fence {
    pub name: String,
    pub token: u64,
    /// The caller's clock, to judge whether the lease has expired.
    pub now_ms: u64,
}

/// A store's lease row (`BatchLease.tla`: `lease`). On disk:
/// `{"token":N,"expires_at_ms":N}`, shared with the TypeScript store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseRow {
    pub token: u64,
    pub expires_at_ms: u64,
}

/// Whether `fence` matches the live lease `row`.
pub fn fence_ok(row: Option<&LeaseRow>, fence: &Fence) -> bool {
    row.is_some_and(|r| r.token == fence.token && r.expires_at_ms > fence.now_ms)
}

/// One write of [`AncestorStore::compare_and_put_many`].
#[derive(Debug, Clone, PartialEq)]
pub struct CasEntry {
    pub key: AncestorKey,
    pub expected_seq: Option<u64>,
    pub state: SyncState,
}

/// Where a batch run resumes (plan § 3.1 step 6): each side's listing
/// cursor, and the records the last run left pending or failed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Checkpoint {
    pub a: Option<Cursor>,
    pub b: Option<Cursor>,
    pub retry: Vec<String>,
}

/// A record's link between the sides (plan § 3.3). `PendingCreateX`: a
/// create on side X was started and may have landed. `Deleted`: a
/// tombstone; the record is never re-created from the surviving side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkStatus {
    PendingCreateA,
    PendingCreateB,
    Linked,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub a_id: Option<String>,
    pub b_id: Option<String>,
    pub status: LinkStatus,
    /// Bumped by every write; [`AncestorStore::compare_and_put_links`]
    /// checks it.
    pub seq: u64,
}

/// One write of [`AncestorStore::compare_and_put_links`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkEntry {
    pub key: AncestorKey,
    pub expected_seq: Option<u64>,
    pub link: Link,
}

fn unsupported<T>(what: &str) -> Result<T, AncestorStoreError> {
    Err(AncestorStoreError::Unsupported(what.into()))
}

/// Read/write interface for sync states. Synchronous — persistence adapters
/// that need I/O should either use blocking calls or wrap an async runtime.
pub trait AncestorStore: Send + Sync {
    fn get(&self, key: &AncestorKey) -> Result<Option<SyncState>, AncestorStoreError>;

    /// Write `state` only if the stored state's `seq` equals `expected_seq`
    /// (`None` = the key must not exist). Otherwise write nothing and return
    /// [`AncestorStoreError::Conflict`]. The check and the write are atomic
    /// with respect to other `compare_and_put` calls on the same key (plan
    /// § 1.3). The store does not change `state.seq`; the caller sets it.
    fn compare_and_put(
        &self,
        key: AncestorKey,
        expected_seq: Option<u64>,
        state: SyncState,
    ) -> Result<(), AncestorStoreError>;

    // ---- Batch (plan § 3.1, § 3.4). The batch orchestrator needs these;
    // the defaults loop over the single-record calls or are unsupported. ----

    /// One result per key, in order.
    fn get_many(&self, keys: &[AncestorKey]) -> Result<Vec<Option<SyncState>>, AncestorStoreError> {
        keys.iter().map(|k| self.get(k)).collect()
    }

    /// [`Self::compare_and_put`] for each entry; one result per entry, in
    /// order. With a `fence`, returns [`AncestorStoreError::LeaseLost`] and
    /// writes nothing unless the fence's lease is live and its token is
    /// current; the check and the writes are atomic.
    fn compare_and_put_many(
        &self,
        entries: Vec<CasEntry>,
        fence: Option<&Fence>,
    ) -> Result<Vec<Result<(), AncestorStoreError>>, AncestorStoreError> {
        if fence.is_some() {
            return unsupported("fenced compare_and_put_many");
        }
        Ok(entries.into_iter().map(|e| self.compare_and_put(e.key, e.expected_seq, e.state)).collect())
    }

    /// Take the lease `name` if it is free or expired. Returns a fencing
    /// token that increases with every grant, or `None` while another
    /// runner holds it.
    fn acquire_lease(&self, _name: &str, _ttl_ms: u64, _now_ms: u64) -> Result<Option<u64>, AncestorStoreError> {
        unsupported("leases")
    }

    /// Extend the lease if `token` still holds it; `false` if it was lost.
    fn renew_lease(&self, _name: &str, _token: u64, _ttl_ms: u64, _now_ms: u64) -> Result<bool, AncestorStoreError> {
        unsupported("leases")
    }

    /// Give the lease up early if `token` still holds it.
    fn release_lease(&self, _name: &str, _token: u64) -> Result<(), AncestorStoreError> {
        unsupported("leases")
    }

    fn get_checkpoint(&self, _name: &str) -> Result<Option<Checkpoint>, AncestorStoreError> {
        unsupported("checkpoints")
    }

    /// Save the checkpoint; [`AncestorStoreError::LeaseLost`] unless
    /// `fence` is current.
    fn put_checkpoint(&self, _name: &str, _checkpoint: &Checkpoint, _fence: &Fence) -> Result<(), AncestorStoreError> {
        unsupported("checkpoints")
    }

    /// One link per key, in order (plan § 3.3).
    fn get_links(&self, _keys: &[AncestorKey]) -> Result<Vec<Option<Link>>, AncestorStoreError> {
        unsupported("links")
    }

    /// Like [`Self::compare_and_put_many`] for links: positional, fenced,
    /// compare-and-swap on `seq`.
    fn compare_and_put_links(
        &self,
        _entries: Vec<LinkEntry>,
        _fence: &Fence,
    ) -> Result<Vec<Result<(), AncestorStoreError>>, AncestorStoreError> {
        unsupported("links")
    }
}
