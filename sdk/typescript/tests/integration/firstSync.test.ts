/**
 * First sync of a record with no stored state: every keyed row of either
 * side is kept.
 *
 * Port of `core/tests/first_sync_tests.rs`.
 */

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
import { MergeContext } from "../../src/application/policy/index.js";
import { threeWayDiffSplit } from "../../src/domain/diff/threeWay.js";
import type { JsonValue } from "../../src/domain/types.js";
import { kernelDecideBatch, kernelResolve } from "../../src/kernel.js";

const ET = "purchase_order";
const ID = "PO-1";

const lines = (rows: JsonValue): JsonValue => ({ lines: rows });

const POLICIES = {
  fields: {
    lines: {
      kind: "set_by_key" as const,
      identity: ["sku"],
      a_anchor: "a_id",
      b_anchor: "b_id",
      nested: { lots: { identity: ["lot"], a_anchor: "a_id", b_anchor: "b_id" } },
    },
  },
};

function sides(aDoc: JsonValue, bDoc: JsonValue) {
  const a = new TestMemoryAdapter("sys_a");
  const b = new TestMemoryAdapter("sys_b");
  a.seed(ET, ID, aDoc);
  b.seed(ET, ID, bDoc);
  return { a, b };
}

async function held(side: TestMemoryAdapter): Promise<JsonValue> {
  const ref = await side.findByCanonicalId(ET, ID);
  return (await side.fetch(ET, ref!)).canonical;
}

const orchestrator = (a: TestMemoryAdapter, b: TestMemoryAdapter) =>
  new Orchestrator(
    a,
    b,
    new InMemoryAncestorStore(),
    buildPolicyDocument(parsePolicyDocument(POLICIES)),
    new InMemoryEscalationQueue(),
  );

const batch = (a: TestMemoryAdapter, b: TestMemoryAdapter) =>
  new BatchOrchestrator({
    sideA: a,
    sideB: b,
    store: new InMemoryAncestorStore(),
    policies: POLICIES,
  });

const run = (orch: BatchOrchestrator) => orch.runBatch(ET, { kind: "Ids", ids: [ID] });

const X = { sku: "X", qty: 1 };
const Y = { sku: "Y", qty: 2 };
const Z = { sku: "Z", qty: 3 };
const A_DOC = lines([X, Y]);
const B_DOC = lines([X, Z]);
const BOTH = lines([X, Y, Z]);

async function expectFirstCycle(aDoc: JsonValue, bDoc: JsonValue, both: JsonValue) {
  const { a, b } = sides(aDoc, bDoc);
  const outcome = await orchestrator(a, b).runCycleAt(ET, ID, 1);
  expect(outcome.kind).toBe("Synced");
  expect(await held(a)).toEqual(both);
  expect(await held(b)).toEqual(both);
}

describe("first sync", () => {
  it("first_cycle_keeps_rows_only_one_side_has", async () => {
    await expectFirstCycle(A_DOC, B_DOC, BOTH);
  });

  it("first_batch_run_keeps_rows_only_one_side_has", async () => {
    const { a, b } = sides(A_DOC, B_DOC);
    const report = await run(batch(a, b));
    expect([report.synced, report.escalated]).toEqual([1, 0]);
    expect(await held(a)).toEqual(BOTH);
    expect(await held(b)).toEqual(BOTH);
  });

  it("first_cycle_keeps_nested_rows_only_one_side_has", async () => {
    const aDoc = lines([{ sku: "X", lots: [{ lot: "L1" }, { lot: "L2" }] }]);
    await expectFirstCycle(aDoc, lines([{ sku: "X", lots: [{ lot: "L1" }] }]), aDoc);
  });

  it("first_cycle_matched_pair_keeps_fields_only_a_holds", async () => {
    await expectFirstCycle(
      lines([{ sku: "X", qty: 1, a_id: "a1" }]),
      lines([{ sku: "X", qty: 6, b_id: "b1" }]),
      lines([{ sku: "X", qty: 6, a_id: "a1", b_id: "b1" }]),
    );
  });

  it("first_cycle_side_without_the_array_holds_no_rows", async () => {
    const aDoc = lines([X]);
    for (const bDoc of [{}, lines(null)]) {
      await expectFirstCycle(aDoc, bDoc, aDoc);
    }
  });

  it("a_row_removed_after_the_first_cycle_is_removed_on_the_other_side", async () => {
    const { a, b } = sides(A_DOC, B_DOC);
    const orch = orchestrator(a, b);
    await orch.runCycleAt(ET, ID, 1);
    expect(await held(b)).toEqual(BOTH);

    b.seed(ET, ID, B_DOC);
    await orch.runCycleAt(ET, ID, 2);
    expect(await held(a)).toEqual(B_DOC);
  });

  it("a_row_removed_after_an_idle_first_cycle_is_removed_on_the_other_side", async () => {
    const withoutY = lines([X]);
    for (const removedOnA of [false, true]) {
      const { a, b } = sides(A_DOC, A_DOC);
      const orch = orchestrator(a, b);
      expect(await orch.runCycleAt(ET, ID, 1)).toEqual({ kind: "NoOp" });

      (removedOnA ? a : b).seed(ET, ID, withoutY);
      await orch.runCycleAt(ET, ID, 2);
      expect(await held(a), `removedOnA=${removedOnA}`).toEqual(withoutY);
      expect(await held(b), `removedOnA=${removedOnA}`).toEqual(withoutY);
    }
  });

  it("an_idle_first_batch_run_of_a_linked_record_stores_a_state", async () => {
    // A blocked first run links the record and stores no state.
    const { a, b } = sides(A_DOC, lines([X, X]));
    const orch = batch(a, b);
    expect((await run(orch)).escalated).toBe(1);

    b.seed(ET, ID, A_DOC);
    const report = await run(orch);
    expect([report.noop, report.synced]).toEqual([1, 0]);

    a.seed(ET, ID, lines([X]));
    await run(orch);
    expect(await held(b)).toEqual(lines([X]));
  });

  it("first_cycle_blocked_on_a_keyed_array_stays_a_first_sync", async () => {
    const bDoc = lines([X, X, Z]);
    const { a, b } = sides(A_DOC, bDoc);
    const orch = orchestrator(a, b).withConflictMode("BlockField");
    for (const cycle of [1, 2, 3]) {
      const outcome = await orch.runCycleAt(ET, ID, cycle);
      expect(outcome.kind, `cycle ${cycle}`).toBe("Escalated");
      expect(await held(a), `cycle ${cycle}`).toEqual(A_DOC);
      expect(await held(b), `cycle ${cycle}`).toEqual(bDoc);
    }
    b.seed(ET, ID, B_DOC);
    await orch.runCycleAt(ET, ID, 4);
    expect(await held(a)).toEqual(BOTH);
    expect(await held(b)).toEqual(BOTH);
  });

  it("first_cycle_blocked_on_another_field_still_syncs_the_keyed_array", async () => {
    const { a, b } = sides({ lines: [X, Y], status: "open" }, { lines: [X, Z], status: "closed" });
    const orch = orchestrator(a, b).withConflictMode("BlockField");
    await orch.runCycleAt(ET, ID, 1);
    expect(await held(a)).toEqual({ lines: [X, Y, Z], status: "open" });
    expect(await held(b)).toEqual({ lines: [X, Y, Z], status: "closed" });

    b.seed(ET, ID, { lines: [X, Z], status: "closed" });
    await orch.runCycleAt(ET, ID, 2);
    expect(await held(a)).toEqual({ lines: [X, Z], status: "open" });
  });

  it("first_cycle_blocked_above_a_keyed_array_stays_a_first_sync", async () => {
    const policy = {
      fields: {
        "order.lines": {
          kind: "set_by_key" as const,
          identity: ["sku"],
          a_anchor: "a_id",
          b_anchor: "b_id",
        },
      },
    };
    const order = (rows: JsonValue): JsonValue => ({ order: { lines: rows } });
    const { a, b } = sides(order([X, Y]), {});
    const orch = new Orchestrator(
      a,
      b,
      new InMemoryAncestorStore(),
      buildPolicyDocument(parsePolicyDocument(policy)),
      new InMemoryEscalationQueue(),
    ).withConflictMode("BlockField");
    for (const cycle of [1, 2]) {
      expect((await orch.runCycleAt(ET, ID, cycle)).kind, `cycle ${cycle}`).toBe("Escalated");
    }
    b.seed(ET, ID, order([X]));
    await orch.runCycleAt(ET, ID, 3);
    expect(await held(a)).toEqual(order([X, Y]));
    expect(await held(b)).toEqual(order([X, Y]));
  });

  it("shadow_run_of_an_unsynced_record_keeps_rows_only_one_side_has", async () => {
    const { a, b } = sides(A_DOC, B_DOC);
    const report = await orchestrator(a, b).runShadow(ET, ID);
    expect(report.wouldWrite).toEqual(BOTH);
  });

  const decide = (ctx: MergeContext) =>
    kernelDecideBatch(
      [{ canonical_id: ID, agreed: A_DOC, base_a: A_DOC, a: A_DOC, base_b: A_DOC, b: B_DOC }],
      POLICIES,
      ctx,
    )[0];

  it("first_sync_flag_in_the_merge_context_keeps_rows_only_one_side_has", () => {
    expect(decide(new MergeContext("sys_a", "sys_b", true))?.agreed_new).toEqual(BOTH);
    const changelog = threeWayDiffSplit(A_DOC, A_DOC, A_DOC, A_DOC, B_DOC);
    const ctx = new MergeContext("sys_a", "sys_b", true);
    expect(kernelResolve(A_DOC, changelog, parsePolicyDocument(POLICIES), ctx).value).toEqual(BOTH);
  });

  it("without_the_flag_a_row_missing_on_one_side_reads_as_removed", () => {
    expect(decide(new MergeContext("sys_a", "sys_b"))?.agreed_new).toEqual(B_DOC);
  });
});
