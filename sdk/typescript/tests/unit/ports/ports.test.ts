import { describe, expect, it } from "vitest";
import type { UnresolvedConflict } from "../../../src/application/policy/index.js";
import type { JsonValue } from "../../../src/domain/types.js";
import {
  AncestorKey,
  type AncestorStore,
  AncestorStoreError,
  SyncState,
} from "../../../src/ports/ancestor.js";
import {
  EscalationError,
  EscalationItem,
  type EscalationQueue,
} from "../../../src/ports/escalation.js";
import { ExternalRef, type SystemPort } from "../../../src/ports/system.js";

// The Rust unit tests for ports are mostly struct-construction smoke checks.
// Ports in TS are interface-only, so the real guarantee is "tsc passes", which
// the test build gives us for free. The tests below pin the small runtime
// surface (default constructors, factories, error formatting) and fuzz-build a
// mock adapter to prove the interfaces are actually implementable.

describe("ports/ancestor", () => {
  it("AncestorKey holds its fields", () => {
    const k = new AncestorKey("PurchaseOrder", "PO-42");
    expect(k.entityType).toBe("PurchaseOrder");
    expect(k.canonicalId).toBe("PO-42");
  });

  it("new SyncState is settled on agreed (pre-0.2 migration shape)", () => {
    const agreed: JsonValue = { x: 1 };
    const e = new SyncState(agreed, 12345);
    expect(e.agreed).toBe(agreed);
    expect(e.baseA).toBe(agreed);
    expect(e.baseB).toBe(agreed);
    expect(e.pendingA).toEqual([]);
    expect(e.pendingB).toEqual([]);
    expect(e.seq).toBe(0);
    expect(e.isSettled()).toBe(true);
    expect(e.updatedAtMs).toBe(12345);
  });

  it("AncestorStoreError formats its message", () => {
    const err = new AncestorStoreError("disk full");
    expect(err.message).toBe("ancestor store backend failure: disk full");
    expect(err.name).toBe("AncestorStoreError");
    expect(err).toBeInstanceOf(Error);
  });

  it("AncestorStore interface is implementable with async methods", async () => {
    const store: AncestorStore = {
      async get() {
        return undefined;
      },
      async compareAndPut() {},
    };
    await expect(store.get(new AncestorKey("T", "id"))).resolves.toBeUndefined();
  });
});

describe("ports/escalation", () => {
  it("EscalationItem retains the conflict + metadata", () => {
    const conflict: UnresolvedConflict = {
      path: "qty",
      reason: "divergent",
      class: "PolicyConflict",
      change: { path: "qty", oldValue: 1, newFromA: 2, newFromB: 3, source: "both" },
    };
    const item = new EscalationItem("Order", "ORD-1", conflict, 42);
    expect(item.entityType).toBe("Order");
    expect(item.canonicalId).toBe("ORD-1");
    expect(item.conflict).toBe(conflict);
    expect(item.key()).toEqual({ entityType: "Order", canonicalId: "ORD-1", path: "qty" });
    expect(item.resolution).toBeUndefined();
    expect(item.createdAtMs).toBe(42);
  });

  it("EscalationError formats its message", () => {
    const err = new EscalationError("out of capacity");
    expect(err.message).toBe("escalation queue backend failure: out of capacity");
    expect(err.name).toBe("EscalationError");
  });

  it("EscalationQueue interface is implementable with async methods", async () => {
    const items: EscalationItem[] = [];
    const queue: EscalationQueue = {
      async upsert(i) {
        items.push(i);
      },
      async len() {
        return items.length;
      },
      async isEmpty() {
        return items.length === 0;
      },
      async openFor() {
        return items;
      },
      async resolve() {},
      async remove() {},
    };
    expect(await queue.isEmpty()).toBe(true);
    const conflict: UnresolvedConflict = {
      path: "x",
      reason: "r",
      class: "NoPolicy",
      change: { path: "x", oldValue: null, newFromA: 1, newFromB: 2, source: "both" },
    };
    await queue.upsert(new EscalationItem("T", "id", conflict, 0));
    expect(await queue.len()).toBe(1);
    expect(await queue.isEmpty()).toBe(false);
  });
});

describe("ports/system", () => {
  it("ExternalRef holds its fields (version optional)", () => {
    const r = new ExternalRef("netsuite", "PO-42", "v7");
    expect(r.system).toBe("netsuite");
    expect(r.externalId).toBe("PO-42");
    expect(r.version).toBe("v7");

    const unversioned = new ExternalRef("internal", "id-1", undefined);
    expect(unversioned.version).toBeUndefined();
  });

  it("SystemPort interface is implementable with a minimal mock", async () => {
    const port: SystemPort = {
      systemType: () => "mock",
      async fetch(_entityType, ext) {
        return { canonical: { hello: "world" } as JsonValue, ref: ext };
      },
      async findByCanonicalId() {
        return undefined;
      },
      async upsert(_entityType, _canonicalId, _canonical, _expectVersion, _key) {
        return { extRef: new ExternalRef("mock", "ext-1", "v1") };
      },
    };

    expect(port.systemType()).toBe("mock");

    const ext = new ExternalRef("mock", "ext-1", undefined);
    const fetched = await port.fetch("T", ext);
    expect(fetched.canonical).toEqual({ hello: "world" });

    const upserted = (
      await port.upsert(
        "T",
        "id",
        { kind: "Full", value: { x: 1 } as JsonValue },
        undefined,
        new Uint8Array(32),
      )
    ).extRef;
    expect(upserted.externalId).toBe("ext-1");
  });
});
