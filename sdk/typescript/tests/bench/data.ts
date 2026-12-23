/**
 * Deterministic benchmark data. Results go to
 * bench-results/typescript/<scenario>.json. `core/examples/bench_batch.rs`
 * generates the same records and picks the same ids (same seed, same
 * mulberry32), so the Rust and TS results describe the same workload.
 */
import { execSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { arch, cpus, platform, totalmem } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import type { JsonValue } from "../../src/domain/types.js";

export const SEED = 42;

/** mulberry32: a tiny seeded generator, easy to port bit-for-bit. */
export function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** A record with `fields` top-level fields; `lines` holds `items` keyed rows. */
export function record(i: number, fields = 50, items = 20): Record<string, JsonValue> {
  const r: Record<string, JsonValue> = { qty: i, note: "n" };
  if (items > 0) {
    r.lines = Array.from({ length: items }, (_, k) => ({
      id: `L${k}`,
      sku: `s${k}`,
      qty: k,
    }));
  }
  for (let j = 0; Object.keys(r).length < fields; j++) r[`f${j}`] = (i * 31 + j) % 1000;
  return r;
}

/** Owned fields plus an additive counter: concurrent edits never conflict. */
export const POLICIES: JsonValue = {
  default: { kind: "owned_by", system: "sys_a" },
  fields: {
    qty: { kind: "additive" },
    note: { kind: "owned_by", system: "sys_b" },
    lines: {
      kind: "set_by_key",
      identity: ["sku"],
      a_anchor: "id",
      b_anchor: "id",
    },
  },
};

/** Side A's edit (`f0`, `qty`) and side B's edit (`note`, `qty`). */
export function editA(doc: Record<string, JsonValue>): Array<[string, JsonValue]> {
  return [
    ["f0", (doc.f0 as number) + 1],
    ["qty", (doc.qty as number) + 1],
  ];
}
export function editB(doc: Record<string, JsonValue>, i: number): Array<[string, JsonValue]> {
  return [
    ["note", `b${i}`],
    ["qty", (doc.qty as number) + 2],
  ];
}

/** Indices in [0, n) chosen with probability `p`, in order. */
export function pick(rng: () => number, n: number, p: number): number[] {
  const out: number[] = [];
  for (let i = 0; i < n; i++) if (rng() < p) out.push(i);
  return out;
}

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "../../../..");

/** Write `bench-results/<name>.json` with the commit and the machine. */
export function writeResult(name: string, metrics: Record<string, unknown>): void {
  let commit = "unknown";
  try {
    commit = execSync("git rev-parse HEAD", { cwd: ROOT }).toString().trim();
  } catch {}
  const dir = join(ROOT, "bench-results", "typescript");
  mkdirSync(dir, { recursive: true });
  const cpu = cpus()[0]?.model ?? "unknown";
  const out = {
    scenario: name,
    runtime: "typescript",
    commit,
    machine: {
      platform: platform(),
      arch: arch(),
      cpu,
      cpus: cpus().length,
      memoryBytes: totalmem(),
      node: process.version,
    },
    ...metrics,
  };
  writeFileSync(join(dir, `${name}.json`), `${JSON.stringify(out, null, 2)}\n`);
  console.log(JSON.stringify(out));
}

/** p50 and p99 of `samples` (ms). */
export function percentiles(samples: number[]): { p50: number; p99: number } {
  const s = [...samples].sort((x, y) => x - y);
  const at = (q: number) => s[Math.min(s.length - 1, Math.floor(q * s.length))]!;
  return { p50: at(0.5), p99: at(0.99) };
}
