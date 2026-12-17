/**
 * `AncestorStore` port — interface + shared types.
 *
 * The store holds one {@link SyncState} per entity (plan § 1.2): the last
 * merged decision (`agreed`), the last value of each side already reflected
 * in it (`baseA`, `baseB`), and the writes decided but not yet confirmed on
 * each side (`pendingA`, `pendingB`). A single shared ancestor cannot record
 * that one side's change was merged while the push to the other side failed;
 * that is what made a retry double-apply Additive and Append changes.
 *
 * This module defines the interface only. Concrete stores live in
 * `src/adapters` — an in-memory reference impl lives at
 * `adapters/inMemoryAncestor.ts`.
 *
 * # Async-by-default
 *
 * The Rust trait is synchronous, but the TS port follows plan §6: every method
 * is `async`. Future persistence adapters (Postgres, Redis, S3) will need it,
 * and changing the interface later would ripple through every call site.
 */

import type { Cursor } from "./batchSystem.js";
import type { JsonValue } from "../domain/types.js";

/**
 * Composite key for a sync state.
 *
 * `entityType` keeps different canonical shapes in the same store from
 * colliding (e.g. a `PurchaseOrder` with the same id as an `InventoryItem`).
 */
export class AncestorKey {
  readonly entityType: string;
  readonly canonicalId: string;

  constructor(entityType: string, canonicalId: string) {
    this.entityType = entityType;
    this.canonicalId = canonicalId;
  }
}

/** A write decided by a cycle but not yet confirmed on its target side. */
export interface Pending {
  /** The canonical value pushed to the side. */
  readonly value: JsonValue;
  /**
   * Key the push carried. The next cycle asks the side whether it was
   * applied (`SystemPort.wasApplied`).
   */
  readonly idempotencyKey: Uint8Array;
  /**
   * The version the push asserted. Once the side's version moves past it
   * without the key having been applied, the write can never land and is
   * dropped.
   */
  readonly expectVersion: string | undefined;
}

/** Per-entity sync state (plan § 1.2). Mirrors Rust `SyncState`. */
export class SyncState {
  /** The last merged decision. */
  agreed: JsonValue;
  /** The last A value already reflected in `agreed`. */
  baseA: JsonValue;
  /** The last B value already reflected in `agreed`. */
  baseB: JsonValue;
  /**
   * Writes to A decided but not confirmed. More than one can be outstanding
   * when a write's outcome is unknown (lost response, or a concurrent
   * runner) — see `spec/tla/README.md`.
   */
  pendingA: Pending[] = [];
  pendingB: Pending[] = [];
  /**
   * True when `baseA` is A's own form of `agreed` (A holds the decision,
   * possibly reformatted, plan § 1.4). An unchanged side that holds
   * `agreed` is not pushed again. Missing in older files: `false`.
   */
  holdsAgreedA = true;
  holdsAgreedB = true;
  /** Versions of A and B observed when this state was written. */
  versionA: string | undefined = undefined;
  versionB: string | undefined = undefined;
  /** Incremented on every write. Used by compare-and-swap (plan § 1.3). */
  seq = 0;
  /**
   * Milliseconds since unix epoch. The caller supplies this so tests and
   * deterministic replays can seed fixed timestamps.
   */
  updatedAtMs: number;

  /**
   * A state where both sides are known to hold `agreed`, nothing pending.
   * This is also how a pre-0.2 ancestor entry migrates.
   */
  constructor(agreed: JsonValue, updatedAtMs: number) {
    this.agreed = agreed;
    this.baseA = agreed;
    this.baseB = agreed;
    this.updatedAtMs = updatedAtMs;
  }

  /** Deep copy (values are JSON, keys are byte arrays). */
  clone(): SyncState {
    const out = new SyncState(this.agreed, this.updatedAtMs);
    Object.assign(out, structuredClone({ ...this }));
    return out;
  }

  /** True when both sides are known to hold `agreed` and nothing is pending. */
  isSettled(): boolean {
    return (
      jsonEqual(this.baseA, this.agreed) &&
      jsonEqual(this.baseB, this.agreed) &&
      this.pendingA.length === 0 &&
      this.pendingB.length === 0
    );
  }
}

/** Structural JSON equality (key order insensitive). */
export function jsonEqual(x: JsonValue, y: JsonValue): boolean {
  if (x === y) return true;
  if (typeof x !== "object" || typeof y !== "object" || x === null || y === null) return false;
  if (Array.isArray(x) !== Array.isArray(y)) return false;
  if (Array.isArray(x) && Array.isArray(y)) {
    return x.length === y.length && x.every((v, i) => jsonEqual(v, y[i] as JsonValue));
  }
  const xo = x as Record<string, JsonValue>;
  const yo = y as Record<string, JsonValue>;
  const keys = Object.keys(xo);
  return (
    keys.length === Object.keys(yo).length &&
    keys.every((k) => Object.hasOwn(yo, k) && jsonEqual(xo[k] as JsonValue, yo[k] as JsonValue))
  );
}

/**
 * Errors the store may raise. Kept narrow on purpose — real persistence
 * adapters can wrap I/O failures as `SyncError.Transient` at the orchestrator
 * seam.
 *
 * Thrown rather than returned (plan §5: `Result<T, E>` for adapter/IO failures
 * is a thrown `Error` in TS so stack traces survive and `try/catch` is the
 * single failure-handling shape).
 */
export class AncestorStoreError extends Error {
  override readonly name = "AncestorStoreError";

  constructor(message: string) {
    super(`ancestor store backend failure: ${message}`);
  }
}

/**
 * `compareAndPut` found a different `seq` than the caller expected
 * (`undefined` = missing). Another writer got there first; re-read and retry.
 * Mirrors Rust `AncestorStoreError::Conflict`.
 */
export class AncestorStoreConflict extends AncestorStoreError {
  readonly expected: number | undefined;
  readonly actual: number | undefined;

  constructor(expected: number | undefined, actual: number | undefined) {
    super(`sync state changed concurrently (expected seq ${expected}, found ${actual})`);
    this.expected = expected;
    this.actual = actual;
  }
}

/**
 * Read/write interface for sync states. All methods are async.
 *
 * Implementations MUST:
 * - return `undefined` from `get` when the key isn't stored (not throw)
 * - throw {@link AncestorStoreError} on backend failure
 * - be safe to call from a single orchestrator cycle serially; no cross-cycle
 *   concurrency guarantees required at this layer
 */
/**
 * A batch runner's proof that it holds the lease `name` (plan § 3.4). A
 * commit with a fence succeeds only while that lease is live and its token
 * is still `token` (spec/tla/BatchLease.tla, `FenceCheck = "Current"`).
 */
export interface Fence {
  readonly name: string;
  readonly token: number;
  /** The caller's clock, to judge whether the lease has expired. */
  readonly nowMs: number;
}

/**
 * Where a batch run resumes (plan § 3.1 step 6): each side's listing
 * cursor, and the records the last run left pending or failed.
 */
export interface Checkpoint {
  readonly a: Cursor | undefined;
  readonly b: Cursor | undefined;
  readonly retry: readonly string[];
}

/**
 * A record's link between the sides (plan § 3.3). `PendingCreateX`: a
 * create on side X was started and may have landed. `Deleted`: a tombstone;
 * the record is never re-created from the surviving side.
 */
export type LinkStatus = "PendingCreateA" | "PendingCreateB" | "Linked" | "Deleted";

export interface Link {
  readonly aId: string | undefined;
  readonly bId: string | undefined;
  readonly status: LinkStatus;
  /** Bumped by every write; `compareAndPutLinks` checks it. */
  readonly seq: number;
}

/** One write of `compareAndPutLinks`. */
export interface LinkEntry {
  readonly key: AncestorKey;
  readonly expectedSeq: number | undefined;
  readonly link: Link;
}

/** One write of `compareAndPutMany`. */
export interface CasEntry {
  readonly key: AncestorKey;
  readonly expectedSeq: number | undefined;
  readonly state: SyncState;
}

/** The fence did not match the live lease: the runner lost its lease. */
export class LeaseLost extends Error {
  override readonly name = "LeaseLost";
  constructor(lease: string) {
    super(`lease '${lease}' is no longer held by this runner`);
  }
}

/** Per-entry result of `compareAndPutMany`, in input order. */
export type CasResult = { ok: true } | { ok: false; error: AncestorStoreConflict | LeaseLost };

export interface AncestorStore {
  get(key: AncestorKey): Promise<SyncState | undefined>;
  /**
   * Write `state` only if the stored state's `seq` equals `expectedSeq`
   * (`undefined` = the key must not exist). Otherwise write nothing and
   * throw {@link AncestorStoreConflict}. The check and the write are atomic
   * with respect to other `compareAndPut` calls on the same key (plan
   * § 1.3). The store does not change `state.seq`; the caller sets it.
   */
  compareAndPut(key: AncestorKey, expectedSeq: number | undefined, state: SyncState): Promise<void>;

  // ---- Batch (plan § 3.1, § 3.4). Optional; the batch orchestrator
  // requires them. ----

  /** One result per key, in order. */
  getMany?(keys: readonly AncestorKey[]): Promise<(SyncState | undefined)[]>;
  /**
   * `compareAndPut` for each entry; one result per entry, in order. With a
   * `fence`, every entry fails with `LeaseLost` unless the fence's lease is
   * live and its token is current.
   */
  compareAndPutMany?(entries: readonly CasEntry[], fence?: Fence): Promise<CasResult[]>;
  /**
   * Take the lease `name` if it is free or expired. Returns a fencing token
   * that increases with every grant, or `undefined` while another runner
   * holds it.
   */
  acquireLease?(name: string, ttlMs: number, nowMs: number): Promise<number | undefined>;
  /** Extend the lease if `token` still holds it; `false` if it was lost. */
  renewLease?(name: string, token: number, ttlMs: number, nowMs: number): Promise<boolean>;
  /** Give the lease up early if `token` still holds it. */
  releaseLease?(name: string, token: number): Promise<void>;
  /** One link per key, in order (plan § 3.3). */
  getLinks?(keys: readonly AncestorKey[]): Promise<(Link | undefined)[]>;
  /** `compareAndPutMany` for links: positional, fenced, CAS on `seq`. */
  compareAndPutLinks?(entries: readonly LinkEntry[], fence: Fence): Promise<CasResult[]>;
  getCheckpoint?(name: string): Promise<Checkpoint | undefined>;
  /** Save the checkpoint; throws `LeaseLost` unless `fence` is current. */
  putCheckpoint?(name: string, checkpoint: Checkpoint, fence: Fence): Promise<void>;
}

/** A store's lease row (spec/tla/BatchLease.tla: `lease`). */
export interface LeaseRow {
  token: number;
  expiresAtMs: number;
}

/** Whether `fence` matches the live lease `row`. */
export function fenceOk(row: LeaseRow | undefined, fence: Fence): boolean {
  return row !== undefined && row.token === fence.token && row.expiresAtMs > fence.nowMs;
}
