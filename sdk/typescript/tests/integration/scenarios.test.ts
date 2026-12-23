/**
 * Run every spec/scenarios/*.json. The Rust runner
 * (core/tests/scenario_tests.rs) runs the same files.
 */
import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { InMemoryAncestorStore } from "../../src/adapters/inMemoryAncestor.js";
import { InMemoryEscalationQueue } from "../../src/adapters/inMemoryEscalation.js";
import { TestMemoryAdapter } from "../../src/adapters/testMemory.js";
import { BatchOrchestrator } from "../../src/application/batchOrchestrator.js";
import { Orchestrator } from "../../src/application/orchestrator.js";
import {
  buildPolicyDocument,
  parsePolicyDocument,
} from "../../src/application/policy/declaration.js";
import type { JsonValue } from "../../src/domain/types.js";
import { kernelCompareJson } from "../../src/kernel.js";
import { AncestorKey, SyncState } from "../../src/ports/ancestor.js";

const DIR = join(dirname(fileURLToPath(import.meta.url)), "../../../../spec/scenarios");

type Side = "a" | "b";
type Step =
  | { op: "edit"; side: Side; id: string; set: Record<string, JsonValue> }
  | { op: "failUpserts" | "timeoutUpserts"; side: Side; ids: string[] }
  | { op: "clearFailures"; side: Side }
  | { op: "delete"; side: Side; id: string }
  | { op: "cycle"; id: string; expect?: "Synced" | "NoOp" | "Escalated" | "Error" }
  | { op: "concurrentCycles"; id: string; expectSynced: number }
  | { op: "batch"; expect?: Record<string, JsonValue> };
interface Scenario {
  name: string;
  orchestrator: "cycle" | "batch";
  entityType: string;
  policies: JsonValue;
  batchSize?: number;
  seed: Array<{ id: string; a?: JsonValue; b?: JsonValue; state?: JsonValue }>;
  steps: Step[];
  final: Record<
    string,
    { a?: JsonValue | null; b?: JsonValue | null; agreed?: JsonValue; settled?: boolean }
  >;
}

const same = (x: JsonValue | undefined, y: JsonValue | undefined) =>
  x === undefined || y === undefined ? x === y : kernelCompareJson(x, y).length === 0;

async function run(sc: Scenario) {
  const et = sc.entityType;
  const side = {
    a: new TestMemoryAdapter("sys_a").withMaxBatchSize(sc.batchSize ?? 1),
    b: new TestMemoryAdapter("sys_b").withMaxBatchSize(sc.batchSize ?? 1),
  };
  const store = new InMemoryAncestorStore();
  for (const s of sc.seed) {
    if (s.a !== undefined) side.a.seed(et, s.id, s.a);
    if (s.b !== undefined) side.b.seed(et, s.id, s.b);
    if (s.state !== undefined) store.seed(new AncestorKey(et, s.id), new SyncState(s.state, 0));
  }
  const cycle = () =>
    new Orchestrator(
      side.a,
      side.b,
      store,
      buildPolicyDocument(parsePolicyDocument(sc.policies)),
      new InMemoryEscalationQueue(),
    );
  const clock = {
    nowMs: () => Math.max(side.a.clockMs(), side.b.clockMs()),
    sleep: async (ms: number) => {
      side.a.advanceClock(ms);
      side.b.advanceClock(ms);
    },
  };
  let now = 1_700_000_000_000;
  const outcome = async (id: string) => {
    try {
      return (await cycle().runCycleAt(et, id, ++now)).kind;
    } catch {
      return "Error";
    }
  };

  for (const [n, step] of sc.steps.entries()) {
    const at = `${sc.name} step ${n} (${step.op})`;
    switch (step.op) {
      case "edit":
        await side[step.side].upsert(
          et,
          step.id,
          { kind: "Patch", changes: Object.entries(step.set) },
          undefined,
          new Uint8Array(32).fill(n + 1),
        );
        break;
      case "failUpserts":
        side[step.side].failUpsertsFor(step.ids);
        break;
      case "timeoutUpserts":
        side[step.side].timeoutUpsertsFor(step.ids);
        break;
      case "clearFailures":
        side[step.side].clearInjectedFailures();
        break;
      case "delete":
        side[step.side].deleteRecord(et, step.id);
        break;
      case "cycle": {
        const got = await outcome(step.id);
        if (step.expect !== undefined) expect(got, at).toBe(step.expect);
        break;
      }
      case "concurrentCycles": {
        const got = await Promise.all([outcome(step.id), outcome(step.id)]);
        expect(got.filter((o) => o === "Synced").length, at).toBe(step.expectSynced);
        break;
      }
      case "batch": {
        const report = await new BatchOrchestrator({
          sideA: side.a,
          sideB: side.b,
          store,
          policies: sc.policies,
          clock,
          random: () => 0.5,
        }).runBatch(et, { kind: "ChangedSince" });
        const got: Record<string, JsonValue> = { ...report, failed: [...report.failed].sort() };
        for (const [k, v] of Object.entries(step.expect ?? {})) {
          expect(got[k], `${at}: ${k}`).toEqual(Array.isArray(v) ? [...v].sort() : v);
        }
        break;
      }
      default: {
        const _exhaustive: never = step;
        throw new Error(`unknown step ${JSON.stringify(_exhaustive)}`);
      }
    }
  }

  const doc = async (s: Side, id: string) => {
    const ref = await side[s].findByCanonicalId(et, id);
    return ref === undefined ? null : (await side[s].fetch(et, ref)).canonical;
  };
  const ids = Object.keys(sc.final).includes("*")
    ? sc.seed.map((s) => s.id)
    : Object.keys(sc.final);
  for (const id of ids) {
    const want = { ...sc.final["*"], ...sc.final[id] };
    const [a, b] = [await doc("a", id), await doc("b", id)];
    const state = await store.get(new AncestorKey(et, id));
    if (want.a !== undefined)
      expect(
        want.a === null ? a === null : same(a ?? undefined, want.a),
        `${id} a=${JSON.stringify(a)}`,
      ).toBe(true);
    if (want.b !== undefined)
      expect(
        want.b === null ? b === null : same(b ?? undefined, want.b),
        `${id} b=${JSON.stringify(b)}`,
      ).toBe(true);
    if (want.agreed !== undefined)
      expect(same(state?.agreed, want.agreed), `${id} agreed`).toBe(true);
    if (want.settled === true) {
      expect(state, `${id} has a state`).toBeDefined();
      expect(
        same(a ?? undefined, state!.agreed) && same(b ?? undefined, state!.agreed),
        `${id} converged`,
      ).toBe(true);
      expect(state!.pendingA.length + state!.pendingB.length, `${id} pending`).toBe(0);
    }
  }
}

describe("shared scenarios", () => {
  const files = readdirSync(DIR)
    .filter((f) => f.endsWith(".json"))
    .sort();
  it("finds the scenario files", () => expect(files.length).toBeGreaterThanOrEqual(7));
  for (const f of files) {
    it(f, async () => run(JSON.parse(readFileSync(join(DIR, f), "utf8")) as Scenario));
  }
});
