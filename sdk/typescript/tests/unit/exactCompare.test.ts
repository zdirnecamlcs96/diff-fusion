/** Plan § 1.9: exact comparison — absent vs null, and decimals (via the kernel). */
import { describe, expect, it } from "vitest";
import { kernelCompareJsonRaw } from "../../src/kernel.js";

const changes = (a: string, b: string) => (JSON.parse(kernelCompareJsonRaw(a, b)) as unknown[]).length;

describe("exact compare (plan 1.9)", () => {
  it("absent vs null is a change", () => {
    expect(changes("{}", '{"x":null}')).toBe(1);
    expect(changes('{"a":{}}', '{"a":{"x":null}}')).toBe(1);
  });
  it("0.1 + 0.2 vs 0.3 is a change", () => {
    expect(changes("0.30000000000000004", "0.3")).toBe(1);
  });
  it("5 vs 5.0 is not a change", () => {
    expect(changes("5", "5.0")).toBe(0);
    expect(changes('{"q":[5]}', '{"q":[5.0]}')).toBe(0);
  });
});
