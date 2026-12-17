/** Plan § 2.4: BatchSystemPort acceptance tests (mirrors core/tests/batch_system_tests.rs). */
import { describe, expect, it } from "vitest";
import { TestMemoryAdapter } from "../../src/adapters/testMemory.js";
import { SyncError } from "../../src/domain/error.js";
import {
  Batched,
  type BatchSystemPort,
  type Cursor,
  type UpsertItem,
} from "../../src/ports/batchSystem.js";
import { assertBatchPortContract } from "../../src/ports/conformance.js";

const ENTITY = "purchase_order";

const items = (ids: readonly string[]): UpsertItem[] =>
  ids.map((id, i) => ({
    canonicalId: id,
    payload: { kind: "Full", value: { n: i } },
    expectVersion: undefined,
    idempotencyKey: new Uint8Array(32).fill(i + 1),
  }));

async function checkIsolatedFailure(port: BatchSystemPort, inner: TestMemoryAdapter) {
  inner.failUpsertsFor(["3"]);
  const results = await port.upsertMany(ENTITY, items(["1", "2", "3", "4", "5"]));
  expect(results).toHaveLength(5);
  expect(results[2]!.ok).toBe(false);
  for (const [i, id] of [
    [0, "1"],
    [1, "2"],
    [3, "4"],
    [4, "5"],
  ] as const) {
    const r = results[i]!;
    if (!r.ok) throw new Error(`item ${id} failed`);
    const found = await inner.findByCanonicalId(ENTITY, id);
    expect(r.value.extRef.externalId).toBe(found?.externalId);
  }
}

async function listAll(port: BatchSystemPort, cursor: Cursor | undefined, pageSize: number) {
  const ids: string[] = [];
  for (;;) {
    const page = await port.listChangedSince(ENTITY, cursor, pageSize);
    ids.push(...page.items.map((r) => r.canonicalId!));
    cursor = page.nextCursor;
    if (!page.hasMore) {
      if (cursor === undefined) throw new Error("a listing ends with a resume cursor");
      return { ids, resume: cursor };
    }
  }
}

describe("BatchSystemPort (plan 2.4)", () => {
  it("upsertMany with item 3 failing reports the others in order", async () => {
    const native = new TestMemoryAdapter("sys").withMaxBatchSize(100);
    await checkIsolatedFailure(native, native);
    const inner = new TestMemoryAdapter("sys");
    await checkIsolatedFailure(new Batched(inner), inner);
  });

  it("paging over 1,050 records returns every record exactly once", async () => {
    const port = new TestMemoryAdapter("sys");
    for (let i = 0; i < 1050; i++) port.seed(ENTITY, `id-${String(i).padStart(4, "0")}`, { n: i });
    const { ids } = await listAll(port, undefined, 100);
    expect(ids).toHaveLength(1050);
    expect(new Set(ids).size).toBe(1050);
  });

  it("a record modified while paging is listed again from the returned cursor", async () => {
    const port = new TestMemoryAdapter("sys");
    for (let i = 0; i < 10; i++) port.seed(ENTITY, `id-${String(i).padStart(2, "0")}`, { n: i });
    const first = await port.listChangedSince(ENTITY, undefined, 5);
    const listed = first.items[0]!.canonicalId!;
    await port.upsert(
      ENTITY,
      listed,
      { kind: "Full", value: { n: 99 } },
      undefined,
      new Uint8Array(32).fill(42),
    );
    const { resume } = await listAll(port, first.nextCursor, 5);
    const { ids: again } = await listAll(port, resume, 5);
    expect(again).toContain(listed);
  });

  it("a rate-limited call fails every item with retryAfterMs", async () => {
    const port = new TestMemoryAdapter("sys").withMaxBatchSize(10).withRateLimit(1);
    expect((await port.upsertMany(ENTITY, items(["1", "2"]))).every((r) => r.ok)).toBe(true);
    const limited = await port.upsertMany(ENTITY, items(["3", "4"]));
    for (const r of limited) {
      expect(r.ok).toBe(false);
      if (r.ok) continue;
      expect(r.error).toBeInstanceOf(SyncError);
      expect(r.error.kind).toBe("RateLimited");
      expect(r.error.retryAfterMs).toBeGreaterThan(0);
    }
    port.advanceClock(1000);
    expect((await port.upsertMany(ENTITY, items(["3", "4"]))).every((r) => r.ok)).toBe(true);
  });

  it("API calls count one per batch chunk", async () => {
    const ids = Array.from({ length: 250 }, (_, i) => `id-${i}`);
    const port = new TestMemoryAdapter("sys").withMaxBatchSize(100);
    await port.upsertMany(ENTITY, items(ids));
    expect(port.apiCalls()).toBe(3);
    const unbatched = new TestMemoryAdapter("sys");
    await new Batched(unbatched).upsertMany(ENTITY, items(ids));
    expect(unbatched.apiCalls()).toBe(250);
  });

  it("latency advances the virtual clock", async () => {
    const port = new TestMemoryAdapter("sys").withLatencyMs(200);
    await port.findByCanonicalId(ENTITY, "x");
    await port.findByCanonicalId(ENTITY, "y");
    expect(port.clockMs()).toBe(400);
  });

  it("native and wrapped adapters pass the batch contract", async () => {
    await assertBatchPortContract(new TestMemoryAdapter("sys").withMaxBatchSize(3));
    await assertBatchPortContract(new Batched(new TestMemoryAdapter("sys")));
  });
});
