import { describe, expect, it } from "vitest";
import type {
  FieldChange,
} from "../../../src/domain/diff/threeWay.js";
import type {
  UnresolvedConflict,
} from "../../../src/application/policy/index.js";
import { EscalationItem } from "../../../src/ports/escalation.js";
import { InMemoryEscalationQueue } from "../../../src/adapters/inMemoryEscalation.js";

function item(path: string, b: number = 2): EscalationItem {
  const change: FieldChange = {
    path,
    oldValue: 0,
    newFromA: 1,
    newFromB: b,
    source: "both",
  };
  const conflict: UnresolvedConflict = {
    path,
    reason: "divergent",
    class: "PolicyConflict",
    change,
  };
  return new EscalationItem("purchase_order", "PO-1", conflict, 1);
}

describe("upsert_appends_items", () => {
  it("len grows and snapshot preserves order", async () => {
    const q = new InMemoryEscalationQueue();
    expect(await q.len()).toBe(0);
    expect(await q.isEmpty()).toBe(true);

    await q.upsert(item("price"));
    await q.upsert(item("qty"));

    expect(await q.len()).toBe(2);
    expect(await q.isEmpty()).toBe(false);
    const snap = q.snapshot();
    expect(snap).toHaveLength(2);
    expect(snap[0]?.conflict.path).toBe("price");
    expect(snap[1]?.conflict.path).toBe("qty");
  });
});

describe("snapshot is a defensive copy", () => {
  it("mutating the snapshot does not affect the queue", async () => {
    const q = new InMemoryEscalationQueue();
    await q.upsert(item("price"));
    const snap = q.snapshot();
    // Attempt to tamper — should not reflect back into the queue.
    (snap as unknown as EscalationItem[]).push(item("bogus"));
    expect(await q.len()).toBe(1);
  });
});

describe("isEmpty", () => {
  it("is true for a fresh queue and false after push", async () => {
    const q = new InMemoryEscalationQueue();
    expect(await q.isEmpty()).toBe(true);
    await q.upsert(item("any"));
    expect(await q.isEmpty()).toBe(false);
  });
});

describe("upsert_keeps_one_item_per_path", () => {
  it("dedups the same conflict and replaces on new values", async () => {
    const q = new InMemoryEscalationQueue();
    await q.upsert(item("price"));
    await q.upsert(item("price"));
    await q.upsert(item("qty"));
    expect(await q.len()).toBe(2);

    await q.upsert(item("price", 3));
    expect(await q.len()).toBe(2);
    expect(q.snapshot()[0]?.conflict.change.newFromB).toBe(3);
  });
});

describe("resolve_then_remove", () => {
  it("keeps a resolution across a re-seen conflict, then removes", async () => {
    const q = new InMemoryEscalationQueue();
    const it0 = item("price");
    await q.upsert(it0);
    await q.resolve(it0.key(), 7);
    await q.upsert(item("price"));
    expect((await q.openFor("purchase_order", "PO-1"))[0]?.resolution).toBe(7);

    await q.remove(it0.key());
    expect(await q.len()).toBe(0);
    await expect(q.resolve(it0.key(), 7)).rejects.toThrow("no escalation");
  });
});

describe("values_hash matches Rust", () => {
  it("is the kernel idempotency key over [base, A, B]", () => {
    // Same inputs as the Rust in_memory_escalation tests; equal hashes let
    // a queue shared by both runtimes deduplicate across them.
    expect(item("price").valuesHash).toBe("a43aaec0025d1fb300b5cb0dbe1cbd3a16782da299aa06a8afe57a7ef0ad61ff");
    expect(item("price").valuesHash).toBe(item("price").valuesHash);
    expect(item("price", 3).valuesHash).not.toBe(item("price").valuesHash);
  });
});
