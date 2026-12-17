//! Plan § 6.2 / 3.3: batch, lease, checkpoint and link store rules for the
//! bundled Rust stores. Mirrors the TS assertBatchStoreContract /
//! assertLinkStoreContract.

use diff_fusion::adapters::filesystem_ancestor::FilesystemAncestorStore;
use diff_fusion::adapters::in_memory_ancestor::InMemoryAncestorStore;
use diff_fusion::ports::conformance::{assert_batch_store_contract, assert_link_store_contract};
use std::path::PathBuf;

fn fresh_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("df-batch-store-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn in_memory_store_meets_the_batch_and_link_rules() {
    assert_batch_store_contract(&InMemoryAncestorStore::new());
    assert_link_store_contract(&InMemoryAncestorStore::new());
}

#[test]
fn filesystem_store_meets_the_batch_and_link_rules() {
    assert_batch_store_contract(&FilesystemAncestorStore::open(fresh_dir("batch")).unwrap());
    assert_link_store_contract(&FilesystemAncestorStore::open(fresh_dir("links")).unwrap());
}

/// Lease, checkpoint and link files must not break the legacy migration.
#[test]
fn migration_skips_lease_checkpoint_and_link_files() {
    let store = FilesystemAncestorStore::open(fresh_dir("migrate")).unwrap();
    assert_batch_store_contract(&store);
    assert_link_store_contract(&store);
    assert_eq!(store.migrate_legacy_files().unwrap(), 0);
}
