//! Plan § 5.1 end-to-end scenarios (e2e-steady, e2e-burst, e2e-flaky) for
//! the Rust batch orchestrator. Mirrors sdk/typescript/tests/bench/e2e.ts
//! and uses the same data (benches/data.rs).
//!
//! `cargo run --release --example bench_batch [scenario...]` writes
//! bench-results/rust/<scenario>.json. Latency and the rate limit run on the
//! test adapter's virtual clock, so a run takes seconds, not hours.

#[path = "../benches/data.rs"]
mod data;

use async_trait::async_trait;
use diff_fusion::adapters::in_memory_ancestor::InMemoryAncestorStore;
use diff_fusion::adapters::test_memory::TestMemoryAdapter;
use diff_fusion::application::batch_orchestrator::{BatchClock, BatchInput, BatchOrchestrator, RateLimit};
use diff_fusion::domain::compare::compare_json;
use diff_fusion::ports::ancestor::{AncestorKey, AncestorStore, SyncState};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Instant;

const ET: &str = "bench";
const N: usize = 10_000;
const BATCH: usize = 100;
const LATENCY_MS: u64 = 200;
const RATE: usize = 10;

fn id(i: usize) -> String {
    format!("r{i}")
}

struct Scenario {
    name: &'static str,
    /// Fraction of records edited on each side.
    changed: f64,
    /// Both sides edit the same records.
    same_records: bool,
    /// Fractions of upserts that fail, and that time out after landing (run 1).
    failures: f64,
    timeouts: f64,
}

const SCENARIOS: [Scenario; 3] = [
    Scenario { name: "e2e-steady", changed: 0.05, same_records: false, failures: 0.0, timeouts: 0.0 },
    Scenario { name: "e2e-burst", changed: 0.6, same_records: true, failures: 0.0, timeouts: 0.0 },
    Scenario { name: "e2e-flaky", changed: 0.1, same_records: false, failures: 0.02, timeouts: 0.01 },
];

struct VClock(TestMemoryAdapter, TestMemoryAdapter);

#[async_trait]
impl BatchClock for VClock {
    fn now_ms(&self) -> u64 {
        self.0.clock_ms().max(self.1.clock_ms())
    }
    async fn sleep(&self, ms: u64) {
        self.0.advance_clock(ms);
        self.1.advance_clock(ms);
    }
}

async fn run(s: &Scenario) -> Value {
    let wall = Instant::now();
    let mut rng = data::Mulberry32::new(data::SEED);
    let adapter = |name: &str| {
        TestMemoryAdapter::new(name).with_max_batch_size(BATCH).with_latency_ms(LATENCY_MS).with_rate_limit(RATE)
    };
    let (a, b) = (adapter("sys_a"), adapter("sys_b"));
    let store = Arc::new(InMemoryAncestorStore::new());
    for i in 0..N {
        let doc = data::record(i, 50, 20);
        a.seed(ET, &id(i), doc.clone());
        b.seed(ET, &id(i), doc.clone());
        store.compare_and_put(AncestorKey::new(ET, id(i)), None, SyncState::new(doc, 0)).unwrap();
    }
    let limit = RateLimit { requests_per_second: RATE as f64, burst: RATE as f64 };
    let jitter = Mutex::new(data::Mulberry32::new(data::SEED + 1));
    let jitter = Arc::new(jitter);
    let clock = Arc::new(VClock(a.clone(), b.clone()));
    let orch = BatchOrchestrator::new(a.clone(), b.clone(), store.clone(), serde_json::from_value(data::policies()).unwrap())
        .with_clock(clock.clone())
        .with_random(move || jitter.lock().unwrap().next_f64())
        .with_rate_limits(HashMap::from([("sys_a".to_string(), limit), ("sys_b".to_string(), limit)]));
    // Run 0 sets the cursors; it is not measured.
    orch.run_batch(ET, BatchInput::ChangedSince).await.unwrap();

    let changed_a = data::pick(&mut rng, N, s.changed);
    let changed_b = if s.same_records { changed_a.clone() } else { data::pick(&mut rng, N, s.changed) };
    for &i in &changed_a {
        a.user_edit(ET, &id(i), &data::edit_a(&data::record(i, 50, 20)));
    }
    for &i in &changed_b {
        b.user_edit(ET, &id(i), &data::edit_b(&data::record(i, 50, 20), i));
    }
    let changed: Vec<String> =
        changed_a.iter().chain(&changed_b).copied().collect::<BTreeSet<_>>().into_iter().map(id).collect();
    for side in [&a, &b] {
        let mut ids = |p| data::pick(&mut rng, N, p).into_iter().map(id).collect::<Vec<_>>();
        let failing = ids(s.failures);
        side.fail_upserts_for(&failing.iter().map(String::as_str).collect::<Vec<_>>());
        let timing_out = ids(s.timeouts);
        side.timeout_upserts_for(&timing_out.iter().map(String::as_str).collect::<Vec<_>>());
    }

    let mut runs = Vec::new();
    let mut converged = Vec::new();
    let mut per_side = (0u64, 0u64);
    for r in 1..=2 {
        let (a0, b0, t0, w0) = (a.api_calls(), b.api_calls(), clock.now_ms(), Instant::now());
        let report = orch.run_batch(ET, BatchInput::ChangedSince).await.unwrap();
        let (ca, cb) = (a.api_calls() - a0, b.api_calls() - b0);
        per_side = (per_side.0 + ca, per_side.1 + cb);
        runs.push(json!({
            "run": r,
            "apiCalls": {"a": ca, "b": cb},
            "virtualMs": clock.now_ms() - t0,
            "wallMs": w0.elapsed().as_secs_f64() * 1000.0,
            "synced": report.synced,
            "escalated": report.escalated,
            "failed": report.failed.len(),
        }));
        converged.push(count_converged(&store, &a, &b, &changed));
        // Injected failures are transient: they are gone by the next run.
        a.clear_injected_failures();
        b.clear_injected_failures();
    }

    let live = a.records(ET).len().max(b.records(ET).len());
    json!({
        "records": N,
        "changedRecords": changed.len(),
        "batchSize": BATCH,
        "latencyMs": LATENCY_MS,
        "rateLimitPerSecond": RATE,
        "runs": runs,
        // Both measured runs, over all records.
        "apiCallsPerRecordPerSide": {"a": per_side.0 as f64 / N as f64, "b": per_side.1 as f64 / N as f64},
        "convergedAfterRun1": converged[0],
        "convergedAfterRun2": converged[1],
        "duplicates": live as i64 - N as i64,
        "peakRssBytes": peak_rss_bytes(),
        "wallMs": wall.elapsed().as_secs_f64() * 1000.0,
    })
}

/// Changed records whose two sides equal `agreed` with nothing pending.
fn count_converged(store: &InMemoryAncestorStore, a: &TestMemoryAdapter, b: &TestMemoryAdapter, ids: &[String]) -> usize {
    let docs_a: HashMap<_, _> = a.records(ET).into_iter().collect();
    let docs_b: HashMap<_, _> = b.records(ET).into_iter().collect();
    let same = |x: Option<&Value>, y: &Value| x.is_some_and(|x| compare_json(x, y).is_empty());
    ids.iter()
        .filter(|cid| {
            store.get(&AncestorKey::new(ET, cid.as_str())).unwrap().is_some_and(|st| {
                st.pending_a.is_empty()
                    && st.pending_b.is_empty()
                    && same(docs_a.get(*cid), &st.agreed)
                    && same(docs_b.get(*cid), &st.agreed)
            })
        })
        .count()
}

/// `getrusage(RUSAGE_SELF).ru_maxrss`, in bytes.
fn peak_rss_bytes() -> i64 {
    #[repr(C)]
    struct Rusage {
        times: [i64; 4],
        maxrss: i64,
        rest: [i64; 13],
    }
    unsafe extern "C" {
        fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    }
    let mut u = Rusage { times: [0; 4], maxrss: 0, rest: [0; 13] };
    // SAFETY: `Rusage` matches `struct rusage` on 64-bit Linux and macOS.
    if unsafe { getrusage(0, &mut u) } != 0 {
        return -1;
    }
    // macOS reports bytes, Linux KiB.
    if cfg!(target_os = "macos") { u.maxrss } else { u.maxrss * 1024 }
}

fn sh(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd).args(args).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

fn machine() -> Value {
    let cpu = if cfg!(target_os = "macos") {
        sh("sysctl", &["-n", "machdep.cpu.brand_string"])
    } else {
        sh("sh", &["-c", "grep -m1 'model name' /proc/cpuinfo | cut -d: -f2"])
    };
    json!({
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cpu": cpu,
        "cpus": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0),
    })
}

#[tokio::main]
async fn main() {
    let only: Vec<String> = std::env::args().skip(1).collect();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let dir = root.join("bench-results/rust");
    std::fs::create_dir_all(&dir).unwrap();
    let commit = sh("git", &["-C", root.to_str().unwrap(), "rev-parse", "HEAD"]);
    for s in SCENARIOS.iter().filter(|s| only.is_empty() || only.iter().any(|o| o == s.name)) {
        let mut out = json!({"scenario": s.name, "runtime": "rust", "commit": commit, "machine": machine()});
        out.as_object_mut().unwrap().extend(run(s).await.as_object().unwrap().clone());
        std::fs::write(dir.join(format!("{}.json", s.name)), format!("{}\n", serde_json::to_string_pretty(&out).unwrap())).unwrap();
        println!("{out}");
    }
}
