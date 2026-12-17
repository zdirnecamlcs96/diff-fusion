/**
 * `EscalationQueue` port — where unresolved conflicts go for human review.
 *
 * App.md § 03 is explicit: ~5% of conflicts cannot be auto-resolved, and
 * throwing them away (or silently picking a winner) is worse than not
 * reconciling at all. The orchestrator routes these to an
 * {@link EscalationQueue} with full provenance so a reviewer can see *exactly*
 * what each side claimed and choose.
 *
 * This module defines the interface only. Concrete queues live in
 * `src/adapters` — the in-memory reference impl is at
 * `adapters/inMemoryEscalation.ts`.
 *
 * Async-by-default: see `ports/ancestor.ts` for the rationale.
 */

import type { UnresolvedConflict } from "../application/policy/index.js";
import { idempotencyKeyHex } from "../domain/idempotency.js";
import type { JsonValue } from "../domain/types.js";

/** Identifies one escalation: one conflicted path of one entity (plan § 1.8). */
export interface EscalationKey {
  readonly entityType: string;
  readonly canonicalId: string;
  readonly path: string;
}

export function sameEscalationKey(x: EscalationKey, y: EscalationKey): boolean {
  return x.entityType === y.entityType && x.canonicalId === y.canonicalId && x.path === y.path;
}

/**
 * One pending escalation: one conflicted path, with the full
 * `UnresolvedConflict` so the reviewer can see what each side claimed.
 * Mirrors Rust `EscalationItem`.
 */
export class EscalationItem {
  readonly entityType: string;
  readonly canonicalId: string;
  readonly conflict: UnresolvedConflict;
  /**
   * Hex hash of the conflicting values (base, A, B); equal to the Rust
   * `values_hash`. The same conflict seen again has the same hash, so
   * `EscalationQueue.upsert` keeps one item.
   */
  readonly valuesHash: string;
  /** The value a reviewer chose (`EscalationQueue.resolve`). */
  resolution: JsonValue | undefined;
  readonly createdAtMs: number;

  constructor(
    entityType: string,
    canonicalId: string,
    conflict: UnresolvedConflict,
    createdAtMs: number,
  ) {
    this.entityType = entityType;
    this.canonicalId = canonicalId;
    this.conflict = conflict;
    const c = conflict.change;
    this.valuesHash = idempotencyKeyHex(conflict.path, "escalation", "conflict", undefined, [
      c.oldValue,
      c.newFromA ?? null,
      c.newFromB ?? null,
    ]);
    this.resolution = undefined;
    this.createdAtMs = createdAtMs;
  }

  key(): EscalationKey {
    return { entityType: this.entityType, canonicalId: this.canonicalId, path: this.conflict.path };
  }
}

export class EscalationError extends Error {
  override readonly name = "EscalationError";

  constructor(message: string) {
    super(`escalation queue backend failure: ${message}`);
  }
}

/** Unresolved conflicts, at most one item per `EscalationKey`. */
export interface EscalationQueue {
  /**
   * Insert `item`. If an item with the same key exists: keep it when its
   * `valuesHash` is the same (the same conflict, seen again), else replace
   * it (the conflicting values changed).
   */
  upsert(item: EscalationItem): Promise<void>;
  len(): Promise<number>;
  isEmpty(): Promise<boolean>;
  /** The items of one entity. */
  openFor(entityType: string, canonicalId: string): Promise<EscalationItem[]>;
  /** Record the value a reviewer chose for `key`. Throws if there is no item. */
  resolve(key: EscalationKey, chosen: JsonValue): Promise<void>;
  /** Remove the item for `key`, if any. */
  remove(key: EscalationKey): Promise<void>;
}
