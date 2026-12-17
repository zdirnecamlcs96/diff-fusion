//! Plan § 5.1 kernel scenarios with criterion: `cargo bench --bench kernel`.
//! Results go to target/criterion; the CI gates use the JSON from
//! `examples/bench_batch.rs` and `sdk/typescript/tests/bench/`.

#[path = "data.rs"]
mod data;

use criterion::{Criterion, criterion_group, criterion_main};
use diff_fusion::application::decide::{DecideInput, decide, decide_batch};
use diff_fusion::application::policy::{MergeContext, PolicyDocument};
use serde_json::Value;
use std::hint::black_box;

fn item(fields: usize, items: usize, changed: usize, changed_items: usize) -> DecideInput {
    let base = data::record(1, fields, items);
    let mut a = base.clone();
    for j in 0..changed {
        let k = format!("f{j}");
        a[&k] = Value::from(base[&k].as_u64().unwrap() + 1);
    }
    for k in 0..changed_items {
        a["lines"][k]["qty"] = Value::from(k + 1);
    }
    DecideInput { canonical_id: "r1".into(), agreed: base.clone(), base_a: base.clone(), a, base_b: base.clone(), b: base }
}

fn bench(c: &mut Criterion) {
    let doc: PolicyDocument = serde_json::from_value(data::policies()).unwrap();
    let policies = doc.build();
    let ctx = MergeContext::new("sys_a", "sys_b");
    for (name, it) in [
        ("kernel-small", item(5, 0, 1, 0)),
        ("kernel-wide", item(500, 0, 10, 0)),
        ("kernel-lines", item(50, 200, 0, 5)),
    ] {
        c.bench_function(name, |b| b.iter(|| decide(black_box(&it), &policies, &ctx)));
    }

    let mut rng = data::Mulberry32::new(data::SEED);
    let n = 1000;
    let ca = data::pick(&mut rng, n, 0.1);
    let cb = data::pick(&mut rng, n, 0.1);
    let items: Vec<DecideInput> = (0..n)
        .map(|i| {
            let base = data::record(i, 50, 20);
            let a = if ca.contains(&i) { data::patched(&base, &data::edit_a(&base)) } else { base.clone() };
            let b = if cb.contains(&i) { data::patched(&base, &data::edit_b(&base, i)) } else { base.clone() };
            DecideInput { canonical_id: format!("r{i}"), agreed: base.clone(), base_a: base.clone(), a, base_b: base, b }
        })
        .collect();
    c.bench_function("decide-batch", |b| b.iter(|| decide_batch(black_box(&items), &policies, &ctx)));
}

criterion_group!(benches, bench);
criterion_main!(benches);
