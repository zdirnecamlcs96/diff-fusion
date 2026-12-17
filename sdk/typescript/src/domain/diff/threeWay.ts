/**
 * Three-way diff against a stored ancestor.
 *
 * For every leaf touched by A or B relative to the ancestor, emits a
 * `FieldChange` recording *which side moved*. That provenance signal is
 * what lets the policy layer resolve conflicts — without it, reconciliation
 * degenerates into time-based tie-breaking.
 *
 * Semantics:
 * - A changed, B unchanged → source = "a"
 * - A unchanged, B changed → source = "b"
 * - Both moved (even to the same value) → source = "both"
 *   "both" is not a conflict; the resolver decides whether the values agree.
 *
 * Delegates to the Rust WASM kernel via `kernelThreeWayDiff` — no
 * re-implemented leaf comparison.
 */

import { kernelThreeWayDiff, kernelThreeWayDiffSplit } from "../../kernel.js";
import type { JsonValue } from "../types.js";

export type ChangeSource = "a" | "b" | "both";

export interface FieldChange {
  path: string;
  oldValue: JsonValue;
  newFromA: JsonValue | undefined;
  newFromB: JsonValue | undefined;
  source: ChangeSource;
  /**
   * A's base at this path when A changed it AND that base differs from
   * `oldValue` (the agreed value) — plan § 1.2. Absent otherwise.
   */
  baseFromA?: JsonValue;
  baseFromB?: JsonValue;
}

export interface Changelog {
  changes: FieldChange[];
}

export function changelogIsEmpty(log: Changelog): boolean {
  return log.changes.length === 0;
}

export function threeWayDiff(ancestor: JsonValue, a: JsonValue, b: JsonValue): Changelog {
  return kernelThreeWayDiff(ancestor, a, b);
}

/**
 * Three-way diff with a separate base per side (plan § 1.2): a side changed
 * a path when its value differs from its own base. `oldValue` is `agreed`.
 * `threeWayDiff(anc, a, b)` equals `threeWayDiffSplit(anc, anc, a, anc, b)`.
 */
export function threeWayDiffSplit(
  agreed: JsonValue,
  baseA: JsonValue,
  a: JsonValue,
  baseB: JsonValue,
  b: JsonValue,
): Changelog {
  return kernelThreeWayDiffSplit(agreed, baseA, a, baseB, b);
}
