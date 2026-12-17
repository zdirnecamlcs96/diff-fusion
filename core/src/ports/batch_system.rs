//! `BatchSystemPort` — optional bulk operations on top of [`SystemPort`]
//! (plan § 2.1).
//!
//! Rules every implementation follows (plan § 2.2):
//! - Results are positional: `results[i]` belongs to `inputs[i]`.
//! - One item's failure never fails the call; it becomes that item's `Err`.
//! - A vendor-wide error (auth, 429) returns the same `Err` for every item,
//!   with [`SyncError::RateLimited`] when the vendor gives a retry time.
//! - The cursor is taken at the START of a read, so records changed during
//!   the read are listed again next time.
//!
//! Default methods loop over the single-record [`SystemPort`] methods, so
//! any adapter works through [`Batched`]. `list_changed_since` defaults to
//! [`SyncError::Unsupported`]; callers then pass an explicit id list.

use crate::domain::error::SyncError;
use crate::ports::system::{
    Capabilities, ExternalRef, SystemPort, UpsertOutcome, UpsertPayload,
};
use async_trait::async_trait;
use serde_json::Value;

/// A record as read in bulk.
#[derive(Debug, Clone, PartialEq)]
pub struct FetchedRecord {
    /// `None` when the system does not know the record's canonical id.
    pub canonical_id: Option<String>,
    pub canonical: Value,
    pub ext_ref: ExternalRef,
    /// A listing reports a deleted record with `deleted: true` (plan § 3.3).
    pub deleted: bool,
}

/// Where a listing resumes. Opaque to callers; store it between runs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Cursor {
    pub opaque: String,
    /// When the read this cursor belongs to began.
    pub read_started_at_ms: u64,
}

/// One page of a listing.
#[derive(Debug, Clone, PartialEq)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Pass this to the next call. While `has_more`, it continues the
    /// current read; after the last page it is the resume point for the
    /// next run.
    pub next_cursor: Option<Cursor>,
    /// More pages remain in the current read.
    pub has_more: bool,
}

/// One write of [`BatchSystemPort::upsert_many`].
#[derive(Debug, Clone, PartialEq)]
pub struct UpsertItem {
    pub canonical_id: String,
    pub payload: UpsertPayload,
    pub expect_version: Option<String>,
    pub idempotency_key: [u8; 32],
}

#[async_trait]
pub trait BatchSystemPort: SystemPort {
    /// Records changed since `cursor`, one page at a time.
    async fn list_changed_since(
        &self,
        _entity_type: &str,
        _cursor: Option<&Cursor>,
        _page_size: usize,
    ) -> Result<Page<FetchedRecord>, SyncError> {
        Err(SyncError::unsupported(format!(
            "{} cannot list changed records",
            self.system_type()
        )))
    }

    /// Fetch many records; one result per input, same order.
    async fn fetch_many(
        &self,
        entity_type: &str,
        refs: &[ExternalRef],
    ) -> Vec<Result<FetchedRecord, SyncError>> {
        let mut out = Vec::with_capacity(refs.len());
        for r in refs {
            out.push(self.fetch(entity_type, r).await.map(|(canonical, ext_ref)| FetchedRecord {
                canonical_id: None,
                canonical,
                ext_ref,
                deleted: false,
            }));
        }
        out
    }

    /// Resolve many canonical ids; `None` = not linked yet.
    async fn find_many_by_canonical_id(
        &self,
        entity_type: &str,
        ids: &[String],
    ) -> Vec<Result<Option<ExternalRef>, SyncError>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(self.find_by_canonical_id(entity_type, id).await);
        }
        out
    }

    /// Write many records; one result per input, same order. Partial
    /// success is normal.
    async fn upsert_many(
        &self,
        entity_type: &str,
        items: &[UpsertItem],
    ) -> Vec<Result<UpsertOutcome, SyncError>> {
        let mut out = Vec::with_capacity(items.len());
        for it in items {
            out.push(
                self.upsert(
                    entity_type,
                    &it.canonical_id,
                    &it.payload,
                    it.expect_version.as_deref(),
                    &it.idempotency_key,
                )
                .await,
            );
        }
        out
    }

    /// Vendor batch limit, e.g. 100 or 200 records per call.
    fn max_batch_size(&self) -> usize {
        1
    }

    /// Delete many records (`DeletePolicy::Propagate`); one result per
    /// input. Default: unsupported.
    async fn delete_many(&self, _entity_type: &str, refs: &[ExternalRef]) -> Vec<Result<(), SyncError>> {
        let e = SyncError::unsupported(format!("{} cannot delete", self.system_type()));
        refs.iter().map(|_| Err(e.clone())).collect()
    }
}

/// Gives any [`SystemPort`] the default (one call per record) batch
/// methods.
#[derive(Debug, Clone)]
pub struct Batched<P>(pub P);

#[async_trait]
impl<P: SystemPort> SystemPort for Batched<P> {
    fn system_type(&self) -> &str {
        self.0.system_type()
    }

    fn capabilities(&self) -> Capabilities {
        self.0.capabilities()
    }

    async fn fetch(
        &self,
        entity_type: &str,
        ext: &ExternalRef,
    ) -> Result<(Value, ExternalRef), SyncError> {
        self.0.fetch(entity_type, ext).await
    }

    async fn find_by_canonical_id(
        &self,
        entity_type: &str,
        canonical_id: &str,
    ) -> Result<Option<ExternalRef>, SyncError> {
        self.0.find_by_canonical_id(entity_type, canonical_id).await
    }

    async fn upsert(
        &self,
        entity_type: &str,
        canonical_id: &str,
        payload: &UpsertPayload,
        expect_version: Option<&str>,
        idempotency_key: &[u8; 32],
    ) -> Result<UpsertOutcome, SyncError> {
        self.0.upsert(entity_type, canonical_id, payload, expect_version, idempotency_key).await
    }

    async fn was_applied(
        &self,
        entity_type: &str,
        canonical_id: &str,
        idempotency_key: &[u8; 32],
    ) -> Result<Option<bool>, SyncError> {
        self.0.was_applied(entity_type, canonical_id, idempotency_key).await
    }

    fn normalize(&self, value: &Value) -> Value {
        self.0.normalize(value)
    }

    fn wants_full_document(&self) -> bool {
        self.0.wants_full_document()
    }
}

impl<P: SystemPort> BatchSystemPort for Batched<P> {}
