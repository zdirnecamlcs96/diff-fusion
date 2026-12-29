/** decideBatch vectors + positional outputs (mirrors Rust). */
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { applyResolution } from "../../src/application/orchestrator.js";
import {
  buildPolicyDocument,
  parsePolicyDocument,
} from "../../src/application/policy/declaration.js";
import { MergeContext, resolve } from "../../src/application/policy/index.js";
import { threeWayDiffSplit } from "../../src/domain/diff/threeWay.js";
import type { JsonValue } from "../../src/domain/types.js";
import { kernelDecideBatchRaw } from "../../src/kernel.js";

interface Vector {
  name: string;
  items: string;
  policyDoc: string;
  ctx: string;
  expected: string;
  isErr: boolean;
}
const vectors = (
  JSON.parse(
    readFileSync(
      new URL("../../../../spec/vectors/decide-batch-vectors.json", import.meta.url),
      "utf8",
    ),
  ) as { decideBatch: Vector[] }
).decideBatch;

describe("decideBatch vectors", () => {
  it("has vectors", () => expect(vectors.length).toBeGreaterThanOrEqual(5));
  for (const v of vectors) {
    it(v.name, () => {
      if (v.isErr) {
        expect(() => kernelDecideBatchRaw(v.items, v.policyDoc, v.ctx)).toThrow();
      } else {
        expect(kernelDecideBatchRaw(v.items, v.policyDoc, v.ctx)).toBe(v.expected);
      }
    });
  }
});

it("native resolve and apply agree with the decideBatch vectors", () => {
  interface Item {
    agreed: JsonValue;
    base_a: JsonValue;
    a: JsonValue;
    base_b: JsonValue;
    b: JsonValue;
  }
  interface Output {
    error?: string;
    agreed_new?: JsonValue;
    resolved?: Array<{ path: string; value: JsonValue }>;
    conflicts?: Array<{ path: string; reason: string }>;
  }
  for (const v of vectors.filter((x) => !x.isErr)) {
    const items = JSON.parse(v.items) as Item[];
    const outputs = JSON.parse(v.expected) as Output[];
    const ctx = JSON.parse(v.ctx) as { system_a: string; system_b: string };
    const policies = buildPolicyDocument(parsePolicyDocument(JSON.parse(v.policyDoc)));
    items.forEach((item, i) => {
      const want = outputs[i];
      if (want === undefined || want.error !== undefined) return;
      const log = threeWayDiffSplit(item.agreed, item.base_a, item.a, item.base_b, item.b);
      const got = resolve(log, policies, new MergeContext(ctx.system_a, ctx.system_b));
      expect(
        got.conflicts.map((c) => [c.path, c.reason]),
        v.name,
      ).toEqual((want.conflicts ?? []).map((c) => [c.path, c.reason]));
      expect([...got.resolved], v.name).toEqual(
        (want.resolved ?? []).map((r) => [r.path, r.value]),
      );
      if (got.isClean()) {
        expect(applyResolution(item.agreed, got), v.name).toEqual(want.agreed_new);
      }
    });
  }
});

describe("decideBatch on 1,000 records", () => {
  it("returns 1,000 outputs in input order, including errors", () => {
    const items = Array.from({ length: 1000 }, (_, i) =>
      i === 500
        ? { canonical_id: "id-500", agreed: {} }
        : {
            canonical_id: `id-${i}`,
            agreed: { p: 10 },
            base_a: { p: 10 },
            a: { p: 12 },
            base_b: { p: 10 },
            b: { p: 13 },
          },
    );
    const out = JSON.parse(
      kernelDecideBatchRaw(
        JSON.stringify(items),
        '{"fields":{"p":{"kind":"additive"}}}',
        '{"system_a":"a","system_b":"b"}',
      ),
    ) as Array<{ canonical_id: string; error?: string; agreed_new?: unknown }>;
    expect(out).toHaveLength(1000);
    out.forEach((o, i) => {
      expect(o.canonical_id).toBe(`id-${i}`);
      if (i === 500) expect(typeof o.error).toBe("string");
      else expect(o.agreed_new).toEqual({ p: 15 });
    });
  });
});
