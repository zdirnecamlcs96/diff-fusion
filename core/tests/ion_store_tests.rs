//! Plan § 7.3: the optional Ion formats of the filesystem store.
//! Run with `cargo test --features ion`.
#![cfg(feature = "ion")]

use diff_fusion::adapters::filesystem_ancestor::{FilesystemAncestorStore, Format};
use diff_fusion::adapters::ion_codec::{ion_to_json, json_to_ion};
use diff_fusion::ports::ancestor::{AncestorKey, AncestorStore, Checkpoint, Fence, Link, LinkEntry, LinkStatus, SyncState};
use diff_fusion::ports::conformance::{
    assert_ancestor_store_contract, assert_batch_store_contract, assert_link_store_contract,
};
use ion_rs::{Element, IonType};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const IONS: [Format; 2] = [Format::IonText, Format::IonBinary];

fn fresh_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("df-ion-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn spec(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec").join(rel)
}

fn fixture() -> Value {
    serde_json::from_str(&std::fs::read_to_string(spec("fixtures/ion-store/expected.json")).unwrap()).unwrap()
}

#[test]
fn every_vector_document_round_trips_through_ion_text_and_binary() {
    let mut n = 0;
    for file in ["vectors/kernel-vectors.json", "vectors/decide-batch-vectors.json"] {
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(spec(file)).unwrap()).unwrap();
        for list in doc.as_object().unwrap().values() {
            for v in list.as_array().into_iter().flatten() {
                for s in v.as_object().unwrap().values().filter_map(Value::as_str) {
                    let Ok(j) = serde_json::from_str::<Value>(s) else { continue };
                    for format in IONS {
                        let back = ion_to_json(&json_to_ion(&j, None, format).unwrap()).unwrap();
                        assert_eq!(back.to_string(), j.to_string(), "{file} {format:?}");
                        n += 1;
                    }
                }
            }
        }
    }
    assert!(n >= 700, "only {n} round trips");
}

#[test]
fn schema_types_map_to_ion_decimal_timestamp_and_typed_nulls() {
    let f = fixture();
    let schema = &f["cif_schema"];
    let record = json!({"price": "0.10", "due": "2024-01-02T03:04:05Z", "note": "2024-01-02",
        "lines": [{"amount": "1.50"}], "qty": null, "bad": "x"});
    for format in IONS {
        let bytes = json_to_ion(&record, Some(schema), format).unwrap();
        let e = Element::read_one(&bytes).unwrap();
        let s = e.as_struct().unwrap();
        let ty = |k: &str| s.get(k).unwrap().ion_type();
        assert_eq!(ty("price"), IonType::Decimal);
        assert_eq!(ty("due"), IonType::Timestamp);
        // Untyped (string-typed) text is never guessed to be a date.
        assert_eq!(ty("note"), IonType::String);
        assert!(s.get("qty").unwrap().is_null());
        assert_eq!(ty("qty"), IonType::Float, "null.float from the schema type");
        let line = s.get("lines").unwrap().as_list().unwrap().get(0).unwrap().as_struct().unwrap();
        assert_eq!(line.get("amount").unwrap().ion_type(), IonType::Decimal);
        // Exact digits back.
        assert_eq!(ion_to_json(&bytes).unwrap(), record);
    }
    // Typed nulls for decimal and datetime; Absent stays omitted.
    let bytes = json_to_ion(&json!({"price": null, "due": null}), Some(schema), Format::IonText).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("null.decimal") && text.contains("null.timestamp"), "{text}");
    assert!(!text.contains("note"));
    // A string that is not a valid decimal stays a string.
    let bytes = json_to_ion(&json!({"price": "1e3"}), Some(schema), Format::IonBinary).unwrap();
    assert_eq!(Element::read_one(&bytes).unwrap().as_struct().unwrap().get("price").unwrap().ion_type(), IonType::String);
}

#[test]
fn the_store_conformance_suites_pass_with_each_ion_format() {
    for format in IONS {
        let open = |name: &str| FilesystemAncestorStore::open(fresh_dir(&format!("{name}-{format:?}"))).unwrap().with_format(format);
        assert_ancestor_store_contract(&open("cas"));
        assert_batch_store_contract(&open("batch"));
        assert_link_store_contract(&open("links"));
    }
}

/// Every file under `dir`, by relative path.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.insert(p.strip_prefix(dir).unwrap().to_path_buf(), std::fs::read(&p).unwrap());
            }
        }
    }
    out
}

#[test]
fn converting_a_store_to_ion_and_back_changes_nothing() {
    let f = fixture();
    let et = f["entity_type"].as_str().unwrap();
    let dir = fresh_dir("convert");
    let json_store = FilesystemAncestorStore::open(&dir).unwrap().with_cif_schema(et, f["cif_schema"].clone());
    for s in f["states"].as_array().unwrap() {
        let state: SyncState = serde_json::from_value(s["state"].clone()).unwrap();
        json_store.compare_and_put(AncestorKey::new(et, s["canonical_id"].as_str().unwrap()), None, state).unwrap();
    }
    let token = json_store.acquire_lease("batch:invoice", 1000, 1).unwrap().unwrap();
    let fence = Fence { name: "batch:invoice".into(), token, now_ms: 2 };
    json_store.put_checkpoint("batch:invoice", &Checkpoint::default(), &fence).unwrap();
    let link = Link { a_id: Some("A-1".into()), b_id: None, status: LinkStatus::PendingCreateB, seq: 1 };
    json_store
        .compare_and_put_links(vec![LinkEntry { key: AncestorKey::new(et, "INV-1"), expected_seq: None, link }], &fence)
        .unwrap();
    let before = snapshot(&dir);

    for format in IONS {
        let ion = FilesystemAncestorStore::open(&dir).unwrap().with_format(format).with_cif_schema(et, f["cif_schema"].clone());
        assert_eq!(ion.convert_files().unwrap(), before.len());
        for (path, bytes) in snapshot(&dir) {
            assert_ne!(bytes, before[&path], "{path:?} still JSON after converting to {format:?}");
        }
        for s in f["states"].as_array().unwrap() {
            let key = AncestorKey::new(et, s["canonical_id"].as_str().unwrap());
            let want: SyncState = serde_json::from_value(s["state"].clone()).unwrap();
            assert_eq!(ion.get(&key).unwrap().unwrap(), want);
        }
        assert_eq!(json_store.convert_files().unwrap(), before.len());
        assert_eq!(snapshot(&dir), before, "back to JSON byte for byte");
    }
}

#[test]
fn the_cli_converts_a_store_directory() {
    let dir = fresh_dir("cli");
    let store = FilesystemAncestorStore::open(&dir).unwrap();
    store.compare_and_put(AncestorKey::new("po", "1"), None, SyncState::new(json!({"q": 1}), 5)).unwrap();
    let before = snapshot(&dir);
    let run = |to: &str| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_diff-fusion"))
            .args(["store-convert", dir.to_str().unwrap(), "--to", to])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    run("ion-binary");
    assert_ne!(snapshot(&dir), before);
    run("json");
    assert_eq!(snapshot(&dir), before);
}

/// Plan § 7.3: files written by either runtime read back the same here.
#[test]
fn files_written_by_rust_and_typescript_read_back_identically() {
    let f = fixture();
    let et = f["entity_type"].as_str().unwrap();
    for runtime in ["rust", "typescript"] {
        for format in IONS {
            let dir = spec(&format!("fixtures/ion-store/{runtime}/{format:?}"));
            assert!(dir.is_dir(), "missing fixture {dir:?}");
            let store = FilesystemAncestorStore::open(&dir).unwrap().with_format(format).with_cif_schema(et, f["cif_schema"].clone());
            for s in f["states"].as_array().unwrap() {
                let key = AncestorKey::new(et, s["canonical_id"].as_str().unwrap());
                let want: SyncState = serde_json::from_value(s["state"].clone()).unwrap();
                assert_eq!(store.get(&key).unwrap(), Some(want), "{runtime} {format:?} {key:?}");
            }
        }
    }
}
