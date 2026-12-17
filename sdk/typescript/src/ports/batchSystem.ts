/**
 * `BatchSystemPort` — optional bulk operations on top of `SystemPort`
 * (plan § 2.1). Mirrors Rust `ports::batch_system`.
 *
 * Rules every implementation follows (plan § 2.2):
 * - Results are positional: `results[i]` belongs to `inputs[i]`.
 * - One item's failure never fails the call; it becomes that item's error.
 * - A vendor-wide error (auth, 429) gives the same error for every item,
 *   `SyncError.rateLimited(retryAfterMs)` when the vendor gives a retry time.
 * - The cursor is taken at the START of a read, so records changed during
 *   the read are listed again next time.
 *
 * `Batched` gives any `SystemPort` default methods that loop over the
 * single-record calls; its `listChangedSince` throws `Unsupported`.
 */

import { SyncError } from "../domain/error.js";
import type { JsonValue } from "../domain/types.js";
import type {
  Capabilities,
  ExternalRef,
  SystemPort,
  UpsertOutcome,
  UpsertPayload,
} from "./system.js";

/** A record as read in bulk. */
export interface FetchedRecord {
  /** `undefined` when the system does not know the record's canonical id. */
  readonly canonicalId: string | undefined;
  readonly canonical: JsonValue;
  readonly extRef: ExternalRef;
  /** A listing reports a deleted record with `deleted: true` (plan § 3.3). */
  readonly deleted?: boolean;
}

/** Where a listing resumes. Opaque to callers; store it between runs. */
export interface Cursor {
  readonly opaque: string;
  /** When the read this cursor belongs to began. */
  readonly readStartedAtMs: number;
}

/** One page of a listing. */
export interface Page<T> {
  readonly items: T[];
  /**
   * Pass this to the next call. While `hasMore`, it continues the current
   * read; after the last page it is the resume point for the next run.
   */
  readonly nextCursor: Cursor | undefined;
  /** More pages remain in the current read. */
  readonly hasMore: boolean;
}

/** One write of `upsertMany`. */
export interface UpsertItem {
  readonly canonicalId: string;
  readonly payload: UpsertPayload;
  readonly expectVersion: string | undefined;
  readonly idempotencyKey: Uint8Array;
}

/** A per-item result (Rust `Result<T, SyncError>`). */
export type ItemResult<T> = { ok: true; value: T } | { ok: false; error: SyncError };

export interface BatchSystemPort extends SystemPort {
  /** Records changed since `cursor`, one page at a time. */
  listChangedSince(
    entityType: string,
    cursor: Cursor | undefined,
    pageSize: number,
  ): Promise<Page<FetchedRecord>>;
  /** Fetch many records; one result per input, same order. */
  fetchMany(entityType: string, refs: readonly ExternalRef[]): Promise<ItemResult<FetchedRecord>[]>;
  /** Resolve many canonical ids; `undefined` = not linked yet. */
  findManyByCanonicalId(
    entityType: string,
    ids: readonly string[],
  ): Promise<ItemResult<ExternalRef | undefined>[]>;
  /** Write many records; one result per input, same order. */
  upsertMany(entityType: string, items: readonly UpsertItem[]): Promise<ItemResult<UpsertOutcome>[]>;
  /** Vendor batch limit, e.g. 100 or 200 records per call. */
  maxBatchSize(): number;
  /** Delete many records (`DeletePolicy` `Propagate`). Optional. */
  deleteMany?(entityType: string, refs: readonly ExternalRef[]): Promise<ItemResult<void>[]>;
}

/** Run `f`; a thrown `SyncError` becomes that item's error. */
export async function itemResult<T>(f: () => Promise<T>): Promise<ItemResult<T>> {
  try {
    return { ok: true, value: await f() };
  } catch (e) {
    if (e instanceof SyncError) return { ok: false, error: e };
    throw e;
  }
}

/** Gives any `SystemPort` the default (one call per record) batch methods. */
export class Batched implements BatchSystemPort {
  constructor(readonly inner: SystemPort) {}

  systemType(): string {
    return this.inner.systemType();
  }
  capabilities(): Capabilities {
    return this.inner.capabilities?.() ?? { conditionalWrites: "None" };
  }
  fetch(entityType: string, ext: ExternalRef) {
    return this.inner.fetch(entityType, ext);
  }
  findByCanonicalId(entityType: string, canonicalId: string) {
    return this.inner.findByCanonicalId(entityType, canonicalId);
  }
  upsert(
    entityType: string,
    canonicalId: string,
    payload: UpsertPayload,
    expectVersion: string | undefined,
    idempotencyKey: Uint8Array,
  ) {
    return this.inner.upsert(entityType, canonicalId, payload, expectVersion, idempotencyKey);
  }
  async wasApplied(entityType: string, canonicalId: string, idempotencyKey: Uint8Array) {
    return this.inner.wasApplied?.(entityType, canonicalId, idempotencyKey);
  }
  normalize(value: JsonValue): JsonValue {
    return this.inner.normalize?.(value) ?? value;
  }
  wantsFullDocument(): boolean {
    return this.inner.wantsFullDocument?.() ?? false;
  }

  async listChangedSince(): Promise<Page<FetchedRecord>> {
    throw SyncError.unsupported(`${this.systemType()} cannot list changed records`);
  }
  async fetchMany(entityType: string, refs: readonly ExternalRef[]) {
    const out: ItemResult<FetchedRecord>[] = [];
    for (const r of refs) {
      out.push(
        await itemResult(async () => {
          const { canonical, ref } = await this.fetch(entityType, r);
          return { canonicalId: undefined, canonical, extRef: ref };
        }),
      );
    }
    return out;
  }
  async findManyByCanonicalId(entityType: string, ids: readonly string[]) {
    const out: ItemResult<ExternalRef | undefined>[] = [];
    for (const id of ids) out.push(await itemResult(() => this.findByCanonicalId(entityType, id)));
    return out;
  }
  async upsertMany(entityType: string, items: readonly UpsertItem[]) {
    const out: ItemResult<UpsertOutcome>[] = [];
    for (const it of items) {
      out.push(
        await itemResult(() =>
          this.upsert(entityType, it.canonicalId, it.payload, it.expectVersion, it.idempotencyKey),
        ),
      );
    }
    return out;
  }
  maxBatchSize(): number {
    return 1;
  }
}
