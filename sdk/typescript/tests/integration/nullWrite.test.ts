/**
 * A write list holds no `(path, null)` for a field the side does not hold.
 * Port of the orchestrator tests in `core/tests/null_write_tests.rs`.
 */

import { describe, expect, it } from "vitest";
import { InMemoryAncestorStore } from "../../src/adapters/inMemoryAncestor.js";
import { InMemoryEscalationQueue } from "../../src/adapters/inMemoryEscalation.js";
import { TestMemoryAdapter } from "../../src/adapters/testMemory.js";
import { Orchestrator } from "../../src/application/orchestrator.js";
import { PolicyMap } from "../../src/application/policy/index.js";
import { OwnedBy } from "../../src/application/policy/ownedBy.js";
import type { JsonValue } from "../../src/domain/types.js";
import type { ExternalRef, UpsertOutcome, UpsertPayload } from "../../src/ports/system.js";

const ENTITY = "purchase_order";
const ID = "PO-1";
const NOW = 1_700_000_000_000;

/** Records its upserts and, with `dropNulls`, never returns a `null` field. */
class Recording extends TestMemoryAdapter {
  private upserts: UpsertPayload[] = [];
  fillsX = false;

  constructor(
    system: string,
    private readonly dropNulls = false,
  ) {
    super(system);
    this.seed(ENTITY, ID, { y: 2 });
  }

  takeUpserts(): UpsertPayload[] {
    return this.upserts.splice(0);
  }

  override async fetch(entityType: string, ext: ExternalRef) {
    const out = await super.fetch(entityType, ext);
    if (!this.dropNulls) return out;
    const entries = Object.entries(out.canonical as Record<string, JsonValue>);
    return { ...out, canonical: Object.fromEntries(entries.filter(([, v]) => v !== null)) };
  }

  override async upsert(
    entityType: string,
    canonicalId: string,
    payload: UpsertPayload,
    expectVersion: string | undefined,
    idempotencyKey: Uint8Array,
  ): Promise<UpsertOutcome> {
    this.upserts.push(payload);
    const out = await super.upsert(entityType, canonicalId, payload, expectVersion, idempotencyKey);
    if (!this.fillsX) return out;
    const held = () => this.records(entityType)[0]?.[1] as Record<string, JsonValue>;
    if (!("x" in held())) this.userEdit(entityType, canonicalId, [["x", 1]]);
    return { ...out, confirmed: structuredClone(held()) };
  }
}

function setup(dropNullsOnA: boolean, policies: PolicyMap) {
  const a = new Recording("sys_a", dropNullsOnA);
  const b = new Recording("sys_b");
  const orch = new Orchestrator(
    a,
    b,
    new InMemoryAncestorStore(),
    policies,
    new InMemoryEscalationQueue(),
  );
  const cycle = (n: number) => orch.runCycleAt(ENTITY, ID, NOW + n);
  return { a, b, cycle };
}

const ownedByA = () => new PolicyMap().withDefault(new OwnedBy("sys_a"));

describe("null writes", () => {
  it("a side that drops null fields settles", async () => {
    const { a, b, cycle } = setup(true, ownedByA());
    await cycle(1);
    b.userEdit(ENTITY, ID, [["x", 1]]);
    await cycle(2);
    a.takeUpserts();
    b.takeUpserts();
    for (const n of [3, 4, 5]) {
      expect(await cycle(n), `cycle ${n}`).toEqual({ kind: "NoOp" });
      expect(a.takeUpserts(), `cycle ${n}`).toEqual([]);
      expect(b.takeUpserts(), `cycle ${n}`).toEqual([]);
    }
  });

  it("a patch for another field does not name the missing one", async () => {
    const { a, b, cycle } = setup(false, ownedByA().with("y", new OwnedBy("sys_b")));
    await cycle(1);
    b.userEdit(ENTITY, ID, [
      ["x", 1],
      ["y", 3],
    ]);
    await cycle(2);
    expect(a.takeUpserts()).toEqual([{ kind: "Patch", changes: [["y", 3]] }]);
  });

  it("an owner's null reaches a side that saved a default", async () => {
    const { a, b, cycle } = setup(false, new PolicyMap().withDefault(new OwnedBy("sys_b")));
    a.fillsX = true;
    await cycle(1);
    b.userEdit(ENTITY, ID, [["y", 3]]);
    await cycle(2);
    await cycle(3);
    a.takeUpserts();
    b.userEdit(ENTITY, ID, [["x", null]]);
    for (const n of [4, 5, 6, 7]) await cycle(n);
    expect(a.takeUpserts()).toEqual([{ kind: "Patch", changes: [["x", null]] }]);
  });
});
