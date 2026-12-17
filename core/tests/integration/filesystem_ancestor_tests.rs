//! Filesystem-backed [`AncestorStore`] tests.
//!
//! These tests use a real temp directory so reopening the store
//! demonstrates durability. They're the minimum viable coverage for
//! "does this survive a process restart?".

use diff_fusion::adapters::filesystem_ancestor::FilesystemAncestorStore;
use diff_fusion::ports::ancestor::{SyncState, AncestorKey, AncestorStore};
use serde_json::json;
use std::env;

fn fresh_dir(suffix: &str) -> std::path::PathBuf {
    let base = env::temp_dir().join(format!(
        "diff-fusion-fs-ancestor-{}-{}",
        suffix,
        uniq(),
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("create temp dir");
    base
}

fn uniq() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

#[test]
fn put_then_get_roundtrips() {
    let dir = fresh_dir("roundtrip");
    let store = FilesystemAncestorStore::open(&dir).unwrap();

    let key = AncestorKey::new("purchase_order", "PO-1");
    let entry = SyncState::new(json!({"total": 100}), 1_700_000_000_000);

    store.compare_and_put(key.clone(), None, entry.clone()).unwrap();

    assert_eq!(store.get(&key).unwrap(), Some(entry));
}

#[test]
fn get_returns_none_for_missing() {
    let dir = fresh_dir("missing");
    let store = FilesystemAncestorStore::open(&dir).unwrap();

    let key = AncestorKey::new("invoice", "INV-999");
    assert!(store.get(&key).unwrap().is_none());
}

#[test]
fn state_survives_reopen() {
    let dir = fresh_dir("reopen");

    let key = AncestorKey::new("purchase_order", "PO-42");
    let entry = SyncState::new(json!({"price": 50}), 1_000);

    {
        let store = FilesystemAncestorStore::open(&dir).unwrap();
        store.compare_and_put(key.clone(), None, entry.clone()).unwrap();
    }

    // Fresh store instance pointing at the same directory.
    let reopened = FilesystemAncestorStore::open(&dir).unwrap();
    assert_eq!(reopened.get(&key).unwrap(), Some(entry));
}

#[test]
fn different_entity_types_do_not_collide() {
    let dir = fresh_dir("collision");
    let store = FilesystemAncestorStore::open(&dir).unwrap();

    let k1 = AncestorKey::new("purchase_order", "X");
    let k2 = AncestorKey::new("invoice", "X");

    store
        .compare_and_put(k1.clone(), None, SyncState::new(json!({"kind": "po"}), 1))
        .unwrap();
    store
        .compare_and_put(k2.clone(), None, SyncState::new(json!({"kind": "inv"}), 2))
        .unwrap();

    assert_eq!(
        store.get(&k1).unwrap().unwrap().agreed,
        json!({"kind": "po"})
    );
    assert_eq!(
        store.get(&k2).unwrap().unwrap().agreed,
        json!({"kind": "inv"})
    );
}

#[test]
fn put_overwrites_existing_entry() {
    let dir = fresh_dir("overwrite");
    let store = FilesystemAncestorStore::open(&dir).unwrap();

    let key = AncestorKey::new("item", "SKU-1");
    store
        .compare_and_put(key.clone(), None, SyncState::new(json!({"v": 1}), 1))
        .unwrap();
    store
        .compare_and_put(key.clone(), Some(0), SyncState::new(json!({"v": 2}), 2))
        .unwrap();

    assert_eq!(
        store.get(&key).unwrap().unwrap().agreed,
        json!({"v": 2})
    );
}

#[test]
fn ids_with_path_unsafe_chars_are_handled() {
    // canonical_id values like "customer/42" or "vendor:abc" must not
    // break the filesystem layout.
    let dir = fresh_dir("unsafe-chars");
    let store = FilesystemAncestorStore::open(&dir).unwrap();

    let key = AncestorKey::new("thing", "customer/42:abc");
    let entry = SyncState::new(json!({"ok": true}), 1);
    store.compare_and_put(key.clone(), None, entry.clone()).unwrap();

    assert_eq!(store.get(&key).unwrap(), Some(entry));
}

/// Overwrite the single file the store wrote with a pre-0.2 `{key, entry}` body.
fn write_legacy_file(dir: &std::path::Path, store: &FilesystemAncestorStore, key: &AncestorKey) {
    store.compare_and_put(key.clone(), None, SyncState::new(json!({}), 0)).unwrap();
    let entity_dir = std::fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
    let file = std::fs::read_dir(&entity_dir).unwrap().next().unwrap().unwrap().path();
    let legacy = json!({
        "key": {"entity_type": key.entity_type, "canonical_id": key.canonical_id},
        "entry": {"canonical": {"qty": 7}, "updated_at_ms": 42}
    });
    std::fs::write(file, serde_json::to_vec(&legacy).unwrap()).unwrap();
}

#[test]
fn legacy_entry_reads_as_settled_state() {
    // plan § 1.2 migration: agreed = base_a = base_b = canonical, no pending, seq 0.
    let dir = fresh_dir("legacy-read");
    let store = FilesystemAncestorStore::open(&dir).unwrap();
    let key = AncestorKey::new("po", "PO-1");
    write_legacy_file(&dir, &store, &key);

    let state = store.get(&key).unwrap().unwrap();
    assert_eq!(state, SyncState::new(json!({"qty": 7}), 42));
    assert!(state.is_settled());
}

#[test]
fn migrate_legacy_files_rewrites_once() {
    let dir = fresh_dir("legacy-migrate");
    let store = FilesystemAncestorStore::open(&dir).unwrap();
    let key = AncestorKey::new("po", "PO-1");
    write_legacy_file(&dir, &store, &key);

    assert_eq!(store.migrate_legacy_files().unwrap(), 1);
    assert_eq!(store.migrate_legacy_files().unwrap(), 0, "already migrated");
    assert_eq!(store.get(&key).unwrap().unwrap(), SyncState::new(json!({"qty": 7}), 42));
}

#[test]
fn filesystem_store_meets_the_cas_contract() {
    let dir = fresh_dir("cas-contract");
    let store = FilesystemAncestorStore::open(&dir).unwrap();
    diff_fusion::ports::conformance::assert_ancestor_store_contract(&store);
}
