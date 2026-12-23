/** decideBatch vectors + positional outputs (mirrors Rust). */
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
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
