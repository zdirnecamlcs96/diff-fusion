/**
 * Kernel scenarios and the decide-batch gate. Run with
 * `npx tsx tests/bench/kernel.ts`; writes bench-results/kernel-*.json and
 * bench-results/decide-batch.json.
 */
import { applyResolution } from "../../src/application/orchestrator.js";
import {
  buildPolicyDocument,
  parsePolicyDocument,
} from "../../src/application/policy/declaration.js";
import { MergeContext, resolve } from "../../src/application/policy/index.js";
import { threeWayDiffSplit } from "../../src/domain/diff/threeWay.js";
import type { JsonValue } from "../../src/domain/types.js";
import {
  kernelDecideBatch,
  kernelDecideBatchRaw,
  kernelThreeWayDiffSplitRaw,
} from "../../src/kernel.js";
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

const policyMap = buildPolicyDocument(parsePolicyDocument(POLICIES));
const ctx = new MergeContext("sys_a", "sys_b");

interface Item {
  canonical_id: string;
  agreed: JsonValue;
  base_a: JsonValue;
  a: JsonValue;
  base_b: JsonValue;
  b: JsonValue;
}

/** The single-record path, as `Orchestrator.runCycleAt` runs it. */
function single(it: Item): JsonValue | undefined {
  const changelog = threeWayDiffSplit(it.agreed, it.base_a, it.a, it.base_b, it.b);
  const resolution = resolve(changelog, policyMap, ctx);
  return resolution.isClean() ? applyResolution(it.agreed, resolution) : undefined;
}

function time(f: () => void, runs: number): number[] {
  for (let i = 0; i < 3; i++) f(); // warm-up
  const out: number[] = [];
  for (let i = 0; i < runs; i++) {
    const t = performance.now();
    f();
    out.push(performance.now() - t);
  }
  return out;
}

function patched(doc: Record<string, JsonValue>, changes: Array<[string, JsonValue]>) {
  return { ...doc, ...Object.fromEntries(changes) };
}

/** One record of `fields` fields with `changed` fields edited on A. */
function kernelItem(fields: number, items: number, changed: number, changedItems: number): Item {
  const base = record(1, fields, items);
  const a: Record<string, JsonValue> = { ...base };
  for (let j = 0; j < changed; j++) a[`f${j}`] = (base[`f${j}`] as number) + 1;
  if (changedItems > 0) {
    a.lines = (base.lines as Array<Record<string, JsonValue>>).map((l, k) =>
      k < changedItems ? { ...l, qty: (l.qty as number) + 1 } : l,
    );
  }
  return {
    canonical_id: "r1",
    agreed: base,
    base_a: base,
    a,
    base_b: base,
    b: base,
  };
}

function kernelScenario(name: string, item: Item, runs: number) {
  const before = process.memoryUsage().heapUsed;
  const { p50, p99 } = percentiles(time(() => single(item), runs));
  writeResult(name, {
    records: 1,
    p50Ms: p50,
    p99Ms: p99,
    heapBytesPerRecord: Math.max(0, process.memoryUsage().heapUsed - before),
  });
}

kernelScenario("kernel-small", kernelItem(5, 0, 1, 0), 2000);
kernelScenario("kernel-wide", kernelItem(500, 0, 10, 0), 200);
kernelScenario("kernel-lines", kernelItem(50, 200, 0, 5), 200);

// decide-batch: 1,000 records of 50 fields, 10% changed per side.
const rng = mulberry32(SEED);
const n = 1000;
const changedA = new Set(pick(rng, n, 0.1));
const changedB = new Set(pick(rng, n, 0.1));
const items: Item[] = Array.from({ length: n }, (_, i) => {
  const base = record(i);
  return {
    canonical_id: `r${i}`,
    agreed: base,
    base_a: base,
    a: changedA.has(i) ? patched(base, editA(base)) : base,
    base_b: base,
    b: changedB.has(i) ? patched(base, editB(base, i)) : base,
  };
});
const runs = 15;
const singleMs = percentiles(time(() => items.forEach(single), runs));
const batchMs = percentiles(
  time(
    () =>
      kernelDecideBatch(items, POLICIES, {
        system_a: "sys_a",
        system_b: "sys_b",
      }),
    runs,
  ),
);
// Where the time goes: the wasm calls alone, without JSON.stringify or
// output validation. A batch still parses and diffs every record, so the
// single path's wasm time bounds how fast a batch can be.
const docs = items.map((it) =>
  [it.agreed, it.base_a, it.a, it.base_b, it.b].map((d) => JSON.stringify(d)),
);
const input = JSON.stringify(items);
const pol = JSON.stringify(POLICIES);
const wire = JSON.stringify({ system_a: "sys_a", system_b: "sys_b" });
const singleWasm = percentiles(
  time(() => docs.map((d) => kernelThreeWayDiffSplitRaw(d[0]!, d[1]!, d[2]!, d[3]!, d[4]!)), runs),
);
const batchWasm = percentiles(time(() => kernelDecideBatchRaw(input, pol, wire), runs));
const speedup = singleMs.p50 / batchMs.p50;
writeResult("decide-batch", {
  records: n,
  singleP50Ms: singleMs.p50,
  singleP99Ms: singleMs.p99,
  batchP50Ms: batchMs.p50,
  batchP99Ms: batchMs.p99,
  singleWasmOnlyP50Ms: singleWasm.p50,
  batchWasmOnlyP50Ms: batchWasm.p50,
  speedup,
  gate: "decideBatch at least 3x faster than single calls",
  gatePassed: speedup >= 3,
  decision: speedup >= 3 ? "use decideBatch" : "keep the single-record path",
});
