/**
 * Partial push failure — the ancestor must stay frozen when any push fails.
 *
 * Pins down the single most load-bearing ordering rule in the library (plan
 * §Phase 6 step 7): the ancestor advances only after ALL pushes confirm.
 * If side A's push succeeds but side B's fails mid-sequence, the ancestor
 * must not move, so the next cycle re-derives everything from current
 * state. Side A will still carry its write — that's the honest consequence
 * of sequential (non-two-phase-commit) pushes. Replay is the recovery.
 */

import { describe, expect, it } from "vitest";
import { InMemoryAncestorStore } from "../../src/adapters/inMemoryAncestor.js";
import { InMemoryEscalationQueue } from "../../src/adapters/inMemoryEscalation.js";
import { TestMemoryAdapter } from "../../src/adapters/testMemory.js";
import { Orchestrator } from "../../src/application/orchestrator.js";
import { Additive } from "../../src/application/policy/additive.js";
import { Append } from "../../src/application/policy/append.js";
import { PolicyMap } from "../../src/application/policy/index.js";
import { OwnedBy } from "../../src/application/policy/ownedBy.js";
import { SyncError } from "../../src/domain/error.js";
import type { JsonValue } from "../../src/domain/types.js";
import { AncestorKey, SyncState } from "../../src/ports/ancestor.js";
import type {
  ExternalRef,
  SystemPort,
  UpsertOutcome,
  UpsertPayload,
} from "../../src/ports/system.js";

const ENTITY = "purchase_order";
const ID = "PO-1";
const NOW = 1_700_000_000_000;

/**
 * Adapter wrapper that delegates to `inner` for fetch / findByCanonicalId,
 * but forces every `upsert` to throw `SyncError.staleWrite` until
 * `allowUpsert()` flips it into passthrough mode.
 */
class FailingUpsertAdapter implements SystemPort {
  private failing = true;

  constructor(private readonly inner: TestMemoryAdapter) {}

  allowUpsert(): void {
    this.failing = false;
  }

  systemType(): string {
    return this.inner.systemType();
  }
  capabilities() {
    return this.inner.capabilities();
  }
  async fetch(entityType: string, ext: ExternalRef) {
    return this.inner.fetch(entityType, ext);
  }
  async findByCanonicalId(entityType: string, canonicalId: string) {
    return this.inner.findByCanonicalId(entityType, canonicalId);
  }
  async upsert(
    entityType: string,
    canonicalId: string,
    canonical: UpsertPayload,
    expectVersion: string | undefined,
    idempotencyKey: Uint8Array,
  ): Promise<UpsertOutcome> {
    if (this.failing) {
      throw SyncError.staleWrite({
        system: this.inner.systemType(),
        message: "FailingUpsertAdapter: upsert forced to fail",
        expected: "forced",
      });
    }
    return this.inner.upsert(entityType, canonicalId, canonical, expectVersion, idempotencyKey);
  }

  async wasApplied(entityType: string, canonicalId: string, idempotencyKey: Uint8Array) {
    return this.inner.wasApplied(entityType, canonicalId, idempotencyKey);
  }
}

async function viewOf(side: TestMemoryAdapter, entityType: string, id: string): Promise<JsonValue> {
  const ref = (await side.findByCanonicalId(entityType, id))!;
  const { canonical } = await side.fetch(entityType, ref);
  return canonical;
}

describe("partial_failure_commits_decision_and_keeps_b_pending", () => {
  it("StaleWrite surfaces; decision committed, B's write pending, B's base unchanged", async () => {
    const innerA = new TestMemoryAdapter("sys_a");
    const innerB = new TestMemoryAdapter("sys_b");
    innerA.seed(ENTITY, ID, { price: 15 });
    innerB.seed(ENTITY, ID, { price: 10 });

    const sideB = new FailingUpsertAdapter(innerB);

    const ancestor = new InMemoryAncestorStore();
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ price: 10 }, NOW - 1),
    );
    const escalation = new InMemoryEscalationQueue();

    const policies = new PolicyMap().with("price", new OwnedBy("sys_a"));
    const orch = new Orchestrator(innerA, sideB, ancestor, policies, escalation);

    // (1) StaleWrite surfaces to the caller.
    await expect(orch.runCycleAt(ENTITY, ID, NOW)).rejects.toMatchObject({
      kind: "StaleWrite",
    });

    // (2) the decision is committed (before 0.2 the single ancestor stayed frozen instead).
    const state = await ancestor.get(new AncestorKey(ENTITY, ID));
    expect(state?.agreed).toEqual({ price: 15 });
    expect(state?.baseA).toEqual({ price: 15 });
    expect(state?.baseB).toEqual({ price: 10 });
    expect(state?.pendingB.map((p) => p.value)).toEqual([{ price: 15 }]);
    expect(state?.pendingA).toEqual([]);
  });
});

describe("partial_failure_side_a_still_carries_its_write", () => {
  it("A pushes before B fails; A is updated, B retains pre-cycle state", async () => {
    const innerA = new TestMemoryAdapter("sys_a");
    const innerB = new TestMemoryAdapter("sys_b");
    innerA.seed(ENTITY, ID, { qty: 13 }); // +3
    innerB.seed(ENTITY, ID, { qty: 12 }); // +2
    const sideB = new FailingUpsertAdapter(innerB);

    const ancestor = new InMemoryAncestorStore();
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ qty: 10 }, NOW - 1),
    );
    const escalation = new InMemoryEscalationQueue();

    const policies = new PolicyMap().with("qty", new Additive());
    const orch = new Orchestrator(innerA, sideB, ancestor, policies, escalation);

    // Push to A succeeds, push to B throws; orchestrator propagates the throw.
    await expect(orch.runCycleAt(ENTITY, ID, NOW)).rejects.toBeInstanceOf(SyncError);

    // Merged value = 10 + 3 + 2 = 15. A got pushed first; B's push failed.
    expect(await viewOf(innerA, ENTITY, ID)).toEqual({ qty: 15 });
    expect(await viewOf(innerB, ENTITY, ID)).toEqual({ qty: 12 });
  });
});

describe("replay_after_partial_failure_converges_b", () => {
  it("after fixing B, replay pushes B; ancestor finally advances", async () => {
    const innerA = new TestMemoryAdapter("sys_a");
    const innerB = new TestMemoryAdapter("sys_b");
    innerA.seed(ENTITY, ID, { price: 15 });
    innerB.seed(ENTITY, ID, { price: 10 });

    const sideB = new FailingUpsertAdapter(innerB);

    const ancestor = new InMemoryAncestorStore();
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ price: 10 }, NOW - 1),
    );
    const escalation = new InMemoryEscalationQueue();

    const policies = new PolicyMap().with("price", new OwnedBy("sys_a"));
    const orch = new Orchestrator(innerA, sideB, ancestor, policies, escalation);

    // First cycle: B fails, ancestor stays at 10.
    await expect(orch.runCycleAt(ENTITY, ID, NOW)).rejects.toMatchObject({
      kind: "StaleWrite",
    });

    // Fix side B and replay.
    sideB.allowUpsert();
    const second = await orch.runCycleAt(ENTITY, ID, NOW + 1);
    expect(second.kind).toBe("Synced");
    if (second.kind === "Synced") {
      expect(second.pushedTo).toContain("sys_b");
    }

    // B now has the merged value.
    expect(await viewOf(innerB, ENTITY, ID)).toEqual({ price: 15 });

    // Ancestor finally advanced — to the merged value, with replay timestamp.
    const anc = await ancestor.get(new AncestorKey(ENTITY, ID));
    expect(anc?.agreed).toEqual({ price: 15 });
    expect(anc?.updatedAtMs).toBe(NOW + 1);
  });
});

// ---------------------------------------------------------------------------
// Double-apply after a partial push failure.
//
// These failed on the single-ancestor orchestrator (the retry re-applied the
// already-merged delta). The per-side sync state fixes them.
// ---------------------------------------------------------------------------

/** Upsert lands on `inner`, but the first call reports a timeout. */
class LostResponseAdapter implements SystemPort {
  private loseNext = true;

  constructor(private readonly inner: TestMemoryAdapter) {}

  systemType(): string {
    return this.inner.systemType();
  }
  capabilities() {
    return this.inner.capabilities();
  }
  async fetch(entityType: string, ext: ExternalRef) {
    return this.inner.fetch(entityType, ext);
  }
  async findByCanonicalId(entityType: string, canonicalId: string) {
    return this.inner.findByCanonicalId(entityType, canonicalId);
  }
  async upsert(
    entityType: string,
    canonicalId: string,
    canonical: UpsertPayload,
    expectVersion: string | undefined,
    idempotencyKey: Uint8Array,
  ): Promise<UpsertOutcome> {
    const ref = await this.inner.upsert(
      entityType,
      canonicalId,
      canonical,
      expectVersion,
      idempotencyKey,
    );
    if (this.loseNext) {
      this.loseNext = false;
      throw SyncError.transient("LostResponseAdapter: timeout after write landed");
    }
    return ref;
  }

  async wasApplied(entityType: string, canonicalId: string, idempotencyKey: Uint8Array) {
    return this.inner.wasApplied(entityType, canonicalId, idempotencyKey);
  }
}

async function seededAncestor(canonical: JsonValue): Promise<InMemoryAncestorStore> {
  const ancestor = new InMemoryAncestorStore();
  await ancestor.compareAndPut(
    new AncestorKey(ENTITY, ID),
    undefined,
    new SyncState(canonical, NOW - 1),
  );
  return ancestor;
}

describe("Retry after partial push failure", () => {
  it("Additive: ancestor 10, A 12, B 13 — both sides end at 15", async () => {
    const innerA = new TestMemoryAdapter("sys_a");
    const innerB = new TestMemoryAdapter("sys_b");
    innerA.seed(ENTITY, ID, { qty: 12 });
    innerB.seed(ENTITY, ID, { qty: 13 });
    const sideB = new FailingUpsertAdapter(innerB);
    const orch = new Orchestrator(
      innerA,
      sideB,
      await seededAncestor({ qty: 10 }),
      new PolicyMap().with("qty", new Additive()),
      new InMemoryEscalationQueue(),
    );

    await expect(orch.runCycleAt(ENTITY, ID, NOW)).rejects.toBeInstanceOf(SyncError);
    sideB.allowUpsert();
    await orch.runCycleAt(ENTITY, ID, NOW + 1);

    expect(await viewOf(innerA, ENTITY, ID)).toEqual({ qty: 15 });
    expect(await viewOf(innerB, ENTITY, ID)).toEqual({ qty: 15 });
  });

  it("Append: A adds a1, B adds b1 — each item exactly once", async () => {
    const innerA = new TestMemoryAdapter("sys_a");
    const innerB = new TestMemoryAdapter("sys_b");
    innerA.seed(ENTITY, ID, { notes: ["x", "a1"] });
    innerB.seed(ENTITY, ID, { notes: ["x", "b1"] });
    const sideB = new FailingUpsertAdapter(innerB);
    const orch = new Orchestrator(
      innerA,
      sideB,
      await seededAncestor({ notes: ["x"] }),
      new PolicyMap().with("notes", new Append()),
      new InMemoryEscalationQueue(),
    );

    await expect(orch.runCycleAt(ENTITY, ID, NOW)).rejects.toBeInstanceOf(SyncError);
    sideB.allowUpsert();
    await orch.runCycleAt(ENTITY, ID, NOW + 1);

    const expected = { notes: ["x", "a1", "b1"] };
    expect(await viewOf(innerA, ENTITY, ID)).toEqual(expected);
    expect(await viewOf(innerB, ENTITY, ID)).toEqual(expected);
  });

  it("lost response: B's landed write is not counted as a user change", async () => {
    const innerA = new TestMemoryAdapter("sys_a");
    const innerB = new TestMemoryAdapter("sys_b");
    innerA.seed(ENTITY, ID, { qty: 12 });
    innerB.seed(ENTITY, ID, { qty: 13 });
    const orch = new Orchestrator(
      innerA,
      new LostResponseAdapter(innerB),
      await seededAncestor({ qty: 10 }),
      new PolicyMap().with("qty", new Additive()),
      new InMemoryEscalationQueue(),
    );

    await expect(orch.runCycleAt(ENTITY, ID, NOW)).rejects.toBeInstanceOf(SyncError);
    expect(await viewOf(innerB, ENTITY, ID)).toEqual({ qty: 15 });

    await orch.runCycleAt(ENTITY, ID, NOW + 1);
    expect(await viewOf(innerA, ENTITY, ID)).toEqual({ qty: 15 });
    expect(await viewOf(innerB, ENTITY, ID)).toEqual({ qty: 15 });
  });
});

describe("User edit between a failed push and the retry", () => {
  it("is merged exactly once (Additive 10, A +2, B +3, user +2 on B -> 17)", async () => {
    const innerA = new TestMemoryAdapter("sys_a");
    const innerB = new TestMemoryAdapter("sys_b");
    innerA.seed(ENTITY, ID, { qty: 12 });
    innerB.seed(ENTITY, ID, { qty: 13 });
    const sideB = new FailingUpsertAdapter(innerB);
    const orch = new Orchestrator(
      innerA,
      sideB,
      await seededAncestor({ qty: 10 }),
      new PolicyMap().with("qty", new Additive()),
      new InMemoryEscalationQueue(),
    );

    await expect(orch.runCycleAt(ENTITY, ID, NOW)).rejects.toBeInstanceOf(SyncError);

    // User edit on B, outside the sync (no expected version).
    await innerB.upsert(
      ENTITY,
      ID,
      { kind: "Full", value: { qty: 15 } },
      undefined,
      new Uint8Array(32).fill(7),
    );

    sideB.allowUpsert();
    await orch.runCycleAt(ENTITY, ID, NOW + 1);

    expect(await viewOf(innerA, ENTITY, ID)).toEqual({ qty: 17 });
    expect(await viewOf(innerB, ENTITY, ID)).toEqual({ qty: 17 });
  });
});
