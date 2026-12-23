//! In-memory [`EscalationQueue`] — reference impl used by tests and the
//! default [`crate::drivers::sync_engine::SyncEngine`] configuration.
//!
//! Not durable. Production deployments implement the trait against a
//! durable store (Postgres, SQS, etc.) so items survive a restart.

use crate::ports::escalation::{EscalationError, EscalationItem, EscalationKey, EscalationQueue};
use serde_json::Value;
use std::sync::Mutex;

#[derive(Debug, Default)]
pub struct InMemoryEscalationQueue {
    items: Mutex<Vec<EscalationItem>>,
}

impl InMemoryEscalationQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot the queue — tests use this to assert what was escalated.
    pub fn snapshot(&self) -> Vec<EscalationItem> {
        self.items.lock().expect("poisoned").clone()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Vec<EscalationItem>>, EscalationError> {
        self.items.lock().map_err(|e| EscalationError::Backend(e.to_string()))
    }
}

impl EscalationQueue for InMemoryEscalationQueue {
    fn upsert(&self, item: EscalationItem) -> Result<(), EscalationError> {
        let mut items = self.lock()?;
        let key = item.key();
        match items.iter_mut().find(|i| i.key() == key) {
            Some(old) if old.values_hash == item.values_hash => {}
            Some(old) => *old = item,
            None => items.push(item),
        }
        Ok(())
    }

    fn len(&self) -> usize {
        self.items.lock().expect("poisoned").len()
    }

    fn open_for(
        &self,
        entity_type: &str,
        canonical_id: &str,
    ) -> Result<Vec<EscalationItem>, EscalationError> {
        Ok(self
            .lock()?
            .iter()
            .filter(|i| i.entity_type == entity_type && i.canonical_id == canonical_id)
            .cloned()
            .collect())
    }

    fn resolve(&self, key: &EscalationKey, chosen: Value) -> Result<(), EscalationError> {
        let mut items = self.lock()?;
        let item = items
            .iter_mut()
            .find(|i| i.key() == *key)
            .ok_or_else(|| EscalationError::NotFound(key.clone()))?;
        item.resolution = Some(chosen);
        Ok(())
    }

    fn remove(&self, key: &EscalationKey) -> Result<(), EscalationError> {
        self.lock()?.retain(|i| i.key() != *key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::policy::{ConflictClass, UnresolvedConflict};
    use crate::domain::diff::{ChangeSource, FieldChange};
    use serde_json::json;

    fn item(path: &str, b: i64) -> EscalationItem {
        EscalationItem::new(
            "purchase_order",
            "PO-1",
            UnresolvedConflict {
                path: path.into(),
                reason: "divergent".into(),
                class: ConflictClass::PolicyConflict,
                change: FieldChange {
                    path: path.into(),
                    old_value: json!(0),
                    new_from_a: Some(json!(1)),
                    new_from_b: Some(json!(b)),
                    source: ChangeSource::Both,
                    base_from_a: None,
                    base_from_b: None,
                },
            },
            1,
        )
    }

    #[test]
    fn upsert_keeps_one_item_per_path() {
        let q = InMemoryEscalationQueue::new();
        q.upsert(item("price", 2)).unwrap();
        q.upsert(item("price", 2)).unwrap();
        q.upsert(item("qty", 2)).unwrap();
        assert_eq!(q.len(), 2);

        // New conflicting values replace the old item.
        q.upsert(item("price", 3)).unwrap();
        assert_eq!(q.len(), 2);
        assert_eq!(q.snapshot()[0].conflict.change.new_from_b, Some(json!(3)));
    }

    #[test]
    fn resolve_then_remove() {
        let q = InMemoryEscalationQueue::new();
        let it = item("price", 2);
        q.upsert(it.clone()).unwrap();
        q.resolve(&it.key(), json!(7)).unwrap();
        // The same conflict seen again keeps the resolution.
        q.upsert(item("price", 2)).unwrap();
        assert_eq!(q.open_for("purchase_order", "PO-1").unwrap()[0].resolution, Some(json!(7)));

        q.remove(&it.key()).unwrap();
        assert_eq!(q.len(), 0);
        assert!(matches!(q.resolve(&it.key(), json!(7)), Err(EscalationError::NotFound(_))));
    }

    #[test]
    fn values_hash_is_pinned_across_runtimes() {
        // The TS test "values_hash matches Rust" pins the same value.
        let hex: String = item("price", 2).values_hash.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "a43aaec0025d1fb300b5cb0dbe1cbd3a16782da299aa06a8afe57a7ef0ad61ff");
    }
}
