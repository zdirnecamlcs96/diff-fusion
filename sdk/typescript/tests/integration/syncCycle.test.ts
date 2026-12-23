/**
 * End-to-end integration tests for the full sync cycle.
 *
 * Port of `tests/integration/sync_cycle_tests.rs`. Every Rust `#[tokio::test]`
 * maps to a vitest test of the same name, verifying the non-negotiable
 * behaviours from App.md § 05:
 *
 * - Ancestor advances only after both pushes confirm.
 * - An idempotent re-push does not create a duplicate or bump the version.
 * - Genuine conflicts land in the escalation queue and do not silently resolve.
 * - Empty changelogs do nothing.
 */

import { describe, expect, it } from "vitest";
import { InMemoryAncestorStore } from "../../src/adapters/inMemoryAncestor.js";
import { InMemoryEscalationQueue } from "../../src/adapters/inMemoryEscalation.js";
import { TestMemoryAdapter } from "../../src/adapters/testMemory.js";
import { Orchestrator } from "../../src/application/orchestrator.js";
import { Additive } from "../../src/application/policy/additive.js";
import { PolicyMap } from "../../src/application/policy/index.js";
import {
  type Invariant,
  type InvariantOutcome,
  InvariantSet,
} from "../../src/application/policy/invariants.js";
import { OwnedBy } from "../../src/application/policy/ownedBy.js";
import { SyncError } from "../../src/domain/error.js";
import type { JsonValue } from "../../src/domain/types.js";
import { AncestorKey, SyncState } from "../../src/ports/ancestor.js";
import type { ExternalRef, SystemPort, UpsertPayload } from "../../src/ports/system.js";

const ENTITY = "purchase_order";
const ID = "PO-1";
const NOW = 1_700_000_000_000;

function buildOrchestrator(policies: PolicyMap) {
  const sideA = new TestMemoryAdapter("sys_a");
  const sideB = new TestMemoryAdapter("sys_b");
  const ancestor = new InMemoryAncestorStore();
  const escalation = new InMemoryEscalationQueue();
  const orch = new Orchestrator(sideA, sideB, ancestor, policies, escalation);
  return { orch, ancestor, escalation, sideA, sideB };
}

async function viewOf(side: TestMemoryAdapter, entityType: string, id: string): Promise<JsonValue> {
  const ref = await side.findByCanonicalId(entityType, id);
  if (ref === undefined) throw new Error(`no ref for ${entityType}/${id}`);
  const { canonical } = await side.fetch(entityType, ref);
  return canonical;
}

describe("identical_views_are_noop", () => {
  it("returns NoOp when neither side moved from ancestor", async () => {
    const policies = new PolicyMap().with("qty", new Additive());
    const { orch, ancestor, escalation, sideA, sideB } = buildOrchestrator(policies);

    sideA.seed(ENTITY, ID, { qty: 5 });
    sideB.seed(ENTITY, ID, { qty: 5 });
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ qty: 5 }, NOW - 1),
    );

    const outcome = await orch.runCycleAt(ENTITY, ID, NOW);
    expect(outcome).toEqual({ kind: "NoOp" });
    expect(await escalation.len()).toBe(0);
  });
});

describe("owned_field_propagates_one_way", () => {
  it("owner's change reaches non-owner; ancestor advances", async () => {
    const policies = new PolicyMap().with("price", new OwnedBy("sys_a"));
    const { orch, ancestor, escalation, sideA, sideB } = buildOrchestrator(policies);

    sideA.seed(ENTITY, ID, { price: 15 });
    sideB.seed(ENTITY, ID, { price: 10 });
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ price: 10 }, NOW - 1),
    );

    const outcome = await orch.runCycleAt(ENTITY, ID, NOW);
    expect(outcome.kind).toBe("Synced");
    if (outcome.kind === "Synced") {
      expect(outcome.pushedTo).toEqual(["sys_b"]);
    }

    // Ancestor advanced.
    const anc = await ancestor.get(new AncestorKey(ENTITY, ID));
    expect(anc?.agreed).toEqual({ price: 15 });
    expect(anc?.updatedAtMs).toBe(NOW);

    // B now reflects A's value.
    expect(await viewOf(sideB, ENTITY, ID)).toEqual({ price: 15 });

    expect(await escalation.len()).toBe(0);
  });
});

describe("additive_counters_accumulate_and_push_both_sides", () => {
  it("both deltas accumulate; both sides stale so both pushed", async () => {
    const policies = new PolicyMap().with("qty", new Additive());
    const { orch, ancestor, escalation, sideA, sideB } = buildOrchestrator(policies);

    sideA.seed(ENTITY, ID, { qty: 13 }); // +3 on A
    sideB.seed(ENTITY, ID, { qty: 12 }); // +2 on B
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ qty: 10 }, NOW - 1),
    );

    const outcome = await orch.runCycleAt(ENTITY, ID, NOW);
    expect(outcome.kind).toBe("Synced");
    if (outcome.kind === "Synced") {
      expect(outcome.pushedTo).toHaveLength(2);
      expect(outcome.pushedTo).toContain("sys_a");
      expect(outcome.pushedTo).toContain("sys_b");
    }

    const anc = await ancestor.get(new AncestorKey(ENTITY, ID));
    expect(anc?.agreed).toEqual({ qty: 15 });

    expect(await escalation.len()).toBe(0);
  });
});

describe("unresolvable_conflict_routes_to_escalation_and_blocks_writes", () => {
  it("escalates, leaves ancestor frozen, does not push", async () => {
    const policies = new PolicyMap();
    const { orch, ancestor, escalation, sideA, sideB } = buildOrchestrator(policies);

    sideA.seed(ENTITY, ID, { price: 15 });
    sideB.seed(ENTITY, ID, { price: 20 });
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ price: 10 }, NOW - 1),
    );

    const outcome = await orch.runCycleAt(ENTITY, ID, NOW);
    expect(outcome.kind).toBe("Escalated");
    if (outcome.kind === "Escalated") {
      expect(outcome.conflicts).toHaveLength(1);
      expect(outcome.conflicts[0]?.path).toBe("price");
    }

    // Ancestor unchanged.
    const anc = await ancestor.get(new AncestorKey(ENTITY, ID));
    expect(anc?.agreed).toEqual({ price: 10 });
    expect(anc?.updatedAtMs).toBe(NOW - 1);

    // Escalation received the item.
    expect(await escalation.len()).toBe(1);
    const snap = escalation.snapshot();
    expect(snap[0]?.entityType).toBe(ENTITY);
    expect(snap[0]?.canonicalId).toBe(ID);

    // Neither side's state changed.
    expect(await viewOf(sideA, ENTITY, ID)).toEqual({ price: 15 });
    expect(await viewOf(sideB, ENTITY, ID)).toEqual({ price: 20 });
  });
});

describe("replayed_cycle_is_idempotent", () => {
  it("second run sees ancestor caught up → NoOp; no duplicate writes", async () => {
    const policies = new PolicyMap().with("qty", new Additive());
    const { orch, escalation, sideA, sideB } = buildOrchestrator(policies);

    sideA.seed(ENTITY, ID, { qty: 13 });
    sideB.seed(ENTITY, ID, { qty: 12 });

    const first = await orch.runCycleAt(ENTITY, ID, NOW);
    expect(first.kind).toBe("Synced");

    const second = await orch.runCycleAt(ENTITY, ID, NOW + 1);
    expect(second).toEqual({ kind: "NoOp" });
    expect(await escalation.len()).toBe(0);
  });
});

describe("one_way_mode_propagates_source_and_reverts_target_drift", () => {
  it("source change propagates; target-side drift reverts; nothing escalated", async () => {
    const sideA = new TestMemoryAdapter("sys_a");
    const sideB = new TestMemoryAdapter("sys_b");
    const ancestor = new InMemoryAncestorStore();
    const escalation = new InMemoryEscalationQueue();

    sideA.seed(ENTITY, ID, { price: 20 }); // source moved
    sideB.seed(ENTITY, ID, { price: 99 }); // target drifted
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ price: 10 }, NOW - 1),
    );

    const orch = Orchestrator.oneWay(sideA, sideB, ancestor, escalation);

    const outcome = await orch.runCycleAt(ENTITY, ID, NOW);
    expect(outcome.kind).toBe("Synced");
    if (outcome.kind === "Synced") {
      expect(outcome.pushedTo).toContain("sys_b");
    }

    expect(await viewOf(sideA, ENTITY, ID)).toEqual({ price: 20 });
    expect(await viewOf(sideB, ENTITY, ID)).toEqual({ price: 20 });
    expect(await escalation.len()).toBe(0);
  });
});

// Tier-2 invariants -----------------------------------------------------

class RejectIfMarked implements Invariant {
  name(): string {
    return "reject_if_marked";
  }
  check(_previous: JsonValue, candidate: JsonValue): InvariantOutcome {
    if (
      typeof candidate === "object" &&
      candidate !== null &&
      !Array.isArray(candidate) &&
      (candidate as { must_fail?: JsonValue }).must_fail === true
    ) {
      return { kind: "Reject", reason: "candidate is marked must_fail" };
    }
    return { kind: "Pass" };
  }
}

describe("invariant_reject_blocks_pushes_and_escalates", () => {
  it("Tier-2 Reject does not push, does not advance ancestor", async () => {
    const sideA = new TestMemoryAdapter("sys_a");
    const sideB = new TestMemoryAdapter("sys_b");
    const ancestor = new InMemoryAncestorStore();
    const escalation = new InMemoryEscalationQueue();

    sideA.seed(ENTITY, ID, { must_fail: true, other: "a-val" });
    sideB.seed(ENTITY, ID, { must_fail: false, other: "b-val" });
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ must_fail: false, other: "anc-val" }, NOW - 1),
    );

    const policies = new PolicyMap().withDefault(new OwnedBy("sys_a"));
    const invariants = new InvariantSet().with(new RejectIfMarked());

    const orch = new Orchestrator(sideA, sideB, ancestor, policies, escalation).withInvariants(
      invariants,
    );

    const outcome = await orch.runCycleAt(ENTITY, ID, NOW);
    expect(outcome.kind).toBe("Escalated");
    if (outcome.kind === "Escalated") {
      expect(outcome.conflicts).toHaveLength(1);
      expect(outcome.conflicts[0]?.reason).toContain("reject_if_marked");
    }

    expect(await escalation.len()).toBe(1);

    // Ancestor did NOT advance.
    const anc = await ancestor.get(new AncestorKey(ENTITY, ID));
    expect(anc?.agreed).toEqual({ must_fail: false, other: "anc-val" });
    expect(anc?.updatedAtMs).toBe(NOW - 1);

    // Side B did NOT receive the poisoned value.
    expect(await viewOf(sideB, ENTITY, ID)).toEqual({
      must_fail: false,
      other: "b-val",
    });
  });
});

class CapQtyAt100 implements Invariant {
  name(): string {
    return "cap_qty_at_100";
  }
  check(_previous: JsonValue, candidate: JsonValue): InvariantOutcome {
    if (typeof candidate !== "object" || candidate === null || Array.isArray(candidate)) {
      return { kind: "Pass" };
    }
    const q = (candidate as { qty?: JsonValue }).qty;
    if (typeof q === "number" && q > 100) {
      return {
        kind: "Transform",
        value: { ...(candidate as { [k: string]: JsonValue }), qty: 100 },
      };
    }
    return { kind: "Pass" };
  }
}

describe("invariant_transform_rewrites_pushed_value", () => {
  it("Transform replaces candidate before push; ancestor stores transformed", async () => {
    const sideA = new TestMemoryAdapter("sys_a");
    const sideB = new TestMemoryAdapter("sys_b");
    const ancestor = new InMemoryAncestorStore();
    const escalation = new InMemoryEscalationQueue();

    sideA.seed(ENTITY, ID, { qty: 120 });
    sideB.seed(ENTITY, ID, { qty: 130 });
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ qty: 100 }, NOW - 1),
    );

    const policies = new PolicyMap().with("qty", new Additive());
    const invariants = new InvariantSet().with(new CapQtyAt100());

    const orch = new Orchestrator(sideA, sideB, ancestor, policies, escalation).withInvariants(
      invariants,
    );

    const outcome = await orch.runCycleAt(ENTITY, ID, NOW);
    expect(outcome.kind).toBe("Synced");

    expect(await viewOf(sideA, ENTITY, ID)).toEqual({ qty: 100 });
    expect(await viewOf(sideB, ENTITY, ID)).toEqual({ qty: 100 });

    const anc = await ancestor.get(new AncestorKey(ENTITY, ID));
    expect(anc?.agreed).toEqual({ qty: 100 });

    expect(await escalation.len()).toBe(0);
  });
});

class AlwaysPass implements Invariant {
  name(): string {
    return "always_pass";
  }
  check(_previous: JsonValue, _candidate: JsonValue): InvariantOutcome {
    return { kind: "Pass" };
  }
}

describe("invariant_pass_is_a_noop", () => {
  it("Pass invariant leaves baseline behaviour intact", async () => {
    const sideA = new TestMemoryAdapter("sys_a");
    const sideB = new TestMemoryAdapter("sys_b");
    const ancestor = new InMemoryAncestorStore();
    const escalation = new InMemoryEscalationQueue();

    sideA.seed(ENTITY, ID, { price: 15 });
    sideB.seed(ENTITY, ID, { price: 10 });
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ price: 10 }, NOW - 1),
    );

    const policies = new PolicyMap().with("price", new OwnedBy("sys_a"));
    const invariants = new InvariantSet().with(new AlwaysPass());

    const orch = new Orchestrator(sideA, sideB, ancestor, policies, escalation).withInvariants(
      invariants,
    );

    const outcome = await orch.runCycleAt(ENTITY, ID, NOW);
    expect(outcome.kind).toBe("Synced");
    if (outcome.kind === "Synced") {
      expect(outcome.pushedTo).toEqual(["sys_b"]);
    }

    const anc = await ancestor.get(new AncestorKey(ENTITY, ID));
    expect(anc?.agreed).toEqual({ price: 15 });
    expect(anc?.updatedAtMs).toBe(NOW);

    expect(await viewOf(sideB, ENTITY, ID)).toEqual({ price: 15 });

    expect(await escalation.len()).toBe(0);
  });
});

describe("shadow_mode_reports_without_writing", () => {
  it("runShadow produces a report but never touches adapters or ancestor", async () => {
    const policies = new PolicyMap().with("price", new OwnedBy("sys_a"));
    const { orch, ancestor, escalation, sideA, sideB } = buildOrchestrator(policies);

    sideA.seed(ENTITY, ID, { price: 15 });
    sideB.seed(ENTITY, ID, { price: 10 });
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ price: 10 }, NOW - 1),
    );

    const report = await orch.runShadow(ENTITY, ID);
    expect(report.changelog.changes.length).toBeGreaterThan(0);
    expect(report.resolution.isClean()).toBe(true);
    expect(report.wouldWrite).toEqual({ price: 15 });

    // Nothing changed externally.
    const anc = await ancestor.get(new AncestorKey(ENTITY, ID));
    expect(anc?.agreed).toEqual({ price: 10 });
    expect(anc?.updatedAtMs).toBe(NOW - 1);
    expect(await escalation.len()).toBe(0);

    expect(await viewOf(sideB, ENTITY, ID)).toEqual({ price: 10 });
  });
});

describe("bootstrap: missing ancestor uses side-A view as baseline", () => {
  it("first cycle with no ancestor treats A as the baseline", async () => {
    // A and B both carry the same value; no ancestor stored. The orchestrator
    // should see an empty changelog (A == bootstrapped-A, B == A) → NoOp.
    const policies = new PolicyMap();
    const { orch, ancestor, sideA, sideB } = buildOrchestrator(policies);

    sideA.seed(ENTITY, ID, { price: 10 });
    sideB.seed(ENTITY, ID, { price: 10 });

    const outcome = await orch.runCycleAt(ENTITY, ID, NOW);
    expect(outcome).toEqual({ kind: "NoOp" });
    // Ancestor was NOT written (bootstrap only happens inside the cycle for
    // diff purposes — NoOp short-circuits before commit).
    const anc = await ancestor.get(new AncestorKey(ENTITY, ID));
    expect(anc).toBeUndefined();
  });
});

// -- Compare-and-swap on the sync state ----------------------

/**
 * Holds the first two `findByCanonicalId` calls until both arrive, so two
 * cycles both read the sync state before either commits.
 */
class GatedAdapter implements SystemPort {
  private waiting: Array<() => void> = [];
  private remaining = 2;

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
    if (this.remaining > 0) {
      this.remaining--;
      await new Promise<void>((release) => {
        this.waiting.push(release);
        if (this.remaining === 0) for (const r of this.waiting) r();
      });
    }
    return this.inner.findByCanonicalId(entityType, canonicalId);
  }
  async upsert(
    entityType: string,
    canonicalId: string,
    canonical: UpsertPayload,
    expectVersion: string | undefined,
    idempotencyKey: Uint8Array,
  ) {
    return this.inner.upsert(entityType, canonicalId, canonical, expectVersion, idempotencyKey);
  }
  async wasApplied(entityType: string, canonicalId: string, idempotencyKey: Uint8Array) {
    return this.inner.wasApplied(entityType, canonicalId, idempotencyKey);
  }
}

describe("concurrent_cycles_exactly_one_commit_wins", () => {
  it("one commit wins, the loser reports StaleWrite, a retry converges once", async () => {
    const innerA = new TestMemoryAdapter("sys_a");
    const sideB = new TestMemoryAdapter("sys_b");
    innerA.seed(ENTITY, ID, { qty: 12 });
    sideB.seed(ENTITY, ID, { qty: 13 });
    const ancestor = new InMemoryAncestorStore();
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ qty: 10 }, NOW - 1),
    );
    const orch = new Orchestrator(
      new GatedAdapter(innerA),
      sideB,
      ancestor,
      new PolicyMap().with("qty", new Additive()),
      new InMemoryEscalationQueue(),
    );

    const results = await Promise.allSettled([
      orch.runCycleAt(ENTITY, ID, NOW),
      orch.runCycleAt(ENTITY, ID, NOW),
    ]);
    expect(results.filter((r) => r.status === "fulfilled")).toHaveLength(1);
    const loser = results.find((r) => r.status === "rejected") as PromiseRejectedResult;
    expect(loser.reason).toBeInstanceOf(SyncError);
    expect(loser.reason).toMatchObject({ kind: "StaleWrite" });

    expect(await orch.runCycleAt(ENTITY, ID, NOW + 1)).toEqual({
      kind: "NoOp",
    });
    expect(await viewOf(innerA, ENTITY, ID)).toEqual({ qty: 15 });
    expect(await viewOf(sideB, ENTITY, ID)).toEqual({ qty: 15 });
  });
});

// -- Store confirmed values, not sent values -----------------

/** Trims strings and rounds numbers to 2 places, like a reformatting vendor. */
function vendorNormalize(v: JsonValue): JsonValue {
  if (typeof v === "string") return v.trim();
  if (typeof v === "number") return Math.round(v * 100) / 100;
  if (Array.isArray(v)) return v.map(vendorNormalize);
  if (v !== null && typeof v === "object") {
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, vendorNormalize(x)]));
  }
  return v;
}

class NormalizingAdapter implements SystemPort {
  constructor(
    private readonly inner: TestMemoryAdapter,
    private readonly reports: "confirmed" | "normalize",
  ) {}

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
  ) {
    const normalized: UpsertPayload =
      canonical.kind === "Full"
        ? { kind: "Full", value: vendorNormalize(canonical.value) }
        : {
            kind: "Patch",
            changes: canonical.changes.map(([path, v]) => [path, vendorNormalize(v)]),
          };
    const out = await this.inner.upsert(
      entityType,
      canonicalId,
      normalized,
      expectVersion,
      idempotencyKey,
    );
    const saved = (await this.inner.fetch(entityType, out.extRef)).canonical;
    return this.reports === "confirmed"
      ? { extRef: out.extRef, confirmed: saved }
      : { extRef: out.extRef };
  }
  normalize(value: JsonValue): JsonValue {
    return this.reports === "normalize" ? vendorNormalize(value) : value;
  }
}

describe("A reformatting side converges", () => {
  for (const reports of ["confirmed", "normalize"] as const) {
    it(`next cycle is NoOp (${reports})`, async () => {
      const sideA = new TestMemoryAdapter("sys_a");
      const innerB = new TestMemoryAdapter("sys_b");
      sideA.seed(ENTITY, ID, { name: "Widget  ", price: 10.129 });
      innerB.seed(ENTITY, ID, { name: "Old", price: 1 });
      const ancestor = new InMemoryAncestorStore();
      await ancestor.compareAndPut(
        new AncestorKey(ENTITY, ID),
        undefined,
        new SyncState({ name: "Old", price: 1 }, NOW - 1),
      );
      const orch = new Orchestrator(
        sideA,
        new NormalizingAdapter(innerB, reports),
        ancestor,
        new PolicyMap().withDefault(new OwnedBy("sys_a")),
        new InMemoryEscalationQueue(),
      );

      expect((await orch.runCycleAt(ENTITY, ID, NOW)).kind).toBe("Synced");
      expect(await orch.runCycleAt(ENTITY, ID, NOW + 1)).toEqual({ kind: "NoOp" });
    });
  }
});

// -- Push field-level patches --------------------------------

/**
 * No conditional writes (ignores expectVersion). The owner edits `x` on this
 * side just before the orchestrator's first push lands.
 */
class RacingOwnerAdapter implements SystemPort {
  private raced = false;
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
    payload: UpsertPayload,
    _expectVersion: string | undefined,
    idempotencyKey: Uint8Array,
  ) {
    if (!this.raced) {
      this.raced = true;
      const ownerEdit: UpsertPayload = { kind: "Patch", changes: [["x", 5]] };
      await this.inner.upsert(
        entityType,
        canonicalId,
        ownerEdit,
        undefined,
        new Uint8Array(32).fill(9),
      );
    }
    return this.inner.upsert(entityType, canonicalId, payload, undefined, idempotencyKey);
  }
}

describe("push_patches_only_stale_fields_so_a_concurrent_owner_edit_survives", () => {
  it("A's concurrent x edit survives; y arrives", async () => {
    const innerA = new TestMemoryAdapter("sys_a");
    const sideB = new TestMemoryAdapter("sys_b");
    innerA.seed(ENTITY, ID, { x: 1, y: 1 });
    sideB.seed(ENTITY, ID, { x: 1, y: 2 });
    const ancestor = new InMemoryAncestorStore();
    await ancestor.compareAndPut(
      new AncestorKey(ENTITY, ID),
      undefined,
      new SyncState({ x: 1, y: 1 }, NOW - 1),
    );
    const orch = new Orchestrator(
      new RacingOwnerAdapter(innerA),
      sideB,
      ancestor,
      new PolicyMap().with("x", new OwnedBy("sys_a")).with("y", new OwnedBy("sys_b")),
      new InMemoryEscalationQueue(),
    );

    await orch.runCycleAt(ENTITY, ID, NOW);

    expect(await viewOf(innerA, ENTITY, ID)).toEqual({ x: 5, y: 2 });
  });
});

// -- Escalation dedup + BlockField ---------------------------

/** `price` has no policy, and both sides moved it: a conflict. */
async function seedPriceConflict(
  a: TestMemoryAdapter,
  b: TestMemoryAdapter,
  ancestor: InMemoryAncestorStore,
): Promise<void> {
  a.seed(ENTITY, ID, { price: 15, qty: 5 });
  b.seed(ENTITY, ID, { price: 20, qty: 1 });
  await ancestor.compareAndPut(
    new AncestorKey(ENTITY, ID),
    undefined,
    new SyncState({ price: 10, qty: 1 }, NOW - 1),
  );
}

describe("ten_cycles_with_one_unresolved_conflict_leave_one_queue_item", () => {
  it("deduplicates the escalation", async () => {
    const { orch, ancestor, escalation, sideA, sideB } = buildOrchestrator(
      new PolicyMap().with("qty", new OwnedBy("sys_a")),
    );
    await seedPriceConflict(sideA, sideB, ancestor);

    for (let i = 0; i < 10; i++) await orch.runCycleAt(ENTITY, ID, NOW + i);

    expect(await escalation.len()).toBe(1);
    expect(escalation.snapshot()[0]!.conflict.path).toBe("price");
  });
});

describe("block_field_mode_syncs_a_clean_field_and_keeps_the_conflicted_one", () => {
  it("syncs qty, leaves price", async () => {
    const { orch, ancestor, escalation, sideA, sideB } = buildOrchestrator(
      new PolicyMap().with("qty", new OwnedBy("sys_a")),
    );
    const blockField = orch.withConflictMode("BlockField");
    await seedPriceConflict(sideA, sideB, ancestor);

    for (let i = 0; i < 3; i++) await blockField.runCycleAt(ENTITY, ID, NOW + i);

    expect(await viewOf(sideB, ENTITY, ID)).toEqual({ price: 20, qty: 5 });
    expect(await viewOf(sideA, ENTITY, ID)).toEqual({ price: 15, qty: 5 });
    const state = await ancestor.get(new AncestorKey(ENTITY, ID));
    expect(state?.agreed).toEqual({ price: 10, qty: 5 });
    expect(await escalation.len()).toBe(1);
  });
});

describe("resolve_escalation_applies_the_chosen_value_on_the_next_cycle", () => {
  it("pushes the chosen value and clears the item", async () => {
    const { orch, ancestor, escalation, sideA, sideB } = buildOrchestrator(
      new PolicyMap().with("qty", new OwnedBy("sys_a")),
    );
    await seedPriceConflict(sideA, sideB, ancestor);
    await orch.runCycleAt(ENTITY, ID, NOW);
    const key = escalation.snapshot()[0]!.key();

    await orch.resolveEscalation(key, 18);
    await orch.runCycleAt(ENTITY, ID, NOW + 1);

    expect(await viewOf(sideA, ENTITY, ID)).toEqual({ price: 18, qty: 5 });
    expect(await viewOf(sideB, ENTITY, ID)).toEqual({ price: 18, qty: 5 });
    expect(await escalation.len()).toBe(0);
  });
});
