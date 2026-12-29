/**
 * End-to-end scenarios: e2e-steady, e2e-burst, e2e-flaky.
 * Run with `npx tsx tests/bench/e2e.ts [scenario...]`; writes
 * bench-results/<scenario>.json. Latency and the rate limit run on the
 * test adapter's virtual clock, so a run takes seconds, not hours.
 */
import { InMemoryAncestorStore } from "../../src/adapters/inMemoryAncestor.js";
import { TestMemoryAdapter } from "../../src/adapters/testMemory.js";
import {
  BatchOrchestrator,
  type BatchOrchestratorConfig,
} from "../../src/application/batchOrchestrator.js";
import { same } from "../../src/application/orchestrator.js";
import type { JsonValue } from "../../src/domain/types.js";
import { AncestorKey, SyncState } from "../../src/ports/ancestor.js";
import { POLICIES, SEED, editA, editB, mulberry32, pick, record, writeResult } from "./data.js";

const ET = "bench";
const N = 10_000;
const BATCH = 100;
const LATENCY_MS = 200;
const RATE = 10;
const id = (i: number) => `r${i}`;

interface Scenario {
  name: string;
  /** Fraction of records edited on each side. */
  changed: number;
  /** Both sides edit the same records. */
  sameRecords: boolean;
  /** Fractions of upserts that fail, and that time out after landing (run 1). */
  failures: number;
  timeouts: number;
}

const SCENARIOS: Scenario[] = [
  {
    name: "e2e-steady",
    changed: 0.05,
    sameRecords: false,
    failures: 0,
    timeouts: 0,
  },
  {
    name: "e2e-burst",
    changed: 0.6,
    sameRecords: true,
    failures: 0,
    timeouts: 0,
  },
  {
    name: "e2e-flaky",
    changed: 0.1,
    sameRecords: false,
    failures: 0.02,
    timeouts: 0.01,
  },
];

async function run(s: Scenario) {
  const wall = performance.now();
  const rng = mulberry32(SEED);
  const a = new TestMemoryAdapter("sys_a")
    .withMaxBatchSize(BATCH)
    .withLatencyMs(LATENCY_MS)
    .withRateLimit(RATE);
  const b = new TestMemoryAdapter("sys_b")
    .withMaxBatchSize(BATCH)
    .withLatencyMs(LATENCY_MS)
    .withRateLimit(RATE);
  const store = new InMemoryAncestorStore();
  for (let i = 0; i < N; i++) {
    const doc = record(i);
    a.seed(ET, id(i), doc);
    b.seed(ET, id(i), doc);
    store.seed(new AncestorKey(ET, id(i)), new SyncState(doc, 0));
  }
  const limit = { requestsPerSecond: RATE, burst: RATE };
  const config: BatchOrchestratorConfig = {
    sideA: a,
    sideB: b,
    store,
    policies: POLICIES,
    clock: {
      nowMs: () => Math.max(a.clockMs(), b.clockMs()),
      sleep: async (ms) => {
        a.advanceClock(ms);
        b.advanceClock(ms);
      },
    },
    random: mulberry32(SEED + 1),
    rateLimits: { sys_a: limit, sys_b: limit },
  };
  const batch = () => new BatchOrchestrator(config).runBatch(ET, { kind: "ChangedSince" });
  // Run 0 sets the cursors; it is not measured.
  await batch();

  const changedA = pick(rng, N, s.changed);
  const changedB = s.sameRecords ? changedA : pick(rng, N, s.changed);
  for (const i of changedA) a.userEdit(ET, id(i), editA(record(i)));
  for (const i of changedB) b.userEdit(ET, id(i), editB(record(i), i));
  const changed = [...new Set([...changedA, ...changedB])].map(id);
  for (const side of [a, b]) {
    side.failUpsertsFor(pick(rng, N, s.failures).map(id));
    side.timeoutUpsertsFor(pick(rng, N, s.timeouts).map(id));
  }

  const runs: Array<{ run: number; apiCalls: { a: number; b: number } } & Record<string, unknown>> =
    [];
  const converged: number[] = [];
  for (let r = 1; r <= 2; r++) {
    const [a0, b0, t0, w0] = [a.apiCalls(), b.apiCalls(), config.clock!.nowMs(), performance.now()];
    const report = await batch();
    runs.push({
      run: r,
      apiCalls: { a: a.apiCalls() - a0, b: b.apiCalls() - b0 },
      virtualMs: config.clock!.nowMs() - t0,
      wallMs: performance.now() - w0,
      synced: report.synced,
      escalated: report.escalated,
      failed: report.failed.length,
    });
    converged.push(await countConverged(store, a, b, changed));
    // Injected failures are transient: they are gone by the next run.
    a.clearInjectedFailures();
    b.clearInjectedFailures();
  }

  const live = Math.max(a.records(ET).length, b.records(ET).length);
  const perRecord = (k: "a" | "b") => runs.reduce((sum, r) => sum + r.apiCalls[k], 0) / N;
  writeResult(s.name, {
    records: N,
    changedRecords: changed.length,
    batchSize: BATCH,
    latencyMs: LATENCY_MS,
    rateLimitPerSecond: RATE,
    runs,
    // Both measured runs, over all records.
    apiCallsPerRecordPerSide: { a: perRecord("a"), b: perRecord("b") },
    convergedAfterRun1: converged[0],
    convergedAfterRun2: converged[1],
    duplicates: live - N,
    peakRssBytes: process.resourceUsage().maxRSS * 1024,
    wallMs: performance.now() - wall,
  });
}

/** Changed records whose two sides equal `agreed` with nothing pending. */
async function countConverged(
  store: InMemoryAncestorStore,
  a: TestMemoryAdapter,
  b: TestMemoryAdapter,
  ids: string[],
) {
  const docsA = new Map<string, JsonValue>(a.records(ET));
  const docsB = new Map<string, JsonValue>(b.records(ET));
  const states = await store.getMany(ids.map((cid) => new AncestorKey(ET, cid)));
  return ids.filter((cid, k) => {
    const st = states[k];
    return (
      st !== undefined &&
      st.pendingA.length === 0 &&
      st.pendingB.length === 0 &&
      same(docsA.get(cid)!, st.agreed) &&
      same(docsB.get(cid)!, st.agreed)
    );
  }).length;
}

const only = process.argv.slice(2);
for (const s of SCENARIOS) if (only.length === 0 || only.includes(s.name)) await run(s);
