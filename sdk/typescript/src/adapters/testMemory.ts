/**
 * In-memory reference adapter.
 *
 * Used by the shared contract test suite and any integration test that
 * needs a {@link SystemPort} without hitting a network. Two instances with
 * different `systemType` labels simulate a two-system sync end to end.
 *
 * Behavior:
 * - Storage is a nested Map: entityType → externalId → entity.
 * - Reverse lookup uses a secondary entityType → canonicalId → externalId index.
 * - Version strings are monotonic decimal counters (`"1"`, `"2"`, ...).
 * - OCC is enforced: an upsert with a stale `expectVersion` throws a
 *   {@link SyncError} with `kind: "StaleWrite"`.
 * - Idempotency keys are tracked per entity: a repeat upsert with the same
 *   key is a no-op, returning the existing ref unchanged.
 * - `upsert` shallow-merges the pushed CIF's top-level fields onto any
 *   existing stored record — it never replaces the record wholesale, so
 *   fields the CIF mapping doesn't carry (native-only state) survive a
 *   push. See `ports/conformance.ts`.
 */

import { SyncError } from "../domain/error.js";
import type { JsonValue } from "../domain/types.js";
import {
  type BatchSystemPort,
  type Cursor,
  type FetchedRecord,
  type ItemResult,
  type Page,
  type UpsertItem,
  itemResult,
} from "../ports/batchSystem.js";
import {
  type Capabilities,
  type ConditionalWrites,
  ExternalRef,
  type SystemPort,
  type UpsertOutcome,
  type UpsertPayload,
  applyUpsertPayload,
} from "../ports/system.js";

interface StoredEntity {
  externalId: string;
  canonical: JsonValue;
  version: number;
  lastIdempotencyKey: Uint8Array | undefined;
  /** `writeSeq` at the last write; drives `listChangedSince`. */
  modifiedSeq: number;
  /** A tombstone: listed as deleted, invisible otherwise. */
  deleted?: boolean;
}

function keyEquals(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function getNested<V>(m: Map<string, Map<string, V>>, a: string, b: string): V | undefined {
  return m.get(a)?.get(b);
}

function setNested<V>(m: Map<string, Map<string, V>>, a: string, b: string, v: V): void {
  let inner = m.get(a);
  if (inner === undefined) {
    inner = new Map();
    m.set(a, inner);
  }
  inner.set(b, v);
}

function isJsonObject(v: JsonValue): v is { [k: string]: JsonValue } {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

/**
 * Shallow-merge `patch`'s top-level keys onto `base`. Non-object values
 * fall back to a straight replace (there's no sensible field to merge).
 */
function shallowMerge(base: JsonValue, patch: JsonValue): JsonValue {
  if (!isJsonObject(base) || !isJsonObject(patch)) return patch;
  return { ...base, ...patch };
}

/**
 * In-memory reference adapter. Also a native `BatchSystemPort`
 * with a configurable `maxBatchSize`, injectable per-item upsert failures, a
 * simulated latency and a requests-per-second limit. Latency and the limit
 * run on a virtual clock (`clockMs`, `advanceClock`), so a benchmark of
 * 10,000 records at 200 ms per call takes no real time. Every simulated API
 * call is counted (`apiCalls`). Mirrors Rust `TestMemoryAdapter`.
 */
export class TestMemoryAdapter implements BatchSystemPort {
  private readonly _systemType: string;
  private readonly entities: Map<string, Map<string, StoredEntity>> = new Map();
  private readonly canonicalIndex: Map<string, Map<string, string>> = new Map();
  private nextExternalId = 0;
  private nextVersion = 0;
  /** Hex of every idempotency key an upsert was applied with. */
  private readonly appliedKeys = new Set<string>();
  /** The version check and the write run in one synchronous step. */
  private conditionalWrites: ConditionalWrites = "Strong";
  /** entityType -> externalId -> canonical id. */
  private readonly canonicalOf: Map<string, Map<string, string>> = new Map();
  /** Bumped on every write. */
  private writeSeq = 0;
  private clock = 0;
  /** Virtual start times of the calls in the last second. */
  private recentCalls: number[] = [];
  private calls = 0;
  private readonly failingUpserts = new Set<string>();
  private readonly timingOutUpserts = new Set<string>();
  private batchSize = 1;
  private latencyMs = 0;
  private rateLimit: number | undefined;

  constructor(systemType: string) {
    this._systemType = systemType;
  }

  /**
   * Seed an entity directly. Bypasses the normal upsert path, useful for
   * tests that want to start the adapter in a specific state.
   */
  seed(entityType: string, canonicalId: string, canonical: JsonValue): ExternalRef {
    this.nextExternalId += 1;
    this.nextVersion += 1;
    const externalId = `EXT-${this.nextExternalId}`;
    const version = this.nextVersion;
    this.writeSeq += 1;
    const stored: StoredEntity = {
      externalId,
      canonical,
      version,
      lastIdempotencyKey: undefined,
      modifiedSeq: this.writeSeq,
    };
    setNested(this.entities, entityType, externalId, stored);
    this.index(entityType, canonicalId, externalId);
    return new ExternalRef(this._systemType, externalId, String(version));
  }

  systemType(): string {
    return this._systemType;
  }

  capabilities(): Capabilities {
    return { conditionalWrites: this.conditionalWrites };
  }

  /**
   * Declare a different conditional-write strength. Only the
   * declaration changes; the adapter still checks versions.
   */
  withConditionalWrites(strength: ConditionalWrites): this {
    this.conditionalWrites = strength;
    return this;
  }

  /** Records per batch call. Default 1. */
  withMaxBatchSize(n: number): this {
    this.batchSize = Math.max(1, n);
    return this;
  }

  /** Virtual latency added to the clock per API call. */
  withLatencyMs(ms: number): this {
    this.latencyMs = ms;
    return this;
  }

  /** At most `perSecond` API calls per virtual second; more are RateLimited. */
  withRateLimit(perSecond: number): this {
    this.rateLimit = perSecond;
    return this;
  }

  /** Make `upsert` fail (transient) for these canonical ids. */
  failUpsertsFor(canonicalIds: readonly string[]): void {
    for (const id of canonicalIds) this.failingUpserts.add(id);
  }

  /** Make `upsert` apply the write, then fail (a timeout after the write landed). */
  timeoutUpsertsFor(canonicalIds: readonly string[]): void {
    for (const id of canonicalIds) this.timingOutUpserts.add(id);
  }

  /** Undo `failUpsertsFor` and `timeoutUpsertsFor`. */
  clearInjectedFailures(): void {
    this.failingUpserts.clear();
    this.timingOutUpserts.clear();
  }

  /** A user deletes a record (no API call). It is listed as deleted. */
  deleteRecord(entityType: string, canonicalId: string): void {
    this.deleteNow(entityType, canonicalId);
  }

  private deleteNow(entityType: string, canonicalId: string): void {
    const externalId = getNested(this.canonicalIndex, entityType, canonicalId);
    const e =
      externalId === undefined ? undefined : getNested(this.entities, entityType, externalId);
    if (e === undefined)
      throw SyncError.transient(`entity not found: ${entityType}/${canonicalId}`);
    this.canonicalIndex.get(entityType)?.delete(canonicalId);
    e.deleted = true;
    e.modifiedSeq = this.writeSeq += 1;
  }

  /** A user edits top-level fields (no API call). */
  userEdit(
    entityType: string,
    canonicalId: string,
    changes: ReadonlyArray<readonly [string, JsonValue]>,
  ): void {
    const externalId = getNested(this.canonicalIndex, entityType, canonicalId);
    const e =
      externalId === undefined ? undefined : getNested(this.entities, entityType, externalId);
    if (e === undefined || e.deleted)
      throw SyncError.transient(`entity not found: ${entityType}/${canonicalId}`);
    e.canonical = {
      ...(e.canonical as Record<string, JsonValue>),
      ...Object.fromEntries(changes),
    };
    e.version = this.nextVersion += 1;
    e.modifiedSeq = this.writeSeq += 1;
  }

  /** Every live record as `[canonical id, value]` (no API call). */
  records(entityType: string): Array<[string, JsonValue]> {
    const out: Array<[string, JsonValue]> = [];
    for (const [externalId, e] of this.entities.get(entityType) ?? []) {
      if (!e.deleted)
        out.push([getNested(this.canonicalOf, entityType, externalId) ?? externalId, e.canonical]);
    }
    return out;
  }

  /** Simulated API calls so far. */
  apiCalls(): number {
    return this.calls;
  }

  /** The virtual clock, in ms. */
  clockMs(): number {
    return this.clock;
  }

  /** Move the virtual clock forward, e.g. to wait out a rate limit. */
  advanceClock(ms: number): void {
    this.clock += ms;
  }

  maxBatchSize(): number {
    return this.batchSize;
  }

  /** One simulated API call: rate limit, then count and add latency. */
  private call(): void {
    const now = this.clock;
    this.recentCalls = this.recentCalls.filter((t) => t + 1000 > now);
    if (this.rateLimit !== undefined && this.recentCalls.length >= this.rateLimit) {
      const oldest = this.recentCalls[0] ?? now;
      throw SyncError.rateLimited(oldest + 1000 - now);
    }
    this.recentCalls.push(now);
    this.calls += 1;
    this.clock += this.latencyMs;
  }

  private index(entityType: string, canonicalId: string, externalId: string): void {
    setNested(this.canonicalIndex, entityType, canonicalId, externalId);
    setNested(this.canonicalOf, entityType, externalId, canonicalId);
  }

  private makeRef(externalId: string, version: number): ExternalRef {
    return new ExternalRef(this._systemType, externalId, String(version));
  }

  async fetch(
    entityType: string,
    ext: ExternalRef,
  ): Promise<{ canonical: JsonValue; ref: ExternalRef }> {
    this.call();
    return this.fetchNow(entityType, ext);
  }

  async findByCanonicalId(
    entityType: string,
    canonicalId: string,
  ): Promise<ExternalRef | undefined> {
    this.call();
    return this.findNow(entityType, canonicalId);
  }

  async upsert(
    entityType: string,
    canonicalId: string,
    payload: UpsertPayload,
    expectVersion: string | undefined,
    idempotencyKey: Uint8Array,
  ): Promise<UpsertOutcome> {
    this.call();
    return this.upsertNow(entityType, canonicalId, payload, expectVersion, idempotencyKey);
  }

  async wasApplied(
    _entityType: string,
    _canonicalId: string,
    idempotencyKey: Uint8Array,
  ): Promise<boolean | undefined> {
    this.call();
    return this.appliedKeys.has(Buffer.from(idempotencyKey).toString("hex"));
  }

  async listChangedSince(
    entityType: string,
    cursor: Cursor | undefined,
    pageSize: number,
  ): Promise<Page<FetchedRecord>> {
    const { since, started, after } = parseCursor(cursor);
    // The cursor is taken at the START of a read, so a record
    // written during the read is listed again next time.
    const [startedSeq, startedMs] = started ?? [this.writeSeq, this.clock];
    this.call();
    const matching = [...(this.entities.get(entityType)?.values() ?? [])]
      .filter((e) => e.modifiedSeq > since && e.externalId > after)
      .sort((x, y) => (x.externalId < y.externalId ? -1 : x.externalId > y.externalId ? 1 : 0));
    const hasMore = matching.length > pageSize;
    const items = matching.slice(0, pageSize).map((e) => this.record(entityType, e));
    const last = items[items.length - 1]?.extRef.externalId;
    const nextCursor: Cursor =
      hasMore && last !== undefined
        ? {
            opaque: `${since}:${startedSeq}:${last}`,
            readStartedAtMs: startedMs,
          }
        : // Resume point: everything written since this read began.
          { opaque: `${startedSeq}::`, readStartedAtMs: startedMs };
    return { items, nextCursor, hasMore };
  }

  async deleteMany(entityType: string, refs: readonly ExternalRef[]) {
    return this.chunked(refs, async (ref) => {
      const cid = getNested(this.canonicalOf, entityType, ref.externalId);
      if (cid === undefined) throw SyncError.transient(`entity not found: ${ref.externalId}`);
      this.deleteNow(entityType, cid);
    });
  }

  async fetchMany(entityType: string, refs: readonly ExternalRef[]) {
    return this.chunked(refs, async (ext) => {
      const { canonical, ref } = this.fetchNow(entityType, ext);
      return {
        canonicalId: getNested(this.canonicalOf, entityType, ref.externalId),
        canonical,
        extRef: ref,
      };
    });
  }

  async findManyByCanonicalId(entityType: string, ids: readonly string[]) {
    return this.chunked(ids, async (id) => this.findNow(entityType, id));
  }

  async upsertMany(entityType: string, items: readonly UpsertItem[]) {
    return this.chunked(items, async (it) =>
      this.upsertNow(entityType, it.canonicalId, it.payload, it.expectVersion, it.idempotencyKey),
    );
  }

  /** One API call per chunk; a vendor-wide error fails every item of it. */
  private async chunked<I, T>(
    inputs: readonly I[],
    op: (input: I) => Promise<T>,
  ): Promise<ItemResult<T>[]> {
    const out: ItemResult<T>[] = [];
    for (let i = 0; i < inputs.length; i += this.batchSize) {
      const chunk = inputs.slice(i, i + this.batchSize);
      const gate = await itemResult(async () => this.call());
      if (!gate.ok) {
        for (const _ of chunk) out.push(gate);
        continue;
      }
      for (const input of chunk) out.push(await itemResult(() => op(input)));
    }
    return out;
  }

  private record(entityType: string, e: StoredEntity): FetchedRecord {
    return {
      canonicalId: getNested(this.canonicalOf, entityType, e.externalId),
      canonical: e.canonical,
      extRef: this.makeRef(e.externalId, e.version),
      ...(e.deleted === true ? { deleted: true } : {}),
    };
  }

  private fetchNow(
    entityType: string,
    ext: ExternalRef,
  ): { canonical: JsonValue; ref: ExternalRef } {
    const e = getNested(this.entities, entityType, ext.externalId);
    if (e === undefined || e.deleted === true) {
      throw SyncError.transient(`entity not found: ${entityType}/${ext.externalId}`);
    }
    return {
      canonical: e.canonical,
      ref: this.makeRef(e.externalId, e.version),
    };
  }

  private findNow(entityType: string, canonicalId: string): ExternalRef | undefined {
    const externalId = getNested(this.canonicalIndex, entityType, canonicalId);
    if (externalId === undefined) return undefined;
    const e = getNested(this.entities, entityType, externalId);
    if (e === undefined) return undefined;
    return this.makeRef(e.externalId, e.version);
  }

  private upsertNow(
    entityType: string,
    canonicalId: string,
    payload: UpsertPayload,
    expectVersion: string | undefined,
    idempotencyKey: Uint8Array,
  ): UpsertOutcome {
    if (this.failingUpserts.has(canonicalId)) {
      throw SyncError.transient(`injected failure for ${canonicalId}`);
    }
    const existingExtId = getNested(this.canonicalIndex, entityType, canonicalId);
    let existingCanonical: JsonValue | undefined;

    if (existingExtId !== undefined) {
      const existing = getNested(this.entities, entityType, existingExtId);
      if (existing === undefined) {
        throw SyncError.transient("index points to missing entity");
      }

      if (
        existing.lastIdempotencyKey !== undefined &&
        keyEquals(existing.lastIdempotencyKey, idempotencyKey)
      ) {
        return { extRef: this.makeRef(existing.externalId, existing.version) };
      }

      if (expectVersion !== undefined && expectVersion !== String(existing.version)) {
        throw SyncError.staleWrite({
          system: this._systemType,
          expected: String(existing.version),
          message: `version mismatch: caller expected ${expectVersion}, current ${existing.version}`,
        });
      }

      existingCanonical = existing.canonical;
    } else if (expectVersion !== undefined) {
      throw SyncError.staleWrite({
        system: this._systemType,
        message: "caller supplied expect_version but no existing record",
      });
    }

    this.nextVersion += 1;
    const version = this.nextVersion;

    let externalId: string;
    if (existingExtId !== undefined) {
      externalId = existingExtId;
    } else {
      this.nextExternalId += 1;
      externalId = `EXT-${this.nextExternalId}`;
      this.index(entityType, canonicalId, externalId);
    }

    // Read-modify-write: shallow-merge the pushed CIF onto whatever's
    // already stored, so fields outside the CIF mapping (native-only local
    // state) survive the push instead of being wiped by replace.
    // ponytail: top-level shallow merge; deep path-merge if nested local fields ever needed
    const mergedCanonical =
      payload.kind === "Patch"
        ? // A patch sets only the paths it names.
          applyUpsertPayload(payload, existingCanonical ?? {})
        : existingCanonical !== undefined
          ? shallowMerge(existingCanonical, payload.value)
          : payload.value;

    const stored: StoredEntity = {
      externalId,
      canonical: mergedCanonical,
      version,
      lastIdempotencyKey: idempotencyKey,
      modifiedSeq: ++this.writeSeq,
    };
    setNested(this.entities, entityType, externalId, stored);

    this.appliedKeys.add(Buffer.from(idempotencyKey).toString("hex"));
    if (this.timingOutUpserts.has(canonicalId)) {
      throw SyncError.transient(`injected timeout for ${canonicalId} (the write landed)`);
    }
    return { extRef: this.makeRef(externalId, version) };
  }
}

/**
 * `opaque` = `"{since}:{started}:{after}"`; see the Rust adapter. `since`:
 * list writes after this write seq. `started`: the write seq when this read
 * began (empty = a new read). `after`: the last external id returned.
 */
function parseCursor(c: Cursor | undefined): {
  since: number;
  started: [number, number] | undefined;
  after: string;
} {
  if (c === undefined) return { since: 0, started: undefined, after: "" };
  const [since, started, ...rest] = c.opaque.split(":");
  if (since === undefined || started === undefined || rest.length === 0) {
    throw SyncError.transient(`bad cursor: ${c.opaque}`);
  }
  return {
    since: Number(since),
    started: started === "" ? undefined : [Number(started), c.readStartedAtMs],
    after: rest.join(":"),
  };
}
