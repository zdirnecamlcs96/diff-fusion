import { describe, expect, it } from "vitest";
// Only the package root: what a third-party adapter author can import.
import {
  Additive,
  type BatchSystemPort,
  Batched,
  FilesystemAncestorStore,
  InMemoryAncestorStore,
  OwnedBy,
  StateMachine,
  StateTransition,
  SyncEngine,
  type SystemPort,
  TestMemoryAdapter,
  assertAncestorStoreContract,
  assertBatchPortContract,
  assertSystemPortContract,
} from "../../src/index.js";

describe("package root", () => {
  it("runs the README SyncEngine example", async () => {
    const erp: SystemPort = new TestMemoryAdapter("erp");
    const inv = new TestMemoryAdapter("inv");
    const start = { price: 100, qty_recv: 5, status: "open" };
    (erp as TestMemoryAdapter).seed("purchase_order", "PO-42", { ...start, price: 120 });
    inv.seed("purchase_order", "PO-42", start);
    const engine = SyncEngine.builder(erp, inv)
      .policy("price", new OwnedBy("erp"))
      .policy("qty_recv", new Additive())
      .policy("status", new StateMachine([new StateTransition("open", "closed")]))
      .seedAncestor("purchase_order", "PO-42", start)
      .build();
    expect((await engine.sync("purchase_order", "PO-42")).kind).toBe("Synced");
  });

  it("exports what an adapter or store author needs", () => {
    const port: BatchSystemPort = new Batched(new TestMemoryAdapter("x"));
    expect(port.systemType()).toBe("x");
    for (const f of [
      assertSystemPortContract,
      assertBatchPortContract,
      assertAncestorStoreContract,
      FilesystemAncestorStore,
      InMemoryAncestorStore,
    ])
      expect(f).toBeTypeOf("function");
  });
});
