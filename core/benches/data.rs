//! Plan § 5.1: deterministic benchmark data, shared by `benches/kernel.rs`
//! and `examples/bench_batch.rs`. A bit-for-bit port of
//! `sdk/typescript/tests/bench/data.ts` (same seed, same mulberry32), so
//! both runtimes benchmark the same workload.
#![allow(dead_code)]

use serde_json::{Map, Value, json};

pub const SEED: u32 = 42;

/// mulberry32, as in data.ts.
pub struct Mulberry32(u32);

impl Mulberry32 {
    pub fn new(seed: u32) -> Self {
        Self(seed)
    }

    pub fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let a = self.0;
        let mut t = (a ^ (a >> 15)).wrapping_mul(1 | a);
        t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
        f64::from(t ^ (t >> 14)) / 4_294_967_296.0
    }
}

/// A record with `fields` top-level fields; `lines` holds `items` keyed rows.
pub fn record(i: usize, fields: usize, items: usize) -> Value {
    let mut r = Map::new();
    r.insert("qty".into(), json!(i));
    r.insert("note".into(), json!("n"));
    if items > 0 {
        let lines: Vec<Value> = (0..items).map(|k| json!({"id": format!("L{k}"), "sku": format!("s{k}"), "qty": k})).collect();
        r.insert("lines".into(), Value::Array(lines));
    }
    let mut j = 0;
    while r.len() < fields {
        r.insert(format!("f{j}"), json!((i * 31 + j) % 1000));
        j += 1;
    }
    Value::Object(r)
}

/// Owned fields plus an additive counter: concurrent edits never conflict.
pub fn policies() -> Value {
    json!({
        "default": {"kind": "owned_by", "system": "sys_a"},
        "fields": {
            "qty": {"kind": "additive"},
            "note": {"kind": "owned_by", "system": "sys_b"},
            "lines": {"kind": "set_by_key", "identity": ["sku"], "a_anchor": "id", "b_anchor": "id"},
        },
    })
}

/// Side A's edit (`f0`, `qty`).
pub fn edit_a(doc: &Value) -> Vec<(String, Value)> {
    vec![
        ("f0".into(), json!(doc["f0"].as_f64().unwrap() + 1.0)),
        ("qty".into(), json!(doc["qty"].as_f64().unwrap() + 1.0)),
    ]
}

/// Side B's edit (`note`, `qty`).
pub fn edit_b(doc: &Value, i: usize) -> Vec<(String, Value)> {
    vec![("note".into(), json!(format!("b{i}"))), ("qty".into(), json!(doc["qty"].as_f64().unwrap() + 2.0))]
}

/// Indices in [0, n) chosen with probability `p`, in order.
pub fn pick(rng: &mut Mulberry32, n: usize, p: f64) -> Vec<usize> {
    (0..n).filter(|_| rng.next_f64() < p).collect()
}

/// `doc` with `changes` applied at the top level.
pub fn patched(doc: &Value, changes: &[(String, Value)]) -> Value {
    let mut out = doc.clone();
    for (k, v) in changes {
        out[k] = v.clone();
    }
    out
}
