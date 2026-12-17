//! In-memory [`AncestorStore`] — reference impl used by tests and the
//! default [`crate::drivers::sync_engine::SyncEngine`] configuration.
//!
//! Not durable. Real deployments implement the trait against a filesystem
//! or database backend.

use crate::ports::ancestor::{SyncState, AncestorKey, AncestorStore, AncestorStoreError};
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Debug, Default)]
pub struct InMemoryAncestorStore {
    inner: Mutex<HashMap<AncestorKey, SyncState>>,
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
