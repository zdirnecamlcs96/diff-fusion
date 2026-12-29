/** Create without duplicates, links, depends_on, deletes. */
import { describe, expect, it } from "vitest";
import { InMemoryAncestorStore } from "../../src/adapters/inMemoryAncestor.js";
import { TestMemoryAdapter } from "../../src/adapters/testMemory.js";
import {
  BatchOrchestrator,
  type BatchOrchestratorConfig,
  type DeletePolicy,
} from "../../src/application/batchOrchestrator.js";
import { AncestorKey } from "../../src/ports/ancestor.js";

const ET = "purchase_order";
const POLICIES = { fields: { qty: { kind: "additive" } } } as const;

function setup(extra: Partial<BatchOrchestratorConfig> = {}) {
  const a = new TestMemoryAdapter("sys_a").withMaxBatchSize(50);
  const b = new TestMemoryAdapter("sys_b").withMaxBatchSize(50);
  const store = new InMemoryAncestorStore();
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
    ...extra,
  };
  const run = () => new BatchOrchestrator(config).runBatch(ET, { kind: "ChangedSince" });
  return { a, b, store, config, run };
}

async function count(side: TestMemoryAdapter): Promise<number> {
  return (await side.listChangedSince(ET, undefined, 10_000)).items.filter((r) => !r.deleted)
    .length;
}

async function doc(side: TestMemoryAdapter, cid: string) {
  const ref = await side.findByCanonicalId(ET, cid);
  return ref === undefined ? undefined : (await side.fetch(ET, ref)).canonical;
}

describe("create, link and delete", () => {
  it("a record on A only is created on B once and linked", async () => {
    const { a, b, store, run } = setup();
    a.seed(ET, "po-1", { qty: 1 });
    const report = await run();
    expect(report.failed).toEqual([]);
    expect(report.synced).toBe(1);
    expect(await doc(b, "po-1")).toEqual({ qty: 1 });
    const [link] = await store.getLinks([new AncestorKey(ET, "po-1")]);
    expect(link?.status).toBe("Linked");
    expect(link?.bId).toBeDefined();
    // Later edits sync normally.
    await a.upsert(
      ET,
      "po-1",
      { kind: "Patch", changes: [["qty", 3]] },
      undefined,
      new Uint8Array(32).fill(1),
    );
    expect((await run()).synced).toBe(1);
    expect(await doc(b, "po-1")).toEqual({ qty: 3 });
    expect(await count(b)).toBe(1);
  });

  it("a record on B only is created on A", async () => {
    const { a, b, run } = setup();
    b.seed(ET, "po-2", { qty: 2 });
    expect((await run()).failed).toEqual([]);
    expect(await doc(a, "po-2")).toEqual({ qty: 2 });
  });

  it("a record on both sides with no link is linked, not created", async () => {
    const { a, b, store, run } = setup();
    a.seed(ET, "po-3", { qty: 1 });
    b.seed(ET, "po-3", { qty: 1 });
    await run();
    expect(await count(a)).toBe(1);
    expect(await count(b)).toBe(1);
    expect((await store.getLinks([new AncestorKey(ET, "po-3")]))[0]?.status).toBe("Linked");
  });

  it("a create that times out but landed: exactly one record on B", async () => {
    const { a, b, store, run } = setup();
    a.seed(ET, "po-4", { qty: 4 });
    b.timeoutUpsertsFor(["po-4"]);
    const first = await run();
    expect(first.failed).toEqual(["po-4"]);
    expect(await count(b)).toBe(1);
    expect((await store.getLinks([new AncestorKey(ET, "po-4")]))[0]?.status).toBe("PendingCreateB");

    b.clearInjectedFailures();
    const second = await run();
    expect(second.failed).toEqual([]);
    expect(await count(b)).toBe(1);
    expect((await store.getLinks([new AncestorKey(ET, "po-4")]))[0]?.status).toBe("Linked");
    // The link comes with a sync state, so a later edit on B syncs to A.
    expect((await store.get(new AncestorKey(ET, "po-4")))?.agreed).toEqual({ qty: 4 });
    await b.upsert(
      ET,
      "po-4",
      { kind: "Patch", changes: [["qty", 5]] },
      undefined,
      new Uint8Array(32).fill(4),
    );
    await run();
    expect(await doc(a, "po-4")).toEqual({ qty: 5 });
  });

  it("depends_on: parents are created first; a child of a failed parent waits", async () => {
    const parentOf = (cid: string) =>
      cid.startsWith("line-") ? [new AncestorKey(ET, `po-${cid.slice(5)}`)] : [];
    const { a, b, run } = setup({ dependsOn: (_et, cid) => parentOf(cid) });
    a.seed(ET, "line-1", { qty: 1 });
    a.seed(ET, "po-1", { qty: 1 });
    a.seed(ET, "line-2", { qty: 1 });
    a.seed(ET, "po-2", { qty: 1 });
    b.failUpsertsFor(["po-2"]);
    const report = await run();
    expect(await doc(b, "po-1")).toBeDefined();
    expect(await doc(b, "line-1")).toBeDefined();
    expect(await doc(b, "line-2")).toBeUndefined();
    expect([...report.failed].sort()).toEqual(["line-2", "po-2"]);

    b.clearInjectedFailures();
    expect((await run()).failed).toEqual([]);
    expect(await doc(b, "line-2")).toBeDefined();
  });

  const linkedPair = async (policy?: DeletePolicy) => {
    const w = setup(policy === undefined ? {} : { deletePolicy: policy });
    w.a.seed(ET, "po-9", { qty: 9 });
    await w.run();
    expect(await doc(w.b, "po-9")).toBeDefined();
    w.a.deleteRecord(ET, "po-9");
    return w;
  };

  it("delete, default Escalate: tombstone, survivor kept, never re-created", async () => {
    const { a, b, store, run } = await linkedPair();
    const report = await run();
    expect(report.escalated).toBe(1);
    expect(await doc(b, "po-9")).toEqual({ qty: 9 });
    expect((await store.getLinks([new AncestorKey(ET, "po-9")]))[0]?.status).toBe("Deleted");
    await b.upsert(
      ET,
      "po-9",
      { kind: "Patch", changes: [["qty", 10]] },
      undefined,
      new Uint8Array(32).fill(9),
    );
    await run();
    expect(await doc(a, "po-9")).toBeUndefined();
  });

  it("delete, Propagate: the other side is deleted too", async () => {
    const { b, store, run } = await linkedPair("Propagate");
    const report = await run();
    expect(report.failed).toEqual([]);
    expect(await doc(b, "po-9")).toBeUndefined();
    expect((await store.getLinks([new AncestorKey(ET, "po-9")]))[0]?.status).toBe("Deleted");
  });

  it("delete, Ignore: tombstone, survivor kept, not escalated", async () => {
    const { b, run } = await linkedPair("Ignore");
    const report = await run();
    expect(report.escalated).toBe(0);
    expect(await doc(b, "po-9")).toEqual({ qty: 9 });
  });
});
