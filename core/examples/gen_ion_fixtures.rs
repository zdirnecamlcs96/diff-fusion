//! Plan § 7.3: write spec/fixtures/ion-store/rust/{IonText,IonBinary}/ from
//! spec/fixtures/ion-store/expected.json. TypeScript reads them back
//! (and scripts/gen-ion-fixtures.ts writes the typescript/ twin).
//!
//! `cargo run --features ion --example gen_ion_fixtures`

use diff_fusion::adapters::filesystem_ancestor::{FilesystemAncestorStore, Format};
use diff_fusion::ports::ancestor::{AncestorKey, AncestorStore, SyncState};
use serde_json::Value;
use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/fixtures/ion-store");
    let f: Value = serde_json::from_str(&std::fs::read_to_string(root.join("expected.json")).unwrap()).unwrap();
    let et = f["entity_type"].as_str().unwrap();
    for format in [Format::IonText, Format::IonBinary] {
        let dir = root.join(format!("rust/{format:?}"));
        let store = FilesystemAncestorStore::open(&dir).unwrap().with_format(format).with_cif_schema(et, f["cif_schema"].clone());
        for s in f["states"].as_array().unwrap() {
            let key = AncestorKey::new(et, s["canonical_id"].as_str().unwrap());
            let state: SyncState = serde_json::from_value(s["state"].clone()).unwrap();
            // On a rerun, replace the file in place.
            let expected = store.get(&key).unwrap().map(|old| old.seq);
            store.compare_and_put(key, expected, state).unwrap();
        }
        println!("wrote {}", dir.display());
    }
}
