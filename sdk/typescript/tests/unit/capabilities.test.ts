/** Plan § 1.7: shared fields need Strong conditional writes, unless opted out. */
import { describe, expect, it } from "vitest";
import { InMemoryAncestorStore } from "../../src/adapters/inMemoryAncestor.js";
import { InMemoryEscalationQueue } from "../../src/adapters/inMemoryEscalation.js";
import { TestMemoryAdapter } from "../../src/adapters/testMemory.js";
import { CapabilityError, Orchestrator } from "../../src/application/orchestrator.js";
import { PolicyMap } from "../../src/application/policy/index.js";
import { Additive } from "../../src/application/policy/additive.js";
import { OwnedBy } from "../../src/application/policy/ownedBy.js";

const build = (policies: PolicyMap, allowBestEffortSharedFields?: boolean) =>
  new Orchestrator(
    new TestMemoryAdapter("sys_a"),
    new TestMemoryAdapter("sys_b").withConditionalWrites("None"),
    new InMemoryAncestorStore(),
    policies,
    new InMemoryEscalationQueue(),
    { allowBestEffortSharedFields },
  );

describe("capabilities (plan 1.7)", () => {
  it("an Additive field with a None side fails construction", () => {
    const make = () => build(new PolicyMap().with("qty", new Additive()));
    expect(make).toThrow(CapabilityError);
    expect(make).toThrow(/qty.*additive.*sys_b.*allowBestEffortSharedFields/s);
  });
  it("succeeds with the opt-in", () => {
    expect(() => build(new PolicyMap().with("qty", new Additive()), true)).not.toThrow();
  });
  it("OwnedBy fields need no conditional writes", () => {
    expect(() => build(new PolicyMap().with("qty", new OwnedBy("sys_a")))).not.toThrow();
  });
});
