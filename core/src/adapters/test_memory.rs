//! In-memory reference adapter.
//!
//! Used by the shared contract test suite and any integration test that
//! needs a [`SystemPort`] without hitting a network. Two instances with
//! different `system_type` labels simulate a two-system sync end to end.
//!
//! Behavior:
//! - Storage is a `Mutex<HashMap>` keyed by `(entity_type, external_id)`.
//! - Reverse lookup uses a secondary `(entity_type, canonical_id)` index.
//! - Version strings are monotonic decimal counters (`"1"`, `"2"`, ...).
//! - OCC is enforced: an upsert with a stale `expect_version` returns
//!   [`SyncError::StaleWrite`].
//! - Idempotency keys are tracked per entity: a repeat upsert with the same
//!   key is a no-op, returning the existing ref unchanged. Every applied key
//!   is also remembered, so `was_applied` gives an exact answer.
//! - `upsert` shallow-merges the pushed CIF's top-level fields onto any
//!   existing stored record — it never replaces the record wholesale, so
//!   fields the CIF mapping doesn't carry (native-only state) survive a
//!   push. See [`crate::ports::conformance`].
//!
//! - Batch (plan § 2.3): it implements [`BatchSystemPort`] natively with a
//!   configurable `max_batch_size`, injectable per-item upsert failures, a
//!   simulated latency and a requests-per-second limit. Latency and the
//!   limit run on a virtual clock (`clock_ms`, `advance_clock`), so a
//!   benchmark of 10,000 records at 200 ms per call takes no real time.
//!   Every simulated API call is counted (`api_calls`).
//!
//! The adapter is deliberately small — everything in this file is a
//! reference, not a framework.

use crate::domain::error::SyncError;
use crate::ports::batch_system::{BatchSystemPort, Cursor, FetchedRecord, Page, UpsertItem};
use crate::ports::system::{
    Capabilities, ConditionalWrites, ExternalRef, SystemPort, UpsertOutcome, UpsertPayload,
};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
struct StoredEntity {
    external_id: String,
    canonical: Value,
    version: u64,
    last_idempotency_key: Option<[u8; 32]>,
    /// `Inner::write_seq` at the last write; drives `list_changed_since`.
    modified_seq: u64,
    /// A tombstone: listed as deleted, invisible otherwise.
    deleted: bool,
}

#[derive(Debug, Default)]
struct Inner {
    entities: HashMap<(String, String), StoredEntity>,
    canonical_index: HashMap<(String, String), String>,
    next_external_id: u64,
    next_version: u64,
    /// Every idempotency key an upsert was applied with.
    applied_keys: HashSet<[u8; 32]>,
    /// `(entity_type, external_id)` -> canonical id.
    canonical_of: HashMap<(String, String), String>,
    /// Bumped on every write.
    write_seq: u64,
    /// Virtual clock (ms) for latency and the rate limit.
    clock_ms: u64,
    /// Virtual start times of the calls in the last second.
    recent_calls: VecDeque<u64>,
    api_calls: u64,
    /// Canonical ids whose upsert fails.
    failing_upserts: HashSet<String>,
    /// Canonical ids whose upsert applies, then fails (a lost response).
    timing_out_upserts: HashSet<String>,
}

impl Inner {
    fn index(&mut self, entity_type: &str, canonical_id: &str, external_id: &str) {
        self.canonical_index
            .insert((entity_type.into(), canonical_id.into()), external_id.into());
        self.canonical_of
            .insert((entity_type.into(), external_id.into()), canonical_id.into());
    }
}

/// In-memory adapter. Clone is cheap — the inner store is `Arc<Mutex<_>>`.
#[derive(Debug, Clone)]
pub struct TestMemoryAdapter {
    system_type: String,
    inner: Arc<Mutex<Inner>>,
    conditional_writes: ConditionalWrites,
    max_batch_size: usize,
    latency_ms: u64,
    /// Calls allowed per virtual second; `None` = unlimited.
    rate_limit: Option<usize>,
}

impl TestMemoryAdapter {
    pub fn new(system_type: impl Into<String>) -> Self {
        Self {
            system_type: system_type.into(),
            inner: Arc::new(Mutex::new(Inner::default())),
            // The version check and the write run under one lock.
            conditional_writes: ConditionalWrites::Strong,
            max_batch_size: 1,
            latency_ms: 0,
            rate_limit: None,
        }
    }

    /// Records per batch call (plan § 2.3). Default 1.
    pub fn with_max_batch_size(mut self, n: usize) -> Self {
        self.max_batch_size = n.max(1);
        self
    }

    /// Virtual latency added to the clock per API call.
    pub fn with_latency_ms(mut self, ms: u64) -> Self {
        self.latency_ms = ms;
        self
    }

    /// At most `per_second` API calls per virtual second; more return
    /// [`SyncError::RateLimited`].
    pub fn with_rate_limit(mut self, per_second: usize) -> Self {
        self.rate_limit = Some(per_second);
        self
    }

    /// Make `upsert` fail (transient) for these canonical ids.
    pub fn fail_upserts_for(&self, canonical_ids: &[&str]) {
        let mut inner = self.inner.lock().expect("poisoned");
        inner.failing_upserts.extend(canonical_ids.iter().map(|s| s.to_string()));
    }

    /// Make `upsert` apply the write, then fail (a timeout after the write
    /// landed).
    pub fn timeout_upserts_for(&self, canonical_ids: &[&str]) {
        let mut inner = self.inner.lock().expect("poisoned");
        inner.timing_out_upserts.extend(canonical_ids.iter().map(|s| s.to_string()));
    }

    /// Undo `fail_upserts_for` and `timeout_upserts_for`.
    pub fn clear_injected_failures(&self) {
        let mut inner = self.inner.lock().expect("poisoned");
        inner.failing_upserts.clear();
        inner.timing_out_upserts.clear();
    }

    /// A user deletes a record (no API call). It is listed as deleted.
    pub fn delete_record(&self, entity_type: &str, canonical_id: &str) {
        let mut inner = self.inner.lock().expect("poisoned");
        delete_locked(&mut inner, entity_type, canonical_id).expect("record exists");
    }

    /// A user edits top-level fields (no API call).
    pub fn user_edit(&self, entity_type: &str, canonical_id: &str, changes: &[(String, Value)]) {
        let mut inner = self.inner.lock().expect("poisoned");
        let ext = inner.canonical_index[&(entity_type.to_string(), canonical_id.to_string())].clone();
        inner.next_version += 1;
        inner.write_seq += 1;
        let (version, seq) = (inner.next_version, inner.write_seq);
        let e = inner.entities.get_mut(&(entity_type.to_string(), ext)).expect("record exists");
        for (k, v) in changes {
            e.canonical[k.as_str()] = v.clone();
        }
        e.version = version;
        e.modified_seq = seq;
    }

    /// Every live record as `(canonical id, value)` (no API call).
    pub fn records(&self, entity_type: &str) -> Vec<(String, Value)> {
        let inner = self.inner.lock().expect("poisoned");
        inner
            .entities
            .iter()
            .filter(|((et, _), e)| et == entity_type && !e.deleted)
            .map(|((et, ext), e)| {
                let cid = inner.canonical_of.get(&(et.clone(), ext.clone())).cloned().unwrap_or_else(|| ext.clone());
                (cid, e.canonical.clone())
            })
            .collect()
    }

    /// Simulated API calls so far (shared by clones).
    pub fn api_calls(&self) -> u64 {
        self.inner.lock().expect("poisoned").api_calls
    }

    /// The virtual clock, in ms.
    pub fn clock_ms(&self) -> u64 {
        self.inner.lock().expect("poisoned").clock_ms
    }

    /// Move the virtual clock forward, e.g. to wait out a rate limit.
    pub fn advance_clock(&self, ms: u64) {
        self.inner.lock().expect("poisoned").clock_ms += ms;
    }

    /// One simulated API call: rate limit, then count and add latency.
    fn call(&self, inner: &mut Inner) -> Result<(), SyncError> {
        let now = inner.clock_ms;
        while inner.recent_calls.front().is_some_and(|t| t + 1000 <= now) {
            inner.recent_calls.pop_front();
        }
        if let Some(limit) = self.rate_limit
            && inner.recent_calls.len() >= limit
        {
            let oldest = inner.recent_calls.front().copied().unwrap_or(now);
            return Err(SyncError::rate_limited(Some(oldest + 1000 - now)));
        }
        inner.recent_calls.push_back(now);
        inner.api_calls += 1;
        inner.clock_ms += self.latency_ms;
        Ok(())
    }

    /// Declare a different conditional-write strength (plan § 1.7). Only
    /// the declaration changes; the adapter still checks versions.
    pub fn with_conditional_writes(mut self, strength: ConditionalWrites) -> Self {
        self.conditional_writes = strength;
        self
    }

    /// Seed an entity directly — bypasses the normal upsert path, useful
    /// for tests that want to start the adapter in a specific state.
    pub fn seed(&self, entity_type: &str, canonical_id: &str, canonical: Value) -> ExternalRef {
        let mut inner = self.inner.lock().expect("poisoned");
        inner.next_external_id += 1;
        inner.next_version += 1;
        let external_id = format!("EXT-{}", inner.next_external_id);
        let version = inner.next_version;
        let stored = StoredEntity {
            external_id: external_id.clone(),
            canonical,
            version,
            last_idempotency_key: None,
            modified_seq: 0,
            deleted: false,
        };
        inner.write_seq += 1;
        let stored = StoredEntity { modified_seq: inner.write_seq, ..stored };
        inner
            .entities
            .insert((entity_type.into(), external_id.clone()), stored);
        inner.index(entity_type, canonical_id, &external_id);
        ExternalRef::new(&self.system_type, external_id, Some(version.to_string()))
    }

    fn make_ref(&self, external_id: &str, version: u64) -> ExternalRef {
        ExternalRef::new(&self.system_type, external_id, Some(version.to_string()))
    }
}

#[async_trait]
impl SystemPort for TestMemoryAdapter {
    fn system_type(&self) -> &str {
        &self.system_type
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities { conditional_writes: self.conditional_writes }
    }

    async fn fetch(
        &self,
        entity_type: &str,
        ext: &ExternalRef,
    ) -> Result<(Value, ExternalRef), SyncError> {
        let mut inner = self.inner.lock().expect("poisoned");
        self.call(&mut inner)?;
        self.fetch_locked(&inner, entity_type, ext)
    }

    async fn find_by_canonical_id(
        &self,
        entity_type: &str,
        canonical_id: &str,
    ) -> Result<Option<ExternalRef>, SyncError> {
        let mut inner = self.inner.lock().expect("poisoned");
        self.call(&mut inner)?;
        Ok(self.find_locked(&inner, entity_type, canonical_id))
    }

    async fn upsert(
        &self,
        entity_type: &str,
        canonical_id: &str,
        payload: &UpsertPayload,
        expect_version: Option<&str>,
        idempotency_key: &[u8; 32],
    ) -> Result<UpsertOutcome, SyncError> {
        let mut inner = self.inner.lock().expect("poisoned");
        self.call(&mut inner)?;
        self.upsert_locked(&mut inner, entity_type, canonical_id, payload, expect_version, idempotency_key)
    }

    async fn was_applied(
        &self,
        _entity_type: &str,
        _canonical_id: &str,
        idempotency_key: &[u8; 32],
    ) -> Result<Option<bool>, SyncError> {
        let mut inner = self.inner.lock().expect("poisoned");
        self.call(&mut inner)?;
        Ok(Some(inner.applied_keys.contains(idempotency_key)))
    }
}

impl TestMemoryAdapter {
    fn fetch_locked(
        &self,
        inner: &Inner,
        entity_type: &str,
        ext: &ExternalRef,
    ) -> Result<(Value, ExternalRef), SyncError> {
        let key = (entity_type.to_string(), ext.external_id.clone());
        match inner.entities.get(&key).filter(|e| !e.deleted) {
            Some(e) => Ok((e.canonical.clone(), self.make_ref(&e.external_id, e.version))),
            None => Err(SyncError::transient(format!(
                "entity not found: {}/{}",
                entity_type, ext.external_id
            ))),
        }
    }

    fn find_locked(&self, inner: &Inner, entity_type: &str, canonical_id: &str) -> Option<ExternalRef> {
        let idx_key = (entity_type.to_string(), canonical_id.to_string());
        let external_id = inner.canonical_index.get(&idx_key)?;
        let e = inner.entities.get(&(entity_type.to_string(), external_id.clone()))?;
        Some(self.make_ref(&e.external_id, e.version))
    }

    fn upsert_locked(
        &self,
        inner: &mut Inner,
        entity_type: &str,
        canonical_id: &str,
        payload: &UpsertPayload,
        expect_version: Option<&str>,
        idempotency_key: &[u8; 32],
    ) -> Result<UpsertOutcome, SyncError> {
        if inner.failing_upserts.contains(canonical_id) {
            return Err(SyncError::transient(format!("injected failure for {canonical_id}")));
        }

        let idx_key = (entity_type.to_string(), canonical_id.to_string());
        let existing_ext_id = inner.canonical_index.get(&idx_key).cloned();
        let mut existing_canonical: Option<Value> = None;

        if let Some(ext_id) = existing_ext_id.clone() {
            let ent_key = (entity_type.to_string(), ext_id.clone());
            let existing = inner
                .entities
                .get(&ent_key)
                .expect("index points to live entity");

            // Idempotency: repeat upsert with the same key is a no-op.
            if existing.last_idempotency_key.as_ref() == Some(idempotency_key) {
                return Ok(UpsertOutcome::new(self.make_ref(&existing.external_id, existing.version)));
            }

            // OCC: if caller supplied an expected version, it must match.
            if let Some(expect) = expect_version
                && expect != existing.version.to_string()
            {
                return Err(SyncError::stale(
                    &self.system_type,
                    Some(existing.version.to_string()),
                    format!(
                        "version mismatch: caller expected {expect}, current {}",
                        existing.version
                    ),
                ));
            }

            existing_canonical = Some(existing.canonical.clone());
        } else if expect_version.is_some() {
            // Caller expected an existing record but none exists.
            return Err(SyncError::stale(
                &self.system_type,
                None,
                "caller supplied expect_version but no existing record",
            ));
        }

        inner.next_version += 1;
        let version = inner.next_version;

        let external_id = if let Some(ext_id) = existing_ext_id {
            ext_id
        } else {
            inner.next_external_id += 1;
            let new_id = format!("EXT-{}", inner.next_external_id);
            inner.index(entity_type, canonical_id, &new_id);
            new_id
        };

        // Read-modify-write: shallow-merge the pushed CIF onto whatever's
        // already stored, so fields outside the CIF mapping (native-only
        // local state) survive the push instead of being wiped by replace.
        // ponytail: top-level shallow merge; deep path-merge if nested local fields ever needed
        // A patch (plan § 1.6) sets only the paths it names.
        let merged_canonical = match (payload, &existing_canonical) {
            (UpsertPayload::Full(doc), Some(base)) => shallow_merge(base, doc),
            (UpsertPayload::Full(doc), None) => doc.clone(),
            (patch, base) => patch.apply_to(base.as_ref().unwrap_or(&Value::Object(Default::default()))),
        };

        let stored = StoredEntity {
            external_id: external_id.clone(),
            canonical: merged_canonical,
            version,
            last_idempotency_key: Some(*idempotency_key),
            modified_seq: inner.write_seq + 1,
            deleted: false,
        };
        inner.write_seq += 1;
        inner
            .entities
            .insert((entity_type.to_string(), external_id.clone()), stored);
        inner.applied_keys.insert(*idempotency_key);
        if inner.timing_out_upserts.contains(canonical_id) {
            return Err(SyncError::transient(format!(
                "injected timeout for {canonical_id} (the write landed)"
            )));
        }

        Ok(UpsertOutcome::new(self.make_ref(&external_id, version)))
    }

}

/// `opaque` = `"{since}:{started}:{after}"`. `since`: list writes after this
/// write seq. `started`: the write seq when this read began (empty = a new
/// read). `after`: the last external id returned (keyset paging).
fn parse_cursor(c: Option<&Cursor>) -> Result<(u64, Option<(u64, u64)>, String), SyncError> {
    let Some(c) = c else { return Ok((0, None, String::new())) };
    let bad = || SyncError::transient(format!("bad cursor: {}", c.opaque));
    let mut parts = c.opaque.splitn(3, ':');
    let since = parts.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let started = parts.next().ok_or_else(bad)?;
    let after = parts.next().ok_or_else(bad)?.to_string();
    let started = if started.is_empty() {
        None
    } else {
        Some((started.parse().map_err(|_| bad())?, c.read_started_at_ms))
    };
    Ok((since, started, after))
}

#[async_trait]
impl BatchSystemPort for TestMemoryAdapter {
    async fn list_changed_since(
        &self,
        entity_type: &str,
        cursor: Option<&Cursor>,
        page_size: usize,
    ) -> Result<Page<FetchedRecord>, SyncError> {
        let mut inner = self.inner.lock().expect("poisoned");
        let (since, started, after) = parse_cursor(cursor)?;
        // The cursor is taken at the START of a read (plan § 2.2), so a
        // record written during the read is listed again next time.
        let (started_seq, started_ms) = started.unwrap_or((inner.write_seq, inner.clock_ms));
        self.call(&mut inner)?;
        let mut matching: Vec<&StoredEntity> = inner
            .entities
            .iter()
            .filter(|((et, id), e)| et == entity_type && e.modified_seq > since && *id > after)
            .map(|(_, e)| e)
            .collect();
        matching.sort_by(|x, y| x.external_id.cmp(&y.external_id));
        let has_more = matching.len() > page_size;
        let items: Vec<FetchedRecord> = matching
            .into_iter()
            .take(page_size)
            .map(|e| FetchedRecord {
                canonical_id: inner
                    .canonical_of
                    .get(&(entity_type.to_string(), e.external_id.clone()))
                    .cloned(),
                canonical: e.canonical.clone(),
                ext_ref: self.make_ref(&e.external_id, e.version),
                deleted: e.deleted,
            })
            .collect();
        let next_cursor = if has_more {
            let last = &items.last().expect("has_more implies items").ext_ref.external_id;
            Cursor { opaque: format!("{since}:{started_seq}:{last}"), read_started_at_ms: started_ms }
        } else {
            // Resume point for the next read: everything written since this
            // read began.
            Cursor { opaque: format!("{started_seq}::"), read_started_at_ms: started_ms }
        };
        Ok(Page { items, next_cursor: Some(next_cursor), has_more })
    }

    async fn fetch_many(
        &self,
        entity_type: &str,
        refs: &[ExternalRef],
    ) -> Vec<Result<FetchedRecord, SyncError>> {
        let mut inner = self.inner.lock().expect("poisoned");
        let mut out = Vec::with_capacity(refs.len());
        for chunk in refs.chunks(self.max_batch_size) {
            // A vendor-wide error fails every item of the call.
            if let Err(e) = self.call(&mut inner) {
                out.extend(chunk.iter().map(|_| Err(e.clone())));
                continue;
            }
            for ext in chunk {
                out.push(self.fetch_locked(&inner, entity_type, ext).map(|(canonical, ext_ref)| {
                    FetchedRecord {
                        canonical_id: inner
                            .canonical_of
                            .get(&(entity_type.to_string(), ext_ref.external_id.clone()))
                            .cloned(),
                        canonical,
                        ext_ref,
                        deleted: false,
                    }
                }));
            }
        }
        out
    }

    async fn find_many_by_canonical_id(
        &self,
        entity_type: &str,
        ids: &[String],
    ) -> Vec<Result<Option<ExternalRef>, SyncError>> {
        let mut inner = self.inner.lock().expect("poisoned");
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(self.max_batch_size) {
            if let Err(e) = self.call(&mut inner) {
                out.extend(chunk.iter().map(|_| Err(e.clone())));
                continue;
            }
            out.extend(chunk.iter().map(|id| Ok(self.find_locked(&inner, entity_type, id))));
        }
        out
    }

    async fn upsert_many(
        &self,
        entity_type: &str,
        items: &[UpsertItem],
    ) -> Vec<Result<UpsertOutcome, SyncError>> {
        let mut inner = self.inner.lock().expect("poisoned");
        let mut out = Vec::with_capacity(items.len());
        for chunk in items.chunks(self.max_batch_size) {
            if let Err(e) = self.call(&mut inner) {
                out.extend(chunk.iter().map(|_| Err(e.clone())));
                continue;
            }
            for it in chunk {
                out.push(self.upsert_locked(
                    &mut inner,
                    entity_type,
                    &it.canonical_id,
                    &it.payload,
                    it.expect_version.as_deref(),
                    &it.idempotency_key,
                ));
            }
        }
        out
    }

    fn max_batch_size(&self) -> usize {
        self.max_batch_size
    }

    async fn delete_many(&self, entity_type: &str, refs: &[ExternalRef]) -> Vec<Result<(), SyncError>> {
        let mut inner = self.inner.lock().expect("poisoned");
        let mut out = Vec::with_capacity(refs.len());
        for chunk in refs.chunks(self.max_batch_size) {
            if let Err(e) = self.call(&mut inner) {
                out.extend(chunk.iter().map(|_| Err(e.clone())));
                continue;
            }
            for r in chunk {
                let cid = inner.canonical_of.get(&(entity_type.to_string(), r.external_id.clone())).cloned();
                out.push(match cid {
                    Some(cid) => delete_locked(&mut inner, entity_type, &cid),
                    None => Err(SyncError::transient(format!("entity not found: {}", r.external_id))),
                });
            }
        }
        out
    }
}

/// Remove the record from the canonical index and leave a tombstone that
/// `list_changed_since` reports.
fn delete_locked(inner: &mut Inner, entity_type: &str, canonical_id: &str) -> Result<(), SyncError> {
    let not_found = || SyncError::transient(format!("entity not found: {entity_type}/{canonical_id}"));
    let ext = inner
        .canonical_index
        .remove(&(entity_type.to_string(), canonical_id.to_string()))
        .ok_or_else(not_found)?;
    inner.write_seq += 1;
    let seq = inner.write_seq;
    let e = inner.entities.get_mut(&(entity_type.to_string(), ext)).ok_or_else(not_found)?;
    e.deleted = true;
    e.modified_seq = seq;
    Ok(())
}

/// Shallow-merge `patch`'s top-level keys onto `base`. Non-object values
/// fall back to a straight replace (there's no sensible field to merge).
fn shallow_merge(base: &Value, patch: &Value) -> Value {
    let (Some(base_obj), Some(patch_obj)) = (base.as_object(), patch.as_object()) else {
        return patch.clone();
    };
    let mut out = base_obj.clone();
    for (k, v) in patch_obj {
        out.insert(k.clone(), v.clone());
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::idempotency::idempotency_key;
    use serde_json::json;

    fn key(payload: &Value) -> [u8; 32] {
        idempotency_key("PO-1", "sys_a", "upsert", None, payload)
    }

    #[tokio::test]
    async fn find_by_canonical_id_returns_none_when_missing() {
        let a = TestMemoryAdapter::new("sys_a");
        let r = a.find_by_canonical_id("purchase_order", "PO-1").await.unwrap();
        assert!(r.is_none());
    }

    #[tokio::test]
    async fn upsert_creates_and_find_returns_ref() {
        let a = TestMemoryAdapter::new("sys_a");
        let payload = json!({"total": 100});
        let r = a
            .upsert("purchase_order", "PO-1", &UpsertPayload::Full(payload.clone()), None, &key(&payload))
            .await
            .unwrap().ext_ref;
        assert_eq!(r.system, "sys_a");
        assert!(r.version.is_some());

        let found = a.find_by_canonical_id("purchase_order", "PO-1").await.unwrap();
        assert_eq!(found, Some(r.clone()));
    }

    #[tokio::test]
    async fn repeat_upsert_with_same_idempotency_key_is_noop() {
        let a = TestMemoryAdapter::new("sys_a");
        let payload = json!({"total": 100});
        let k = key(&payload);
        let r1 = a
            .upsert("purchase_order", "PO-1", &UpsertPayload::Full(payload.clone()), None, &k)
            .await
            .unwrap().ext_ref;
        let r2 = a
            .upsert("purchase_order", "PO-1", &UpsertPayload::Full(payload.clone()), None, &k)
            .await
            .unwrap().ext_ref;
        assert_eq!(r1, r2, "second upsert should return the same ref");
    }

    #[tokio::test]
    async fn new_idempotency_key_advances_version() {
        let a = TestMemoryAdapter::new("sys_a");
        let k1 = idempotency_key("PO-1", "sys_a", "upsert", None, &json!({"total": 100}));
        let k2 = idempotency_key("PO-1", "sys_a", "upsert", None, &json!({"total": 200}));
        let r1 = a
            .upsert("purchase_order", "PO-1", &UpsertPayload::Full(json!({"total": 100})), None, &k1)
            .await
            .unwrap().ext_ref;
        let r2 = a
            .upsert(
                "purchase_order",
                "PO-1",
                &UpsertPayload::Full(json!({"total": 200})),
                r1.version.as_deref(),
                &k2,
            )
            .await
            .unwrap().ext_ref;
        assert_ne!(r1.version, r2.version);
    }

    #[tokio::test]
    async fn stale_version_produces_stale_write_error() {
        let a = TestMemoryAdapter::new("sys_a");
        let k1 = idempotency_key("PO-1", "sys_a", "upsert", None, &json!({"total": 100}));
        let k2 = idempotency_key("PO-1", "sys_a", "upsert", None, &json!({"total": 200}));
        let _ = a
            .upsert("purchase_order", "PO-1", &UpsertPayload::Full(json!({"total": 100})), None, &k1)
            .await
            .unwrap().ext_ref;
        // Caller still thinks version is something that moved on.
        let err = a
            .upsert(
                "purchase_order",
                "PO-1",
                &UpsertPayload::Full(json!({"total": 200})),
                Some("999"),
                &k2,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, SyncError::StaleWrite { .. }));
    }

    #[tokio::test]
    async fn expect_version_on_nonexistent_record_is_stale() {
        let a = TestMemoryAdapter::new("sys_a");
        let k = idempotency_key("PO-1", "sys_a", "upsert", None, &json!({}));
        let err = a
            .upsert("purchase_order", "PO-1", &UpsertPayload::Full(json!({})), Some("1"), &k)
            .await
            .unwrap_err();
        assert!(matches!(err, SyncError::StaleWrite { .. }));
    }

    #[tokio::test]
    async fn fetch_roundtrips() {
        let a = TestMemoryAdapter::new("sys_a");
        let k = idempotency_key("PO-1", "sys_a", "upsert", None, &json!({"total": 100}));
        let r = a
            .upsert("purchase_order", "PO-1", &UpsertPayload::Full(json!({"total": 100})), None, &k)
            .await
            .unwrap().ext_ref;
        let (val, fetched_ref) = a.fetch("purchase_order", &r).await.unwrap();
        assert_eq!(val, json!({"total": 100}));
        assert_eq!(fetched_ref.external_id, r.external_id);
    }

    #[tokio::test]
    async fn seeded_entities_are_findable() {
        let a = TestMemoryAdapter::new("sys_a");
        let r = a.seed("purchase_order", "PO-7", json!({"total": 77}));
        let found = a.find_by_canonical_id("purchase_order", "PO-7").await.unwrap();
        assert_eq!(found, Some(r));
    }

    // -- SystemPort conformance harness ---------------------------------
    // `seed()` already bypasses upsert; `fetch()` + `find_by_canonical_id()`
    // already return the raw stored value verbatim (this adapter doesn't
    // do CIF↔native translation), so both sides of `RawAccess` fall
    // straight through to existing SystemPort methods.

    use crate::ports::conformance::{RawAccess, assert_system_port_contract};

    struct RawView<'a>(&'a TestMemoryAdapter);

    #[async_trait::async_trait]
    impl<'a> RawAccess for RawView<'a> {
        async fn seed_raw(&self, entity_type: &str, canonical_id: &str, native: Value) -> ExternalRef {
            self.0.seed(entity_type, canonical_id, native)
        }

        async fn read_raw(&self, entity_type: &str, canonical_id: &str) -> Value {
            let r = self
                .0
                .find_by_canonical_id(entity_type, canonical_id)
                .await
                .unwrap()
                .expect("seed_raw must have created a findable record");
            let (val, _) = self.0.fetch(entity_type, &r).await.unwrap();
            val
        }
    }

    #[tokio::test]
    async fn passes_the_system_port_conformance_harness() {
        let a = TestMemoryAdapter::new("sys_a");
        assert_system_port_contract(&a, &RawView(&a)).await;
    }
}
