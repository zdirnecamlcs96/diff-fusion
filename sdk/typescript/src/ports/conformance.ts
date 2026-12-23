/**
 * Conformance harness for {@link SystemPort} implementations.
 *
 * `tests/contract/systemPortContract.ts` already exercises adapters from
 * inside this package's own test suite, but it isn't shipped in `dist` — an
 * out-of-tree adapter package can't import it. This module is production
 * code so any `SystemPort` implementor can assert the same contract from
 * its own test suite.
 *
 * The port speaks CIF only (see the `SystemPort` module docs' "Canonical-
 * only" section): `upsert` receives a document containing just the fields
 * the two systems share. Fields the CIF mapping never sees are per-system
 * local state, and `upsert` must read-modify-write the shared paths onto
 * the existing native record rather than replace it wholesale — otherwise
 * a push silently deletes native-only data. Checking that needs a peek at
 * the adapter's native storage the port itself never exposes, hence
 * {@link RawAccess}: a tiny side door the adapter's own test supplies.
 *
 * Port of `core/src/ports/conformance.rs`.
 */

import { SyncError } from "../domain/error.js";
import { idempotencyKey } from "../domain/idempotency.js";
import type { JsonValue } from "../domain/types.js";
import {
  AncestorKey,
  type AncestorStore,
  AncestorStoreConflict,
  LeaseLost,
  SyncState,
} from "./ancestor.js";
import type { BatchSystemPort, Cursor, UpsertItem } from "./batchSystem.js";
import { ExternalRef, type SystemPort } from "./system.js";

/**
 * Adapter-supplied side door into native storage, bypassing the CIF-only
 * `SystemPort` surface. Only needed for the preservation check (C1) — the
 * other checks drive the port directly.
 */
export interface RawAccess {
  /**
   * Seed a raw native record directly in the adapter's backing store,
   * bypassing `upsert`. `native` may contain fields the CIF mapping never
   * touches — the harness uses that to prove a push doesn't clobber them.
   */
  seedRaw(entityType: string, canonicalId: string, native: JsonValue): Promise<ExternalRef>;

  /**
   * Read the native record back, bypassing whatever CIF projection the
   * port applies on `fetch`.
   */
  readRaw(entityType: string, canonicalId: string): Promise<JsonValue>;
}

/**
 * Assert a {@link SystemPort} implementation honors the port's documented
 * contract. Throws (with a message naming the violated rule) on the first
 * failing check.
 */
export async function assertSystemPortContract(port: SystemPort, raw: RawAccess): Promise<void> {
  await assertC1Preservation(port, raw);
  await assertC2VersionGuard(port);
  await assertC3Idempotency(port);
}

/**
 * C1 — preservation. `upsert` must update the shared CIF paths on the
 * existing native record and leave everything else alone (read-modify-
 * write, not replace) — see this module's doc comment.
 */
async function assertC1Preservation(port: SystemPort, raw: RawAccess): Promise<void> {
  const entityType = "conformance_entity";
  const canonicalId = "conformance-c1";
  const seeded = await raw.seedRaw(entityType, canonicalId, {
    shared: "old",
    native_only: "keep-me",
  });

  const cif: JsonValue = { shared: "new" };
  const ik = idempotencyKey(canonicalId, port.systemType(), "upsert", undefined, cif);
  (await port.upsert(entityType, canonicalId, { kind: "Full", value: cif }, seeded.version, ik))
    .extRef;

  const after = await raw.readRaw(entityType, canonicalId);
  const afterObj = after as Record<string, JsonValue>;
  if (afterObj.shared !== "new") {
    throw new Error("C1 preservation violated: upsert must update the shared path it was given");
  }
  if (afterObj.native_only !== "keep-me") {
    throw new Error(
      "C1 preservation violated: upsert must read-modify-write the native record, " +
        "not replace it — a native-only field vanished after a push",
    );
  }
}

/**
 * C2 — version guard. The port's "Optimistic concurrency" docs promise a
 * mismatched `expectVersion` throws `SyncError` with `kind: "StaleWrite"`
 * rather than silently overwriting, so every `SystemPort` must honor it —
 * this check always runs (no skip condition).
 */
async function assertC2VersionGuard(port: SystemPort): Promise<void> {
  const entityType = "conformance_entity";
  const canonicalId = "conformance-c2";
  const cif: JsonValue = { shared: "v1" };
  const ik1 = idempotencyKey(canonicalId, port.systemType(), "upsert", undefined, cif);
  const created = (
    await port.upsert(entityType, canonicalId, { kind: "Full", value: cif }, undefined, ik1)
  ).extRef;

  const stale = `stale-${created.version ?? "none"}`;
  const cif2: JsonValue = { shared: "v2" };
  const ik2 = idempotencyKey(canonicalId, port.systemType(), "upsert", undefined, cif2);

  let threw: unknown;
  try {
    (await port.upsert(entityType, canonicalId, { kind: "Full", value: cif2 }, stale, ik2)).extRef;
  } catch (e) {
    threw = e;
  }
  if (threw === undefined) {
    throw new Error(
      "C2 version guard violated: upsert with a mismatched expectVersion must be rejected, not silently applied",
    );
  }
  if (!(threw instanceof SyncError) || threw.kind !== "StaleWrite") {
    throw new Error(
      `C2 version guard violated: expected SyncError with kind "StaleWrite" on version mismatch, got ${String(threw)}`,
    );
  }
}

/**
 * C3 — idempotency. The port's "Idempotency" docs require adapters to
 * dedup a repeated `idempotencyKey` (via the external system's mechanism
 * or a table of their own), so every `SystemPort` must honor it — this
 * check always runs (no skip condition).
 */
async function assertC3Idempotency(port: SystemPort): Promise<void> {
  const entityType = "conformance_entity";
  const canonicalId = "conformance-c3";
  const cif: JsonValue = { shared: "same" };
  const ik = idempotencyKey(canonicalId, port.systemType(), "upsert", undefined, cif);

  const r1 = (
    await port.upsert(entityType, canonicalId, { kind: "Full", value: cif }, undefined, ik)
  ).extRef;
  const r2 = (
    await port.upsert(entityType, canonicalId, { kind: "Full", value: cif }, undefined, ik)
  ).extRef;

  if (r1.system !== r2.system || r1.externalId !== r2.externalId || r1.version !== r2.version) {
    throw new Error(
      "C3 idempotency violated: a repeat upsert with the same idempotency key must be a no-op, not create a new write",
    );
  }
}

/**
 * Assert an {@link AncestorStore} honors the compare-and-swap contract.
 * Throws naming the violated rule. `store` must be empty for
 * the key `("conformance", "e1")`. Mirrors Rust
 * `assert_ancestor_store_contract`.
 */
export async function assertAncestorStoreContract(store: AncestorStore): Promise<void> {
  const key = new AncestorKey("conformance", "e1");
  const state = (v: number, seq: number) => {
    const s = new SyncState({ v }, 1);
    s.seq = seq;
    return s;
  };
  const isConflict = async (p: Promise<void>) => {
    try {
      await p;
      return false;
    } catch (e) {
      return e instanceof AncestorStoreConflict;
    }
  };
  const check = (ok: boolean, rule: string) => {
    if (!ok) throw new Error(`AncestorStore contract violated: ${rule}`);
  };
  const seqOf = async () => (await store.get(key))?.seq;

  check((await store.get(key)) === undefined, "S0: missing key reads as undefined");
  check(
    await isConflict(store.compareAndPut(key, 0, state(0, 1))),
    "S1: expecting a seq on a missing key is a Conflict",
  );
  await store.compareAndPut(key, undefined, state(1, 1));
  check(
    (await store.get(key))?.agreed !== undefined && (await seqOf()) === 1,
    "S2: expected undefined creates a missing key",
  );
  check(
    await isConflict(store.compareAndPut(key, undefined, state(2, 1))),
    "S3: expected undefined on an existing key is a Conflict",
  );
  check(
    await isConflict(store.compareAndPut(key, 7, state(2, 8))),
    "S4: a wrong expected seq is a Conflict",
  );
  check((await seqOf()) === 1, "S4: a Conflict writes nothing");
  await store.compareAndPut(key, 1, state(2, 2));
  check((await seqOf()) === 2, "S5: the current seq replaces the state");

  const results = await Promise.allSettled(
    Array.from({ length: 8 }, (_, i) => store.compareAndPut(key, 2, state(100 + i, 3))),
  );
  const wins = results.filter((r) => r.status === "fulfilled").length;
  check(wins === 1, `S6: exactly one of 8 racing writers wins (got ${wins})`);
  check(
    results.every((r) => r.status === "fulfilled" || r.reason instanceof AncestorStoreConflict),
    "S6: losers fail with a Conflict",
  );
  check((await seqOf()) === 3, "S6: the winner's state is stored");
}

/**
 * Batch rules every `BatchSystemPort` follows: positional
 * results, isolated per-item failures, and a listing cursor that re-lists
 * records changed during a read. A port whose `listChangedSince` throws
 * `Unsupported` skips the listing rules. Mirrors Rust
 * `assert_batch_port_contract`.
 */
export async function assertBatchPortContract(port: BatchSystemPort): Promise<void> {
  const ET = "batch_contract";
  const fail = (msg: string): never => {
    throw new Error(`batch contract: ${msg}`);
  };
  const item = (id: string, n: number, expect?: string): UpsertItem => ({
    canonicalId: id,
    payload: { kind: "Full", value: { n } },
    expectVersion: expect,
    idempotencyKey: idempotencyKey(id, port.systemType(), "upsert", expect, { n }),
  });
  const value = <T>(r: { ok: true; value: T } | { ok: false; error: SyncError }, msg: string): T =>
    r.ok ? r.value : fail(`${msg}: ${r.error.message}`);

  // B1: upsertMany and findMany are positional.
  const written = await port.upsertMany(ET, [item("b1", 1), item("b2", 2), item("b3", 3)]);
  if (written.length !== 3) fail("B1: one result per item");
  const refs = written.map((r) => value(r, "B1: fresh inserts succeed").extRef);
  const found = await port.findManyByCanonicalId(ET, ["b3", "missing", "b1"]);
  if (found.length !== 3) fail("B1: one result per id");
  const ext = (i: number) => value(found[i]!, "B1: lookups succeed")?.externalId;
  if (ext(0) !== refs[2]!.externalId) fail("B1: position 0 is b3");
  if (ext(1) !== undefined) fail("B1: an unknown id is undefined");
  if (ext(2) !== refs[0]!.externalId) fail("B1: position 2 is b1");

  // B2: one failed item does not fail the others.
  const bogus = new ExternalRef(port.systemType(), "no-such-record", undefined);
  const fetched = await port.fetchMany(ET, [refs[0]!, bogus, refs[1]!]);
  if (fetched.length !== 3) fail("B2: one result per ref");
  const n = (i: number) => (value(fetched[i]!, `B2: item ${i} ok`).canonical as { n: number }).n;
  if (n(0) !== 1 || n(2) !== 2) fail("B2: the other records are read");
  if (fetched[1]!.ok) fail("B2: the missing record fails alone");

  if (port.capabilities?.().conditionalWrites === "Strong") {
    const mixed = await port.upsertMany(ET, [
      item("b4", 4),
      item("b1", 9, "stale-version"),
      item("b5", 5),
    ]);
    if (!mixed[0]!.ok || !mixed[2]!.ok) fail("B2: the other writes land");
    const stale = mixed[1]!;
    if (stale.ok || stale.error.kind !== "StaleWrite")
      fail("B2: a Strong port rejects the stale item alone");
  }

  // B3: listing. The cursor is taken at the start of a read.
  let first: Awaited<ReturnType<BatchSystemPort["listChangedSince"]>>;
  try {
    first = await port.listChangedSince(ET, undefined, 1);
  } catch (e) {
    if (e instanceof SyncError && e.kind === "Unsupported") return;
    throw e;
  }
  const changed = first.items[0]!;
  const changedId = changed.canonicalId ?? fail("B3: listed records carry their canonical id");
  const mid = await port.upsertMany(ET, [
    {
      canonicalId: changedId,
      payload: { kind: "Full", value: { n: 100 } },
      expectVersion: undefined,
      idempotencyKey: new Uint8Array(32).fill(0xb3),
    },
  ]);
  value(mid[0]!, "B3: the mid-read write lands");
  let cursor: Cursor | undefined = first.nextCursor;
  let hasMore = first.hasMore;
  const seen = [changed.extRef.externalId];
  while (hasMore) {
    const page = await port.listChangedSince(ET, cursor, 1);
    seen.push(...page.items.map((r) => r.extRef.externalId));
    cursor = page.nextCursor;
    hasMore = page.hasMore;
  }
  for (const r of refs) if (!seen.includes(r.externalId)) fail("B3: every record is listed");
  const next = await port.listChangedSince(ET, cursor, 1000);
  if (!next.items.some((r) => r.extRef.externalId === changed.extRef.externalId)) {
    fail("B3: a record changed during the read is listed again");
  }
}

/**
 * Batch store rules: `getMany` and `compareAndPutMany` are
 * positional, lease tokens increase, and a stale fence is rejected
 * (spec/tla/BatchLease.tla). Mirrors Rust `assert_batch_store_contract`.
 */
export async function assertBatchStoreContract(store: AncestorStore): Promise<void> {
  const fail = (msg: string): never => {
    throw new Error(`batch store contract: ${msg}`);
  };
  const { getMany, compareAndPutMany, acquireLease, renewLease, releaseLease } = store;
  const { getCheckpoint, putCheckpoint } = store;
  if (
    !getMany ||
    !compareAndPutMany ||
    !acquireLease ||
    !renewLease ||
    !releaseLease ||
    !getCheckpoint ||
    !putCheckpoint
  ) {
    return fail("the store must implement getMany, compareAndPutMany, leases and checkpoints");
  }
  const k = (id: string) => new AncestorKey("batch_store_contract", id);
  const st = (v: number, seq: number) => {
    const s = new SyncState({ v }, 1);
    s.seq = seq;
    return s;
  };
  await store.compareAndPut(k("1"), undefined, st(1, 1));
  await store.compareAndPut(k("2"), undefined, st(2, 1));

  // S7: getMany is positional.
  const got = await getMany.call(store, [k("2"), k("missing"), k("1")]);
  if (got.length !== 3) fail("S7: one result per key");
  if (JSON.stringify(got[0]?.agreed) !== '{"v":2}') fail("S7: position 0 is key 2");
  if (got[1] !== undefined) fail("S7: a missing key is undefined");
  if (JSON.stringify(got[2]?.agreed) !== '{"v":1}') fail("S7: position 2 is key 1");

  // S8: compareAndPutMany is positional; one conflict fails alone.
  const res = await compareAndPutMany.call(store, [
    { key: k("3"), expectedSeq: undefined, state: st(3, 1) },
    { key: k("1"), expectedSeq: 7, state: st(9, 8) },
    { key: k("2"), expectedSeq: 1, state: st(4, 2) },
  ]);
  if (res.length !== 3) fail("S8: one result per entry");
  if (!res[0]!.ok || !res[2]!.ok) fail("S8: the other entries are written");
  const r1 = res[1]!;
  if (r1.ok || !(r1.error instanceof AncestorStoreConflict))
    fail("S8: the stale entry conflicts alone");
  if ((await store.get(k("1")))?.seq !== 1) fail("S8: the stale entry wrote nothing");

  // S9: leases. Tokens increase; only the current, live token commits.
  const t1 = (await acquireLease.call(store, "L", 1000, 0)) ?? fail("S9: a free lease is granted");
  if ((await acquireLease.call(store, "L", 1000, 10)) !== undefined)
    fail("S9: a held lease is refused");
  const fenced = await compareAndPutMany.call(
    store,
    [{ key: k("4"), expectedSeq: undefined, state: st(4, 1) }],
    { name: "L", token: t1, nowMs: 20 },
  );
  if (!fenced[0]!.ok) fail("S9: the holder commits");
  if (!(await renewLease.call(store, "L", t1, 1000, 500))) fail("S9: the holder renews");
  const t2 =
    (await acquireLease.call(store, "L", 1000, 2000)) ?? fail("S9: an expired lease is granted");
  if (t2 <= t1) fail("S9: fencing tokens increase");
  const stale = await compareAndPutMany.call(
    store,
    [{ key: k("5"), expectedSeq: undefined, state: st(5, 1) }],
    { name: "L", token: t1, nowMs: 2001 },
  );
  const s0 = stale[0]!;
  if (s0.ok || !(s0.error instanceof LeaseLost)) fail("S9: a stale token is rejected");
  if ((await store.get(k("5"))) !== undefined) fail("S9: a stale token writes nothing");
  if (await renewLease.call(store, "L", t1, 1000, 2002)) fail("S9: a stale token cannot renew");
  await releaseLease.call(store, "L", t2);
  const t3 =
    (await acquireLease.call(store, "L", 1000, 2003)) ?? fail("S9: a released lease is granted");
  if (t3 <= t2) fail("S9: tokens keep increasing after a release");

  // S10: checkpoints round-trip, and only the lease holder saves one.
  const point = { a: { opaque: "x:1", readStartedAtMs: 5 }, b: undefined, retry: ["r1"] };
  if ((await getCheckpoint.call(store, "C")) !== undefined) fail("S10: no checkpoint yet");
  await putCheckpoint.call(store, "C", point, { name: "L", token: t3, nowMs: 2004 });
  if (JSON.stringify(await getCheckpoint.call(store, "C")) !== JSON.stringify(point)) {
    fail("S10: the checkpoint round-trips");
  }
  let rejected = false;
  try {
    await putCheckpoint.call(
      store,
      "C",
      { ...point, retry: [] },
      { name: "L", token: t2, nowMs: 2005 },
    );
  } catch (e) {
    rejected = e instanceof LeaseLost;
  }
  if (!rejected) fail("S10: a stale token cannot save a checkpoint");
}

/**
 * Link table rules: `getLinks` and `compareAndPutLinks` are
 * positional, CAS on `seq`, and refuse a stale fence.
 */
export async function assertLinkStoreContract(store: AncestorStore): Promise<void> {
  const fail = (msg: string): never => {
    throw new Error(`link store contract: ${msg}`);
  };
  const { getLinks, compareAndPutLinks, acquireLease } = store;
  if (!getLinks || !compareAndPutLinks || !acquireLease) {
    return fail("the store must implement getLinks, compareAndPutLinks and leases");
  }
  const k = (id: string) => new AncestorKey("link_contract", id);
  const token = (await acquireLease.call(store, "LL", 1000, 0)) ?? fail("L1: lease granted");
  const fence = { name: "LL", token, nowMs: 1 };
  const pending = { aId: "A-1", bId: undefined, status: "PendingCreateB", seq: 1 } as const;
  const put1 = await compareAndPutLinks.call(
    store,
    [{ key: k("1"), expectedSeq: undefined, link: pending }],
    fence,
  );
  if (!put1[0]!.ok) fail("L1: a new link is written");
  const got = await getLinks.call(store, [k("missing"), k("1")]);
  if (got[0] !== undefined) fail("L1: a missing link is undefined");
  if (JSON.stringify(got[1]) !== JSON.stringify(pending)) fail("L1: the link round-trips");

  const linked = { aId: "A-1", bId: "B-7", status: "Linked", seq: 2 } as const;
  const res = await compareAndPutLinks.call(
    store,
    [
      { key: k("1"), expectedSeq: undefined, link: linked },
      { key: k("1"), expectedSeq: 1, link: linked },
    ],
    fence,
  );
  const r0 = res[0]!;
  if (r0.ok || !(r0.error instanceof AncestorStoreConflict)) fail("L2: a stale seq conflicts");
  if (!res[1]!.ok) fail("L2: the current seq writes");
  if ((await getLinks.call(store, [k("1")]))[0]?.status !== "Linked") fail("L2: the write is kept");

  const stale = await compareAndPutLinks.call(
    store,
    [{ key: k("2"), expectedSeq: undefined, link: pending }],
    { name: "LL", token: token + 1, nowMs: 2 },
  );
  const s0 = stale[0]!;
  if (s0.ok || !(s0.error instanceof LeaseLost)) fail("L3: a stale token is rejected");
}
