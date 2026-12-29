//! What a `decide_batch` call spends inside the kernel, by stage (native
//! build): `cargo run --release --example profile_decide`.
//! 1,000 records of 50 fields; 10% edited per side. p50 of 15.

#[path = "../benches/data.rs"]
#[allow(dead_code)]
mod data;

use diff_fusion::application::decide::{DecideInput, decide_batch};
use diff_fusion::application::policy::{MergeContext, declaration::PolicyDocument};
use diff_fusion::domain::diff::three_way_diff_split;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::hint::black_box;
use std::time::Instant;

fn p50<T>(mut f: impl FnMut() -> T) -> f64 {
    let mut ms: Vec<f64> = (0..18)
        .map(|_| {
            let t = Instant::now();
            black_box(f());
            t.elapsed().as_secs_f64() * 1000.0
        })
        .skip(3)
        .collect();
    ms.sort_by(f64::total_cmp);
    ms[ms.len() / 2]
}

fn main() {
    let n = 1000;
    let mut rng = data::Mulberry32::new(data::SEED);
    let (in_a, in_b) = (data::pick(&mut rng, n, 0.1), data::pick(&mut rng, n, 0.1));
    let items: Vec<DecideInput> = (0..n)
        .map(|i| {
            let base = data::record(i, 50, 20);
            let a = if in_a.contains(&i) { data::patched(&base, &data::edit_a(&base)) } else { base.clone() };
            let b = if in_b.contains(&i) { data::patched(&base, &data::edit_b(&base, i)) } else { base.clone() };
            DecideInput { canonical_id: format!("r{i}"), agreed: base.clone(), base_a: base.clone(), a, base_b: base, b }
        })
        .collect();
    let text = serde_json::to_string(
        &items.iter().map(|i| json!({"agreed": i.agreed, "base_a": i.base_a, "a": i.a, "base_b": i.base_b, "b": i.b})).collect::<Vec<_>>(),
    )
    .unwrap();
    let parsed: Value = serde_json::from_str(&text).unwrap();
    let doc: PolicyDocument = serde_json::from_value(data::policies()).unwrap();
    let (policies, ctx) = (doc.build(), MergeContext::new("sys_a", "sys_b"));
    let merged: Vec<Value> = decide_batch(&items, &policies, &ctx).into_iter().filter_map(|o| o.agreed_new).collect();

    let out = json!({
        "parseInputMs": p50(|| serde_json::from_str::<Vec<Value>>(&text).unwrap()),
        // The wire layer copies each parsed record into its typed form.
        "typedCopyMs": p50(|| serde_json::from_value::<Vec<HashMap<String, Value>>>(parsed.clone()).unwrap()) - p50(|| parsed.clone()),
        "diffMs": p50(|| items.iter().map(|i| three_way_diff_split(&i.agreed, &i.base_a, &i.a, &i.base_b, &i.b)).collect::<Vec<_>>()),
        "decideMs": p50(|| decide_batch(&items, &policies, &ctx)),
        "writeMergedMs": p50(|| serde_json::to_string(&merged).unwrap()),
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}
