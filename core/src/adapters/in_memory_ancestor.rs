//! In-memory [`AncestorStore`] — reference impl used by tests and the
//! default [`crate::drivers::sync_engine::SyncEngine`] configuration.
//!
//! Not durable. Real deployments implement the trait against a filesystem
//! or database backend.

use crate::ports::ancestor::{
    AncestorKey, AncestorStore, AncestorStoreError, CasEntry, Checkpoint, Fence, LeaseRow, Link,
    LinkEntry, SyncState, fence_ok,
};
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Debug, Default)]
pub struct InMemoryAncestorStore {
    inner: Mutex<HashMap<AncestorKey, SyncState>>,
    /// Lock order: `leases` before `inner` or `links`.
    leases: Mutex<HashMap<String, LeaseRow>>,
    checkpoints: Mutex<HashMap<String, Checkpoint>>,
    links: Mutex<HashMap<AncestorKey, Link>>,
}

fn poisoned<T>(e: std::sync::PoisonError<T>) -> AncestorStoreError {
    AncestorStoreError::Backend(e.to_string())
}

/// Fails with `LeaseLost` unless `fence` matches the live lease.
fn check_fence(leases: &HashMap<String, LeaseRow>, fence: &Fence) -> Result<(), AncestorStoreError> {
    if fence_ok(leases.get(&fence.name), fence) {
        Ok(())
    } else {
        Err(AncestorStoreError::LeaseLost(fence.name.clone()))
    }
}

impl InMemoryAncestorStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl AncestorStore for InMemoryAncestorStore {
    fn get(&self, key: &AncestorKey) -> Result<Option<SyncState>, AncestorStoreError> {
        Ok(self
            .inner
            .lock()
            .map_err(|e| AncestorStoreError::Backend(e.to_string()))?
            .get(key)
            .cloned())
    }

    fn compare_and_put(
        &self,
        key: AncestorKey,
        expected_seq: Option<u64>,
        entry: SyncState,
    ) -> Result<(), AncestorStoreError> {
        let mut map = self
            .inner
            .lock()
            .map_err(|e| AncestorStoreError::Backend(e.to_string()))?;
        let actual = map.get(&key).map(|s| s.seq);
        if actual != expected_seq {
            return Err(AncestorStoreError::Conflict { expected: expected_seq, actual });
        }
        map.insert(key, entry);
        Ok(())
    }

    fn compare_and_put_many(
        &self,
        entries: Vec<CasEntry>,
        fence: Option<&Fence>,
    ) -> Result<Vec<Result<(), AncestorStoreError>>, AncestorStoreError> {
        let leases = self.leases.lock().map_err(poisoned)?;
        if let Some(f) = fence {
            check_fence(&leases, f)?;
        }
        let mut map = self.inner.lock().map_err(poisoned)?;
        Ok(entries
            .into_iter()
            .map(|CasEntry { key, expected_seq, state }| {
                let actual = map.get(&key).map(|s| s.seq);
                if actual != expected_seq {
                    return Err(AncestorStoreError::Conflict { expected: expected_seq, actual });
                }
                map.insert(key, state);
                Ok(())
            })
            .collect())
    }

    fn acquire_lease(&self, name: &str, ttl_ms: u64, now_ms: u64) -> Result<Option<u64>, AncestorStoreError> {
        let mut leases = self.leases.lock().map_err(poisoned)?;
        let row = leases.get(name);
        if row.is_some_and(|r| r.expires_at_ms > now_ms) {
            return Ok(None);
        }
        let token = row.map_or(0, |r| r.token) + 1;
        leases.insert(name.into(), LeaseRow { token, expires_at_ms: now_ms + ttl_ms });
        Ok(Some(token))
    }

    fn renew_lease(&self, name: &str, token: u64, ttl_ms: u64, now_ms: u64) -> Result<bool, AncestorStoreError> {
        let mut leases = self.leases.lock().map_err(poisoned)?;
        let fence = Fence { name: name.into(), token, now_ms };
        if !fence_ok(leases.get(name), &fence) {
            return Ok(false);
        }
        leases.insert(name.into(), LeaseRow { token, expires_at_ms: now_ms + ttl_ms });
        Ok(true)
    }

    fn release_lease(&self, name: &str, token: u64) -> Result<(), AncestorStoreError> {
        let mut leases = self.leases.lock().map_err(poisoned)?;
        if leases.get(name).is_some_and(|r| r.token == token) {
            leases.insert(name.into(), LeaseRow { token, expires_at_ms: 0 });
        }
        Ok(())
    }

    fn get_checkpoint(&self, name: &str) -> Result<Option<Checkpoint>, AncestorStoreError> {
        Ok(self.checkpoints.lock().map_err(poisoned)?.get(name).cloned())
    }

    fn put_checkpoint(&self, name: &str, checkpoint: &Checkpoint, fence: &Fence) -> Result<(), AncestorStoreError> {
        let leases = self.leases.lock().map_err(poisoned)?;
        check_fence(&leases, fence)?;
        self.checkpoints.lock().map_err(poisoned)?.insert(name.into(), checkpoint.clone());
        Ok(())
    }

    fn get_links(&self, keys: &[AncestorKey]) -> Result<Vec<Option<Link>>, AncestorStoreError> {
        let links = self.links.lock().map_err(poisoned)?;
        Ok(keys.iter().map(|k| links.get(k).cloned()).collect())
    }

    fn compare_and_put_links(
        &self,
        entries: Vec<LinkEntry>,
        fence: &Fence,
    ) -> Result<Vec<Result<(), AncestorStoreError>>, AncestorStoreError> {
        let leases = self.leases.lock().map_err(poisoned)?;
        check_fence(&leases, fence)?;
        let mut links = self.links.lock().map_err(poisoned)?;
        Ok(entries
            .into_iter()
            .map(|LinkEntry { key, expected_seq, link }| {
                let actual = links.get(&key).map(|l| l.seq);
                if actual != expected_seq {
                    return Err(AncestorStoreError::Conflict { expected: expected_seq, actual });
                }
                links.insert(key, link);
                Ok(())
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn put_then_get_roundtrips() {
        let store = InMemoryAncestorStore::new();
        let key = AncestorKey::new("purchase_order", "PO-1");
        let entry = SyncState::new(json!({"total": 100}), 1_700_000_000_000);

        store.compare_and_put(key.clone(), None, entry.clone()).unwrap();

        assert_eq!(store.get(&key).unwrap(), Some(entry));
    }

    #[test]
    fn get_returns_none_for_missing() {
        let store = InMemoryAncestorStore::new();
        let key = AncestorKey::new("invoice", "INV-999");

        assert!(store.get(&key).unwrap().is_none());
    }

    #[test]
    fn put_overwrites() {
        let store = InMemoryAncestorStore::new();
        let key = AncestorKey::new("item", "SKU-1");

        store
            .compare_and_put(key.clone(), None, SyncState::new(json!({"v": 1}), 1))
            .unwrap();
        store
            .compare_and_put(key.clone(), Some(0), SyncState::new(json!({"v": 2}), 2))
            .unwrap();

        assert_eq!(store.get(&key).unwrap().unwrap().agreed, json!({"v": 2}));
    }

    #[test]
    fn different_entity_types_do_not_collide() {
        let store = InMemoryAncestorStore::new();
        let k1 = AncestorKey::new("purchase_order", "ID-1");
        let k2 = AncestorKey::new("invoice", "ID-1");

        store
            .compare_and_put(k1.clone(), None, SyncState::new(json!({"kind": "po"}), 1))
            .unwrap();
        store
            .compare_and_put(k2.clone(), None, SyncState::new(json!({"kind": "inv"}), 2))
            .unwrap();

        assert_eq!(store.get(&k1).unwrap().unwrap().agreed, json!({"kind": "po"}));
        assert_eq!(store.get(&k2).unwrap().unwrap().agreed, json!({"kind": "inv"}));
    }

    #[test]
    fn meets_the_cas_contract() {
        crate::ports::conformance::assert_ancestor_store_contract(&InMemoryAncestorStore::new());
    }
}
