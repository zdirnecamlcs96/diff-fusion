/**
 * Where the time goes. Run with `npx tsx tests/bench/profile.ts`; writes
 * bench-results/typescript/profile-{decide,sync}.json.
 *
 * profile-decide: CPU time to decide 1,000 records, by stage, for one kernel
 * call per record and for one `decide_batch` call.
 * profile-sync: API calls and virtual time to sync 10,000 records one at a
 * time and in a batch run, on the same data and the same simulated vendors.
 */
import { z } from "zod";
import { InMemoryAncestorStore } from "../../src/adapters/inMemoryAncestor.js";
import { InMemoryEscalationQueue } from "../../src/adapters/inMemoryEscalation.js";
import { TestMemoryAdapter } from "../../src/adapters/testMemory.js";
import { BatchOrchestrator } from "../../src/application/batchOrchestrator.js";
import { Orchestrator, applyResolution, same } from "../../src/application/orchestrator.js";
import {
  buildPolicyDocument,
  parsePolicyDocument,
} from "../../src/application/policy/declaration.js";
import { MergeContext, resolve } from "../../src/application/policy/index.js";
import { threeWayDiffSplit } from "../../src/domain/diff/threeWay.js";
import type { JsonValue } from "../../src/domain/types.js";
import { decideOutputSchema } from "../../src/generated/decideBatchOutput.js";
import { kernelDecideBatchRaw, kernelThreeWayDiffSplitRaw } from "../../src/kernel.js";
import { AncestorKey, SyncState } from "../../src/ports/ancestor.js";
import {
  POLICIES,
  SEED,
  editA,
  editB,
  mulberry32,
  percentiles,
  pick,
  record,
  writeResult,
} from "./data.js";

const policies = buildPolicyDocument(parsePolicyDocument(POLICIES));

function p50(f: () => void): number {
  for (let i = 0; i < 3; i++) f(); // warm-up
  const samples: number[] = [];
  for (let i = 0; i < 15; i++) {
    const t = performance.now();
    f();
    samples.push(performance.now() - t);
  }
  return percentiles(samples).p50;
}

function profileDecide(changed: number) {
  const n = 1000;
  const rng = mulberry32(SEED);
  const inA = new Set(pick(rng, n, changed));
  const inB = new Set(pick(rng, n, changed));
  const items = Array.from({ length: n }, (_, i) => {
    const base = record(i);
    const a: JsonValue = inA.has(i) ? { ...base, ...Object.fromEntries(editA(base)) } : base;
    const b: JsonValue = inB.has(i) ? { ...base, ...Object.fromEntries(editB(base, i)) } : base;
    return { canonical_id: `r${i}`, agreed: base as JsonValue, base_a: base, a, base_b: base, b };
  });
  const ctx = new MergeContext("sys_a", "sys_b");

  // One kernel call per record, as both orchestrators do it.
  const encode = () =>
    items.map((it) => [it.agreed, it.base_a, it.a, it.base_b, it.b].map((d) => JSON.stringify(d)));
  const docs = encode();
  const diff = () => docs.map((d) => kernelThreeWayDiffSplitRaw(d[0]!, d[1]!, d[2]!, d[3]!, d[4]!));
  const diffs = diff();
  const singleEncode = p50(encode);
  const singleKernel = p50(diff);
  const singleTotal = p50(() => {
    for (const it of items) {
      const log = threeWayDiffSplit(it.agreed, it.base_a, it.a, it.base_b, it.b);
      if (log.changes.length > 0) applyResolution(it.agreed, resolve(log, policies, ctx));
    }
  });

  // One decide_batch call for all records.
  const pol = JSON.stringify(POLICIES);
  const sys = JSON.stringify({ system_a: "sys_a", system_b: "sys_b" });
  const input = JSON.stringify(items);
  const call = () => kernelDecideBatchRaw(input, pol, sys);
  const output = call();
  const parsed = JSON.parse(output);
  const schema = z.array(decideOutputSchema);
  const batchTotal = p50(() => {
    schema.parse(JSON.parse(kernelDecideBatchRaw(JSON.stringify(items), pol, sys)));
  });

  return {
    records: n,
    changedPerSide: changed,
    single: {
      totalMs: singleTotal,
      encodeMs: singleEncode,
      kernelMs: singleKernel,
      // Decode the changes, then resolve and apply them.
      restMs: singleTotal - singleEncode - singleKernel,
      bytesIn: docs.flat().reduce((s, d) => s + d.length, 0),
      bytesOut: diffs.reduce((s, d) => s + d.length, 0),
    },
    batch: {
      totalMs: batchTotal,
      encodeMs: p50(() => {
        JSON.stringify(items);
      }),
      kernelMs: p50(call),
      decodeMs: p50(() => {
        JSON.parse(output);
      }),
      validateMs: p50(() => {
        schema.parse(parsed);
      }),
      bytesIn: input.length,
      bytesOut: output.length,
    },
  };
}

const ET = "bench";
const N = 10_000;
const LATENCY_MS = 200;
const RATE = 10;

/** Two vendors holding `N` records; about 5% edited on each side. */
function world(maxBatch: number) {
  const rng = mulberry32(SEED);
  const side = (name: string) =>
    new TestMemoryAdapter(name)
      .withMaxBatchSize(maxBatch)
      .withLatencyMs(LATENCY_MS)
      .withRateLimit(RATE);
  const [a, b] = [side("sys_a"), side("sys_b")];
  const store = new InMemoryAncestorStore();
  for (let i = 0; i < N; i++) {
    const doc = record(i);
    a.seed(ET, `r${i}`, doc);
    b.seed(ET, `r${i}`, doc);
    store.seed(new AncestorKey(ET, `r${i}`), new SyncState(doc, 0));
  }
  const inA = pick(rng, N, 0.05);
  const inB = pick(rng, N, 0.05);
  const edit = () => {
    for (const i of inA) a.userEdit(ET, `r${i}`, editA(record(i)));
    for (const i of inB) b.userEdit(ET, `r${i}`, editB(record(i), i));
  };
  const changed = [...new Set([...inA, ...inB])].map((i) => `r${i}`);
  // Each side's clock moves only on its own calls, so the slower side counts.
  const nowMs = () => Math.max(a.clockMs(), b.clockMs());
  const measure = async (f: () => Promise<unknown>) => {
    const [ca, cb, t0, w0] = [a.apiCalls(), b.apiCalls(), nowMs(), performance.now()];
    await f();
    const [da, db] = [new Map(a.records(ET)), new Map(b.records(ET))];
    return {
      apiCalls: a.apiCalls() - ca + b.apiCalls() - cb,
      virtualSeconds: (nowMs() - t0) / 1000,
      cpuMs: performance.now() - w0,
      recordsThatDiffer: [...da].filter(([id, v]) => !same(v, db.get(id)!)).length,
    };
  };
  return { a, b, store, edit, changed, nowMs, measure };
}

async function oneByOne(changedOnly: boolean) {
  const w = world(1);
  w.edit();
  const orch = new Orchestrator(w.a, w.b, w.store, policies, new InMemoryEscalationQueue());
  const ids = changedOnly ? w.changed : Array.from({ length: N }, (_, i) => `r${i}`);
  return w.measure(async () => {
    for (const id of ids) await orch.runCycleAt(ET, id, 1);
  });
}

async function batchRun() {
  const w = world(100);
  const limit = { requestsPerSecond: RATE, burst: RATE };
  const orch = new BatchOrchestrator({
    sideA: w.a,
    sideB: w.b,
    store: w.store,
    policies: POLICIES,
    clock: {
      nowMs: w.nowMs,
      sleep: async (ms) => {
        w.a.advanceClock(ms);
        w.b.advanceClock(ms);
      },
    },
    random: mulberry32(SEED + 1),
    rateLimits: { sys_a: limit, sys_b: limit },
  });
  await orch.runBatch(ET, { kind: "ChangedSince" }); // sets the cursors
  w.edit();
  return w.measure(() => orch.runBatch(ET, { kind: "ChangedSince" }));
}

writeResult("profile-decide", { p50Of: 15, workloads: [profileDecide(0.1), profileDecide(1)] });
writeResult("profile-sync", {
  records: N,
  latencyMs: LATENCY_MS,
  rateLimitPerSecond: RATE,
  batchSize: 100,
  oneByOneAllRecords: await oneByOne(false),
  oneByOneChangedRecords: await oneByOne(true),
  batchRun: await batchRun(),
});
