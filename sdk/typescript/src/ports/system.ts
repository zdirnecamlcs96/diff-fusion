/**
 * `SystemPort` — the seam between the orchestrator and any single external
 * system.
 *
 * Every system (ERP, internal service, third-party API) implements the same
 * interface. Code above the port never branches on system identity; per-system
 * quirks are hidden inside the adapter.
 *
 * # Canonical-only
 *
 * The interface deals exclusively in canonical JSON values. Bidirectional
 * transformation (external shape ↔ canonical) is the adapter's private
 * concern. This keeps the orchestrator format-agnostic.
 *
 * # Optimistic concurrency
 *
 * Every {@link SystemPort.upsert} takes an `expectVersion`. If the external
 * system moved since the orchestrator last fetched, the adapter throws a
 * {@link SyncError} with `kind: "StaleWrite"` and the cycle restarts. Only a
 * check the system makes atomically with the write is safe (`"Strong"`). A
 * read-before-write check in the adapter is best effort (`"Weak"`): another
 * writer can land between the read and the write. Declare what the system
 * really does in `SystemPort.capabilities` (plan § 1.7).
 *
 * # Idempotency
 *
 * Every upsert takes a deterministic 32-byte idempotency key (see
 * `domain/idempotency.ts`). Adapters must forward it to the external system's
 * idempotency mechanism when supported, or maintain their own dedup table
 * when not.
 */

import { setAtPath } from "../domain/jsonPath.js";
import type { JsonValue } from "../domain/types.js";

/**
 * Identifies an entity in an external system.
 *
 * `version` is whatever the external system uses to detect concurrent
 * modifications — a revision number, an HTTP ETag, a commit hash. It is
 * opaque to the orchestrator; only the adapter knows how to compare them.
 */
export class ExternalRef {
  readonly system: string;
  readonly externalId: string;
  readonly version: string | undefined;

  constructor(system: string, externalId: string, version: string | undefined) {
    this.system = system;
    this.externalId = externalId;
    this.version = version;
  }
}

/**
 * What `SystemPort.upsert` writes (plan § 1.6). Mirrors Rust `UpsertPayload`.
 * - `Full`: the whole canonical document; sent only to adapters that declare
 *   `wantsFullDocument()`.
 * - `Patch`: only the dotted paths where the side differs from the decision.
 *   Fields not named are left alone, so a concurrent edit to them survives
 *   even without conditional writes.
 */
export type UpsertPayload =
  | { kind: "Full"; value: JsonValue }
  | { kind: "Patch"; changes: Array<[path: string, value: JsonValue]> };

/** The document after applying `payload` onto `current` (`Full` replaces it). */
export function applyUpsertPayload(payload: UpsertPayload, current: JsonValue): JsonValue {
  if (payload.kind === "Full") return payload.value;
  const out = structuredClone(current);
  for (const [path, value] of payload.changes) setAtPath(out, path, value);
  return out;
}

/**
 * How a system enforces `expectVersion` on writes (plan § 1.7). Mirrors Rust
 * `ConditionalWrites`.
 * - `Strong`: the system rejects a stale version atomically with the write.
 * - `Weak`: the adapter reads the version, then writes: best effort.
 * - `None`: `expectVersion` is ignored.
 */
export type ConditionalWrites = "Strong" | "Weak" | "None";

/** What a system supports. See `SystemPort.capabilities`. */
export interface Capabilities {
  readonly conditionalWrites: ConditionalWrites;
}

/** Result of `SystemPort.upsert` (plan § 1.4). Mirrors Rust `UpsertOutcome`. */
export interface UpsertOutcome {
  /** The ref after the write, with the post-write version. */
  readonly extRef: ExternalRef;
  /**
   * The record as saved, in canonical form, when the system returns it.
   * Systems reformat values (trim, round); the orchestrator stores this as
   * the side's base so the reformatting is not seen as a user edit. Omitted:
   * the orchestrator uses `normalize` of the sent value instead.
   */
  readonly confirmed?: JsonValue;
}

/**
 * The adapter interface.
 *
 * Methods throw {@link SyncError} (from `domain/error.ts`) on adapter/IO
 * failures: `Transient` for retriable blips, `StaleWrite` when `expectVersion`
 * mismatches, `Conflict` for hard contract violations. Successful calls return
 * data directly.
 */
export interface SystemPort {
  /**
   * Stable identifier for this system — used in logs, policy contexts, and
   * {@link ExternalRef.system}.
   */
  systemType(): string;

  /** Fetch the current canonical view for the given external ref. */
  fetch(entityType: string, ext: ExternalRef): Promise<{
    canonical: JsonValue;
    ref: ExternalRef;
  }>;

  /**
   * Reverse lookup: find the external ref for a canonical id.
   *
   * This is the "findByCanonicalId" method whose absence causes most of the
   * duplicate-record class of bugs — when a webhook fires mid-cycle and the
   * adapter can't tell whether the entity already exists externally, it
   * creates a second record.
   */
  findByCanonicalId(
    entityType: string,
    canonicalId: string,
  ): Promise<ExternalRef | undefined>;

  /**
   * Upsert canonical state. Resolves to the new {@link ExternalRef} (with the
   * post-write version) and, when the system reports it, the saved record in
   * canonical form ({@link UpsertOutcome.confirmed}). The `idempotencyKey` is supplied by the orchestrator
   * via `idempotencyKey()` from `domain/idempotency.ts`.
   *
   * `expectVersion` is the orchestrator's assertion about the version it last
   * saw. When it mismatches, adapters MUST throw `SyncError` with
   * `kind: "StaleWrite"` rather than silently overwriting.
   *
   * `idempotencyKey` is always a 32-byte `Uint8Array` — enforced at runtime by
   * the orchestrator; adapters can rely on the length.
   */
  upsert(
    entityType: string,
    canonicalId: string,
    payload: UpsertPayload,
    expectVersion: string | undefined,
    idempotencyKey: Uint8Array,
  ): Promise<UpsertOutcome>;

  /**
   * What this system supports. Omitted: no conditional writes. The
   * orchestrator refuses a shared (non-`OwnedBy`) field unless both sides
   * are `"Strong"` (plan § 1.7).
   */
  capabilities?(): Capabilities;

  /**
   * True when this system can only write whole documents; the orchestrator
   * then sends a `Full` payload. Omitted: patches.
   */
  wantsFullDocument?(): boolean;

  /**
   * The canonical value this system would save for `value` (plan § 1.4).
   * Used when `upsert` returns no `confirmed` value. Omitted: identity.
   */
  normalize?(value: JsonValue): JsonValue;

  /**
   * Whether an earlier upsert carrying `idempotencyKey` was applied.
   *
   * The orchestrator calls this for writes whose outcome it does not know
   * (a failed push, a lost response). `true` / `false` is an exact answer.
   * Omit the method, or resolve to `undefined`, when the system cannot
   * tell; the orchestrator then falls back to comparing the side's current
   * value with the pushed value, which is **best effort**: a user edit that
   * happens to equal the pushed value is mistaken for the write (see
   * `spec/tla/README.md`, `SyncCycle_EchoValue`).
   */
  wasApplied?(
    entityType: string,
    canonicalId: string,
    idempotencyKey: Uint8Array,
  ): Promise<boolean | undefined>;
}
