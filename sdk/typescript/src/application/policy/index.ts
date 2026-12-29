/**
 * Per-field merge policies — Tier 1 of the policy stack.
 *
 * Each `MergePolicy` decides how to reconcile one `FieldChange` from the
 * three-way diff. Policies are declarative and pure: given a change and a
 * context, they return a `MergeOutcome`. They never throw, never write,
 * never observe the clock.
 *
 * `resolve()` dispatches each `FieldChange` to the policy that applies to its
 * path. Unresolved paths (no policy, or policy returns `Conflict`) accumulate
 * in `Resolution.conflicts` for the escalation queue.
 */

import type { Changelog, FieldChange } from "../../domain/diff/threeWay.js";
import { prefixEnds } from "../../domain/jsonPath.js";
import type { JsonValue } from "../../domain/types.js";
import { type MergeOutcome, mergeOutcomeSchema } from "../../generated/mergeOutcome.js";

// Re-export the canonical Changelog shape from the domain layer so individual
// policy modules have a single import surface.
export type {
  ChangeSource,
  Changelog,
  FieldChange,
} from "../../domain/diff/threeWay.js";

/**
 * Labels for the two sides of a three-way diff, so per-field policies can
 * tell "A" and "B" apart by name (e.g. "netsuite" vs "our_inventory").
 */
export class MergeContext {
  readonly system_a: string;
  readonly system_b: string;
  /** The entity has no stored state, so there are no agreed rows. */
  readonly firstSync: boolean;

  constructor(systemA: string, systemB: string, firstSync = false) {
    this.system_a = systemA;
    this.system_b = systemB;
    this.firstSync = firstSync;
  }
}

/** The outcome of applying one policy to one `FieldChange`. */
export { mergeOutcomeSchema, type MergeOutcome };

/**
 * Pure per-field merge rule. Implementors are stateless and cheap to
 * construct (usually empty classes or small config).
 */
export interface MergePolicy {
  /** Stable name for logging, error messages, and the policy registry. */
  name(): string;

  /** Apply this policy to a single change. */
  merge(change: FieldChange, ctx: MergeContext): MergeOutcome;

  /**
   * Whether this policy merges a first sync by its own rule. A conflict of
   * such a policy on a first sync blocks the whole entity. Default: false.
   */
  firstSyncAware?(): boolean;

  /**
   * Validate this policy's config against the CIF schema definition for the
   * field it will govern. `fieldSchema` is the value at
   * `schema.cif_schema.<path>` — policies that care about element structure
   * (e.g. `SetByKey`) read `.element` from it and verify their anchor /
   * identity fields are declared there. Default: no errors.
   */
  validateAgainstSchema?(fieldSchema: JsonValue): string[];
}

/**
 * Cause category for an unresolved conflict. Enables per-class disposition
 * (reject / escalate / preserve-both) at the user layer, per the
 * Dropbox/Synology conflict-visibility pattern.
 *
 * Values kept as the Rust variant names (PascalCase) so JSON logs are
 * interchangeable.
 */
export type ConflictClass = "NoPolicy" | "PolicyConflict" | "InvariantViolation";

/** A conflict that survived resolution and must go to the escalation queue. */
export interface UnresolvedConflict {
  path: string;
  reason: string;
  class: ConflictClass;
  change: FieldChange;
}

/**
 * Per-path resolution result. `resolved` lists fields the orchestrator should
 * write; `conflicts` lists fields to escalate. Deterministic iteration order
 * because `Map` preserves insertion order.
 */
export class Resolution {
  readonly resolved: Map<string, JsonValue>;
  readonly conflicts: UnresolvedConflict[];

  constructor(resolved: Map<string, JsonValue> = new Map(), conflicts: UnresolvedConflict[] = []) {
    this.resolved = resolved;
    this.conflicts = conflicts;
  }

  isClean(): boolean {
    return this.conflicts.length === 0;
  }
}

/**
 * Map from canonical field path to the policy that governs it.
 *
 * An entry applies to its own path: `supplier` does not cover
 * `supplier.name`, but the wildcard entry `supplier.*` covers `supplier` and
 * every path inside it. Lookup takes the exact entry, else the wildcard entry
 * with the longest prefix, else the default; a path with none of these
 * becomes a conflict with class `NoPolicy` and escalates.
 */
export class PolicyMap {
  private readonly byPath = new Map<string, MergePolicy>();
  private readonly byPrefix = new Map<string, MergePolicy>();
  private prefixLengths: number[] = [];
  private default_?: MergePolicy;

  with(path: string, policy: MergePolicy): this {
    const dot = path.endsWith(".*") ? path.length - 2 : path.endsWith(".\\*") ? path.length - 3 : 0;
    if (dot <= 0 || ![...prefixEnds(path)].includes(dot)) {
      this.byPath.set(path, policy);
      return this;
    }
    const prefix = path.slice(0, dot);
    if (path.endsWith(".*")) {
      this.byPrefix.set(prefix, policy);
      this.prefixLengths = [...new Set([...this.prefixLengths, prefix.length])].sort(
        (x, y) => y - x,
      );
    } else {
      this.byPath.set(`${prefix}.*`, policy);
    }
    return this;
  }

  withDefault(policy: MergePolicy): this {
    this.default_ = policy;
    return this;
  }

  /**
   * Look up the policy for a path: the exact entry, else the wildcard entry
   * with the longest prefix, else the default. Returns `undefined` when none
   * applies.
   */
  lookup(path: string): MergePolicy | undefined {
    return this.byPath.get(path) ?? this.lookupWildcard(path) ?? this.default_;
  }

  private lookupWildcard(path: string): MergePolicy | undefined {
    for (const length of this.prefixLengths) {
      if (length !== path.length && path[length] !== ".") continue;
      const found = this.byPrefix.get(path.slice(0, length));
      if (found) return found;
    }
    return undefined;
  }

  /** Whether a `firstSyncAware` policy governs `path` or a path inside it. */
  firstSyncAwareWithin(path: string): boolean {
    return (
      this.lookup(path)?.firstSyncAware?.() === true ||
      this.entries().some(([at, p]) => at.startsWith(`${path}.`) && p.firstSyncAware?.() === true)
    );
  }

  private entries(): Array<[string, MergePolicy]> {
    const wildcards = [...this.byPrefix].map(([prefix, p]): [string, MergePolicy] => [
      `${prefix}.*`,
      p,
    ]);
    return [...this.byPath, ...wildcards];
  }

  /**
   * Validate every registered policy against a full CIF schema JSON (the
   * structure with a top-level `cif_schema` object). Returns an aggregated
   * list of problems with each entry prefixed by its path. An empty array
   * means everything lines up.
   */
  /**
   * Paths whose policy can write to both sides (any policy but `owned_by`),
   * sorted, with the policy name. The default policy is listed as `"*"`.
   * Mirrors Rust `shared_fields`.
   */
  sharedFields(): Array<[path: string, policy: string]> {
    const out: Array<[string, string]> = this.entries()
      .filter(([, p]) => p.name() !== "owned_by")
      .map(([path, p]): [string, string] => [path, p.name()])
      .sort(([x], [y]) => (x < y ? -1 : x > y ? 1 : 0));
    if (this.default_ !== undefined && this.default_.name() !== "owned_by") {
      out.push(["*", this.default_.name()]);
    }
    return out;
  }

  validateAgainstSchema(schema: JsonValue): string[] {
    const errors: string[] = [];
    const cifSchema = isPlainObject(schema) ? (schema.cif_schema ?? null) : null;
    for (const [path, policy] of this.entries()) {
      const fieldSchema: JsonValue =
        isPlainObject(cifSchema) && path in cifSchema ? (cifSchema[path] as JsonValue) : null;
      if (policy.validateAgainstSchema) {
        for (const e of policy.validateAgainstSchema(fieldSchema)) {
          errors.push(`${path}: ${e}`);
        }
      }
    }
    return errors;
  }
}

/**
 * Apply a `PolicyMap` to every change in a `Changelog`.
 *
 * A change with `ChangeSource::A` or `B` alone is always resolvable by
 * trivial rule — one side moved, the other did not, so the mover wins unless
 * an owner-based policy says otherwise. This function defers the decision to
 * the policy in all cases so overrides like `OwnedBy` (which can veto a
 * non-owner's change) work uniformly.
 */
export function resolve(changelog: Changelog, policies: PolicyMap, ctx: MergeContext): Resolution {
  const resolved = new Map<string, JsonValue>();
  const conflicts: UnresolvedConflict[] = [];

  for (const change of changelog.changes) {
    const policy = policies.lookup(change.path);
    if (policy === undefined) {
      conflicts.push({
        path: change.path,
        reason: `no policy declared for path '${change.path}'`,
        class: "NoPolicy",
        change,
      });
      continue;
    }

    const outcome = policy.merge(change, ctx);
    switch (outcome.kind) {
      case "Resolved":
        resolved.set(change.path, outcome.value);
        break;
      case "Conflict":
        conflicts.push({
          path: change.path,
          reason: `${policy.name()}: ${outcome.reason}`,
          class: "PolicyConflict",
          change,
        });
        break;
      default: {
        const _exhaustive: never = outcome;
        throw new Error(`unreachable MergeOutcome: ${JSON.stringify(_exhaustive)}`);
      }
    }
  }

  return new Resolution(resolved, conflicts);
}

function isPlainObject(value: JsonValue | null | undefined): value is { [k: string]: JsonValue } {
  return (
    value !== null && value !== undefined && typeof value === "object" && !Array.isArray(value)
  );
}
