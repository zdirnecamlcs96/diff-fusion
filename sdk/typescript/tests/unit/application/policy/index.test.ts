import { describe, expect, it } from "vitest";
import { buildPolicyDocument } from "../../../../src/application/policy/declaration.js";
import {
  type ChangeSource,
  type ConflictClass,
  type FieldChange,
  MergeContext,
  type MergeOutcome,
  type MergePolicy,
  PolicyMap,
  Resolution,
  type UnresolvedConflict,
  resolve,
} from "../../../../src/application/policy/index.js";
import { OwnedBy } from "../../../../src/application/policy/ownedBy.js";
import type { JsonValue } from "../../../../src/domain/types.js";

// Helper constructors to keep tests readable.
function change(
  path: string,
  old: JsonValue,
  a: JsonValue | undefined,
  b: JsonValue | undefined,
  source: ChangeSource,
): FieldChange {
  return {
    path,
    oldValue: old,
    newFromA: a,
    newFromB: b,
    source,
  };
}

class AlwaysResolveToA implements MergePolicy {
  name(): string {
    return "always_a";
  }
  merge(c: FieldChange, _ctx: MergeContext): MergeOutcome {
    const v = c.newFromA ?? c.oldValue;
    return { kind: "Resolved", value: v };
  }
}

class AlwaysConflict implements MergePolicy {
  name(): string {
    return "always_conflict";
  }
  merge(_c: FieldChange, _ctx: MergeContext): MergeOutcome {
    return { kind: "Conflict", reason: "by design" };
  }
}

describe("MergeContext", () => {
  it("stores system labels", () => {
    const ctx = new MergeContext("netsuite", "our_inventory");
    expect(ctx.system_a).toBe("netsuite");
    expect(ctx.system_b).toBe("our_inventory");
  });
});

describe("PolicyMap lookup", () => {
  it("returns registered policy by exact path", () => {
    const p = new AlwaysResolveToA();
    const map = new PolicyMap().with("x", p);
    expect(map.lookup("x")).toBe(p);
  });

  it("falls back to default when path unregistered", () => {
    const def = new AlwaysResolveToA();
    const map = new PolicyMap().withDefault(def);
    expect(map.lookup("y")).toBe(def);
  });

  it("explicit policy wins over default", () => {
    const def = new AlwaysResolveToA();
    const specific = new AlwaysConflict();
    const map = new PolicyMap().withDefault(def).with("y", specific);
    expect(map.lookup("y")).toBe(specific);
    expect(map.lookup("z")).toBe(def);
  });

  it("returns undefined when neither match", () => {
    const map = new PolicyMap();
    expect(map.lookup("anything")).toBeUndefined();
  });
});

describe("PolicyMap wildcard entries", () => {
  const wild = new AlwaysResolveToA();
  const other = new AlwaysConflict();
  const def = new AlwaysResolveToA();

  it("covers its prefix and every path inside it", () => {
    const map = new PolicyMap().with("supplier.*", wild);
    for (const path of ["supplier", "supplier.name", "supplier.extra.code"]) {
      expect(map.lookup(path), path).toBe(wild);
    }
    for (const path of ["suppliers", "supplier2.name", "other"]) {
      expect(map.lookup(path), path).toBeUndefined();
    }
    map.withDefault(def);
    for (const path of ["suppliers", "supplier2.name", "other"]) {
      expect(map.lookup(path), path).toBe(def);
    }
    expect(map.lookup("supplier.name")).toBe(wild);
  });

  it("does not let an entry without a wildcard reach inside", () => {
    const map = new PolicyMap().with("supplier", other);
    expect(map.lookup("supplier")).toBe(other);
    expect(map.lookup("supplier.name")).toBeUndefined();
  });

  it("prefers the exact entry over a wildcard", () => {
    const map = new PolicyMap().with("supplier.*", wild).with("supplier.name", other);
    expect(map.lookup("supplier.name")).toBe(other);
    expect(map.lookup("supplier.tax")).toBe(wild);
  });

  it("prefers the longest wildcard prefix", () => {
    const map = new PolicyMap().with("supplier.address.*", other).with("supplier.*", wild);
    expect(map.lookup("supplier.address.city")).toBe(other);
    expect(map.lookup("supplier.address")).toBe(other);
    expect(map.lookup("supplier.tax")).toBe(wild);
  });

  it("treats `*` alone as an exact entry", () => {
    const map = new PolicyMap().with("*", wild);
    expect(map.lookup("*")).toBe(wild);
    expect(map.lookup("supplier.name")).toBeUndefined();
    expect(map.lookup("supplier")).toBeUndefined();
  });

  it("treats `\\*` as an exact entry for a field named `*`", () => {
    const map = new PolicyMap().with("supplier.\\*", wild);
    expect(map.lookup("supplier.*")).toBe(wild);
    expect(map.lookup("supplier.name")).toBeUndefined();
    expect(map.lookup("supplier")).toBeUndefined();
  });

  it("reads escaped dots as part of a key", () => {
    const map = new PolicyMap().with("a\\.b.*", wild);
    expect(map.lookup("a\\.b.c")).toBe(wild);
    expect(map.lookup("a\\.b")).toBe(wild);
    expect(map.lookup("a.b")).toBeUndefined();

    const exact = new PolicyMap().with("x\\.*", other);
    expect(exact.lookup("x\\.*")).toBe(other);
    expect(exact.lookup("x\\.*.y")).toBeUndefined();
    expect(exact.lookup("x\\.y")).toBeUndefined();
    expect(exact.lookup("x")).toBeUndefined();
  });

  it("treats `.*` as an exact entry", () => {
    const map = new PolicyMap().with(".*", wild);
    expect(map.lookup(".*")).toBe(wild);
    expect(map.lookup("")).toBeUndefined();
    expect(map.lookup(".name")).toBeUndefined();
  });

  it("applies to document keys", () => {
    const map = buildPolicyDocument({
      fields: { "supplier.*": { kind: "owned_by", system: "sys_a" } },
    });
    expect(map.lookup("supplier.name")?.name()).toBe("owned_by");
  });

  it("is listed by sharedFields() as `<prefix>.*` unless owned_by", () => {
    const map = new PolicyMap()
      .with("zeta", other)
      .with("middle.*", wild)
      .with("owned.*", new OwnedBy("sys_a"))
      .with("alpha", other)
      .withDefault(def);
    expect(map.sharedFields()).toEqual([
      ["alpha", "always_conflict"],
      ["middle.*", "always_a"],
      ["zeta", "always_conflict"],
      ["*", "always_a"],
    ]);
  });

  it("is validated against the schema under `<prefix>.*`", () => {
    class Rejects extends AlwaysResolveToA {
      validateAgainstSchema(fieldSchema: JsonValue): string[] {
        return [JSON.stringify(fieldSchema)];
      }
    }
    const map = new PolicyMap().with("supplier.*", new Rejects());
    expect(map.validateAgainstSchema({ cif_schema: { supplier: {} } })).toEqual([
      "supplier.*: null",
    ]);
  });

  it("matches a path of 40,000 segments", () => {
    const map = new PolicyMap().with("a.*", wild);
    const rest = ".b".repeat(39_999);
    expect(map.lookup(`a${rest}`)).toBe(wild);
    expect(map.lookup(`c${rest}`)).toBeUndefined();
  });
});

describe("resolve()", () => {
  const ctx = new MergeContext("sys_a", "sys_b");

  it("unregistered_path_becomes_conflict", () => {
    const log = { changes: [change("x", 1, 2, undefined, "a")] };
    const r = resolve(log, new PolicyMap(), ctx);
    expect(r.resolved.size).toBe(0);
    expect(r.conflicts).toHaveLength(1);
    expect(r.conflicts[0]?.reason).toContain("no policy");
    expect(r.conflicts[0]?.class).toBe<ConflictClass>("NoPolicy");
    expect(r.conflicts[0]?.path).toBe("x");
  });

  it("default_policy_catches_unregistered", () => {
    const log = {
      changes: [change("x", 1, 10, undefined, "a"), change("y", 2, 20, undefined, "a")],
    };
    const policies = new PolicyMap().withDefault(new AlwaysResolveToA());
    const r = resolve(log, policies, ctx);
    expect(r.resolved.size).toBe(2);
    expect(r.resolved.get("x")).toBe(10);
    expect(r.resolved.get("y")).toBe(20);
    expect(r.conflicts).toHaveLength(0);
    expect(r.isClean()).toBe(true);
  });

  it("explicit_policy_overrides_default", () => {
    const log = {
      changes: [change("x", 1, 10, undefined, "a"), change("y", 2, 20, undefined, "a")],
    };
    const policies = new PolicyMap()
      .withDefault(new AlwaysResolveToA())
      .with("y", new AlwaysConflict());
    const r = resolve(log, policies, ctx);
    expect(r.resolved.size).toBe(1);
    expect(r.resolved.has("x")).toBe(true);
    expect(r.conflicts).toHaveLength(1);
    expect(r.conflicts[0]?.path).toBe("y");
    expect(r.conflicts[0]?.class).toBe<ConflictClass>("PolicyConflict");
  });

  it("conflict_reason_includes_policy_name", () => {
    const log = { changes: [change("x", 1, 2, undefined, "a")] };
    const policies = new PolicyMap().with("x", new AlwaysConflict());
    const r = resolve(log, policies, ctx);
    expect(r.conflicts[0]?.reason.startsWith("always_conflict:")).toBe(true);
  });

  it("preserves the original FieldChange in the conflict record", () => {
    const c = change("x", 1, 2, undefined, "a");
    const log = { changes: [c] };
    const r = resolve(log, new PolicyMap(), ctx);
    const conflict: UnresolvedConflict | undefined = r.conflicts[0];
    expect(conflict?.change.path).toBe("x");
    expect(conflict?.change.oldValue).toBe(1);
    expect(conflict?.change.newFromA).toBe(2);
    expect(conflict?.change.source).toBe("a");
  });

  it("returns a Resolution instance with isClean()", () => {
    const r = resolve({ changes: [] }, new PolicyMap(), ctx);
    expect(r).toBeInstanceOf(Resolution);
    expect(r.isClean()).toBe(true);
  });
});

describe("PolicyMap.validateAgainstSchema", () => {
  class RequiresElement implements MergePolicy {
    name(): string {
      return "requires_element";
    }
    merge(_c: FieldChange, _ctx: MergeContext): MergeOutcome {
      return { kind: "Conflict", reason: "unused" };
    }
    validateAgainstSchema(fieldSchema: JsonValue): string[] {
      if (
        fieldSchema === null ||
        typeof fieldSchema !== "object" ||
        Array.isArray(fieldSchema) ||
        !("element" in fieldSchema)
      ) {
        return ["expected `element`"];
      }
      return [];
    }
  }

  it("returns no errors when policies don't override validation (default empty)", () => {
    const map = new PolicyMap().with("x", new AlwaysResolveToA());
    const errors = map.validateAgainstSchema({ cif_schema: {} });
    expect(errors).toEqual([]);
  });

  it("prefixes errors with the policy path", () => {
    const map = new PolicyMap().with("items", new RequiresElement());
    const errors = map.validateAgainstSchema({ cif_schema: { items: {} } });
    expect(errors).toHaveLength(1);
    expect(errors[0]).toBe("items: expected `element`");
  });

  it("treats a missing path as null field_schema (matches Rust fallback)", () => {
    const map = new PolicyMap().with("ghost", new RequiresElement());
    const errors = map.validateAgainstSchema({ cif_schema: {} });
    expect(errors[0]).toBe("ghost: expected `element`");
  });
});

describe("MergeOutcome discriminated union", () => {
  it("exhaustive switches compile (kind tags are literal)", () => {
    const outcomes: MergeOutcome[] = [
      { kind: "Resolved", value: 1 },
      { kind: "Conflict", reason: "x" },
    ];
    for (const o of outcomes) {
      switch (o.kind) {
        case "Resolved":
          expect(o.value).toBe(1);
          break;
        case "Conflict":
          expect(o.reason).toBe("x");
          break;
        default: {
          const _exhaustive: never = o;
          throw new Error(`unreachable: ${JSON.stringify(_exhaustive)}`);
        }
      }
    }
  });
});

describe("ConflictClass values", () => {
  it("lists all three categories", () => {
    const classes: ConflictClass[] = ["NoPolicy", "PolicyConflict", "InvariantViolation"];
    expect(classes).toHaveLength(3);
  });
});
