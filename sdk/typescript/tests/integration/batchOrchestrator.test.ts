/** Batch orchestrator acceptance tests. */
import { describe, expect, it } from "vitest";
import { InMemoryAncestorStore } from "../../src/adapters/inMemoryAncestor.js";
import { TestMemoryAdapter } from "../../src/adapters/testMemory.js";
import {
  BatchOrchestrator,
  type BatchOrchestratorConfig,
} from "../../src/application/batchOrchestrator.js";
import type { JsonValue } from "../../src/domain/types.js";
import { AncestorKey, SyncState } from "../../src/ports/ancestor.js";

const ET = "purchase_order";
const POLICIES = {
  fields: {
    qty: { kind: "additive" },
    price: { kind: "owned_by", system: "sys_a" },
    note: { kind: "owned_by", system: "sys_b" },
  },
} as const;
const id = (i: number) => `po-${String(i).padStart(4, "0")}`;

interface World {
  a: TestMemoryAdapter;
  b: TestMemoryAdapter;
  store: InMemoryAncestorStore;
  config: BatchOrchestratorConfig;
  n: number;
}

/** n linked, settled records; a first run establishes the cursors. */
async function world(
  n: number,
  tune?: (a: TestMemoryAdapter, b: TestMemoryAdapter) => void,
): Promise<World> {
  const a = new TestMemoryAdapter("sys_a").withMaxBatchSize(100);
  const b = new TestMemoryAdapter("sys_b").withMaxBatchSize(100);
  tune?.(a, b);
  const store = new InMemoryAncestorStore();
  for (let i = 0; i < n; i++) {
    const doc = { qty: i, price: 1, note: "x" };
    a.seed(ET, id(i), doc);
    b.seed(ET, id(i), doc);
    store.seed(new AncestorKey(ET, id(i)), new SyncState(doc, 0));
  }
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
    random: () => 0.5,
  };
  const first = await new BatchOrchestrator(config).runBatch(ET, { kind: "ChangedSince" });
  expect(first.lease).toBe("Acquired");
  return { a, b, store, config, n };
}

async function doc(side: TestMemoryAdapter, cid: string): Promise<JsonValue> {
  const ref = await side.findByCanonicalId(ET, cid);
  return (await side.fetch(ET, ref!)).canonical;
}

/** Edit 10% of records on each side (overlapping on every 20th). */
async function editTenPercent(w: World): Promise<string[]> {
  const touched: string[] = [];
  for (let i = 0; i < w.n; i += 10) {
    const key = new Uint8Array(32).fill(i % 251);
    await w.a.upsert(
      ET,
      id(i),
      {
        kind: "Patch",
        changes: [
          ["price", 2],
          ["qty", i + 1],
        ],
      },
      undefined,
      key,
    );
    const j = i % 20 === 0 ? i : i + 5;
    await w.b.upsert(
      ET,
      id(j),
      {
        kind: "Patch",
        changes: [
          ["note", "y"],
          ["qty", j + 2],
        ],
      },
      undefined,
      key,
    );
    touched.push(id(i), id(j));
  }
  return [...new Set(touched)];
}

async function expectConverged(w: World, ids: readonly string[]) {
  for (const cid of ids) {
    const state = await w.store.get(new AncestorKey(ET, cid));
    expect(await doc(w.a, cid), cid).toEqual(state?.agreed);
    expect(await doc(w.b, cid), cid).toEqual(state?.agreed);
    expect(state?.pendingA.length, cid).toBe(0);
    expect(state?.pendingB.length, cid).toBe(0);
  }
}

describe("BatchOrchestrator", () => {
  it("1,000 records, 10% changed per side: converge in one run under 0.2 calls/record/side", async () => {
    const w = await world(1000);
    const touched = await editTenPercent(w);
    const [a0, b0] = [w.a.apiCalls(), w.b.apiCalls()];

    const report = await new BatchOrchestrator(w.config).runBatch(ET, { kind: "ChangedSince" });
    const [ca, cb] = [w.a.apiCalls() - a0, w.b.apiCalls() - b0];

    expect(report.failed).toEqual([]);
    expect(report.synced).toBe(touched.length);
    await expectConverged(w, touched);
    // Overlapping qty edits merged additively.
    expect(await doc(w.a, id(0))).toEqual({ qty: 3, price: 2, note: "y" });
    expect(report.apiCalls).toEqual({ a: ca, b: cb });
    expect(ca / w.n).toBeLessThan(0.2);
    expect(cb / w.n).toBeLessThan(0.2);
  });

  it("item-level failures stay pending; the next run fixes them", async () => {
    const w = await world(200);
    const touched = await editTenPercent(w);
    const failing = [id(10), id(30)];
    w.b.failUpsertsFor(failing);

    const report = await new BatchOrchestrator(w.config).runBatch(ET, { kind: "ChangedSince" });
    expect([...report.failed].sort()).toEqual(failing);
    for (const cid of failing) {
      expect((await w.store.get(new AncestorKey(ET, cid)))?.pendingB.length).toBe(1);
    }

    w.b.clearInjectedFailures();
    const next = await new BatchOrchestrator(w.config).runBatch(ET, { kind: "ChangedSince" });
    expect(next.failed).toEqual([]);
    await expectConverged(w, touched);
  });

  it("a crash after decide, before apply: the next run applies the pending writes once", async () => {
    const w = await world(100);
    const touched = await editTenPercent(w);
    const crashing = new BatchOrchestrator({
      ...w.config,
      hooks: {
        afterCommit: () => {
          throw new Error("crash");
        },
      },
    });
    await expect(crashing.runBatch(ET, { kind: "ChangedSince" })).rejects.toThrow("crash");

    // The crashed runner never released its lease; wait it out.
    await w.config.clock!.sleep(120_000);
    const report = await new BatchOrchestrator(w.config).runBatch(ET, { kind: "ChangedSince" });
    expect(report.lease).toBe("Acquired");
    expect(report.failed).toEqual([]);
    await expectConverged(w, touched);
    const listed = await w.b.listChangedSince(ET, undefined, 10_000);
    expect(listed.items).toHaveLength(w.n); // no duplicates
  });

  it("a rate-limited adapter (10 req/s): the run finishes with no unhandled 429", async () => {
    const w = await world(300, (a, b) => {
      a.withRateLimit(10).withLatencyMs(200);
      b.withRateLimit(10).withLatencyMs(200);
    });
    const touched = await editTenPercent(w);
    w.a.advanceClock(5_000);
    w.b.advanceClock(5_000);
    const report = await new BatchOrchestrator({
      ...w.config,
      rateLimits: {
        sys_a: { requestsPerSecond: 10, burst: 10 },
        sys_b: { requestsPerSecond: 10, burst: 10 },
      },
    }).runBatch(ET, { kind: "ChangedSince" });
    expect(report.failed).toEqual([]);
    await expectConverged(w, touched);
  });

  it("two runners started together: one gets the lease, the other exits without writing", async () => {
    const w = await world(100);
    await editTenPercent(w);
    const [r1, r2] = await Promise.all([
      new BatchOrchestrator(w.config).runBatch(ET, { kind: "ChangedSince" }),
      new BatchOrchestrator(w.config).runBatch(ET, { kind: "ChangedSince" }),
    ]);
    expect([r1.lease, r2.lease].sort()).toEqual(["Acquired", "Held"]);
    const loser = r1.lease === "Held" ? r1 : r2;
    expect(loser.apiCalls).toEqual({ a: 0, b: 0 });
    expect(loser.seen).toBe(0);
  });

  it("a blocked record is reported on every run until its conflict is gone", async () => {
    const w = await world(3);
    const patchQty = (qty: JsonValue, k: number) =>
      w.a.upsert(
        ET,
        id(1),
        { kind: "Patch", changes: [["qty", qty]] },
        undefined,
        new Uint8Array(32).fill(k),
      );
    const run = () => new BatchOrchestrator(w.config).runBatch(ET, { kind: "ChangedSince" });
    await patchQty("many", 1);

    for (let n = 0; n < 3; n++) {
      const report = await run();
      expect([report.seen, report.escalated, report.synced], `run ${n}`).toEqual([1, 1, 0]);
    }

    await patchQty(5, 2);
    const report = await run();
    expect([report.seen, report.escalated, report.synced]).toEqual([1, 0, 1]);
    await expectConverged(w, [id(1)]);

    const settled = await run();
    expect([settled.escalated, settled.synced]).toEqual([0, 0]);
  });

  it("an id list runs without cursors", async () => {
    const w = await world(50);
    await w.a.upsert(
      ET,
      id(7),
      { kind: "Patch", changes: [["price", 9]] },
      undefined,
      new Uint8Array(32).fill(7),
    );
    const report = await new BatchOrchestrator(w.config).runBatch(ET, {
      kind: "Ids",
      ids: [id(7), id(8)],
    });
    expect(report.seen).toBe(2);
    expect(report.synced).toBe(1);
    expect(report.noop).toBe(1);
    await expectConverged(w, [id(7)]);
  });
});
