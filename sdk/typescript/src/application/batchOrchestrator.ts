/**
 * The batch orchestrator: collect → decide → apply → confirm
 * over many records, with the same per-record rules as `Orchestrator`.
 *
 * A run holds the lease for its entity type and fences every
 * store write with it (spec/tla/BatchLease.tla). Every decision is committed
 * before either vendor is written; a write that fails afterwards stays
 * pending and the next run confirms or retries it (spec/tla/SyncCycle.tla).
 *
 * Create, link and delete: a record on one side only is
 * created on the other, without duplicates, and linked; a deleted record
 * follows the `DeletePolicy`. Unresolved conflicts block the record
 * (`BlockEntity`) and are counted in `escalated`; they are not written to an
 * escalation queue. A blocked record is looked at again on every later
 * `ChangedSince` run until its conflict is gone (`spec/tla/BlockedRecord.tla`).
 */

import { type Changelog, threeWayDiffSplit } from "../domain/diff/threeWay.js";
import { SyncError } from "../domain/error.js";
import { idempotencyKey } from "../domain/idempotency.js";
import type { JsonValue } from "../domain/types.js";
import {
  AncestorKey,
  type AncestorStore,
  type CasEntry,
  type Checkpoint,
  type Fence,
  LeaseLost,
  type Link,
  type LinkEntry,
  type LinkStatus,
  type Pending,
  SyncState,
  jsonEqual,
} from "../ports/ancestor.js";
import type {
  BatchSystemPort,
  Cursor,
  FetchedRecord,
  ItemResult,
  UpsertItem,
} from "../ports/batchSystem.js";
import {
  type BatchClock,
  type RateLimit,
  type RateLimiter,
  TokenBucketRateLimiter,
} from "../ports/rateLimiter.js";
import type { ExternalRef, UpsertOutcome } from "../ports/system.js";
import {
  applyResolution,
  echoCheck,
  newPending,
  normalize,
  payloadFor,
  same,
  sameContent,
} from "./orchestrator.js";
import { buildPolicyDocument, parsePolicyDocument } from "./policy/declaration.js";
import { MergeContext, type PolicyMap, resolve } from "./policy/index.js";

/**
 * What to do when a linked record is deleted on one side.
 * In every case its link becomes a `Deleted` tombstone and it is never
 * re-created. `Propagate` also deletes it on the other side (the port
 * needs `deleteMany`); `Escalate` counts it in `escalated`.
 */
export type DeletePolicy = "Propagate" | "Ignore" | "Escalate";

export type BatchInput = { kind: "ChangedSince" } | { kind: "Ids"; ids: readonly string[] };

export interface RetryPolicy {
  readonly attempts: number;
  readonly baseMs: number;
  readonly capMs: number;
}

export interface BatchOrchestratorConfig {
  readonly sideA: BatchSystemPort;
  readonly sideB: BatchSystemPort;
  /** Must implement the batch, lease and checkpoint methods. */
  readonly store: AncestorStore;
  /** A policy document (`spec/schema/policy-document.schema.json`). */
  readonly policies: JsonValue;
  /** Default: `Date.now` and `setTimeout`. */
  readonly clock?: BatchClock;
  /** Jitter source in [0, 1). Default `Math.random`. */
  readonly random?: () => number;
  /** Token buckets per system type; ignored when `rateLimiter` is set. */
  readonly rateLimits?: Readonly<Record<string, RateLimit>>;
  readonly rateLimiter?: RateLimiter;
  /** Default: 3 attempts, base 500 ms, cap 30 s. */
  readonly retry?: RetryPolicy;
  /** Chunks in flight per side. Default 4. */
  readonly concurrency?: number;
  /** Default 60 s. */
  readonly leaseTtlMs?: number;
  /** Default `Escalate`. */
  readonly deletePolicy?: DeletePolicy;
  /**
   * Records that must exist on the target side before this one is created
   * there. Parents are created first; a record
   * whose parent is not `Linked` waits for a later run.
   */
  readonly dependsOn?: (entityType: string, canonicalId: string, value: JsonValue) => AncestorKey[];
  /** Test hooks. `afterCommit` runs after the decisions are committed. */
  readonly hooks?: { readonly afterCommit?: () => void | Promise<void> };
}

export interface BatchReport {
  /** `Held`: another runner holds the lease; this run did nothing. */
  readonly lease: "Acquired" | "Held";
  readonly seen: number;
  readonly noop: number;
  readonly synced: number;
  readonly escalated: number;
  /** Records left pending or not synced; the next run retries them. */
  readonly failed: string[];
  /** Requests this run sent to each side. */
  readonly apiCalls: { a: number; b: number };
  readonly durationMs: number;
}

type Side = "a" | "b";

interface Committed {
  readonly cid: string;
  readonly key: AncestorKey;
  readonly expectedSeq: number | undefined;
  readonly next: SyncState;
  readonly views: Record<Side, FetchedRecord>;
  readonly push: Record<Side, Pending | undefined>;
  readonly idle: boolean;
}

interface Create {
  readonly cid: string;
  readonly i: number;
  readonly to: Side;
  readonly source: FetchedRecord;
  readonly parents: AncestorKey[];
}

const SIDES: readonly Side[] = ["a", "b"];
const other = (s: Side): Side => (s === "a" ? "b" : "a");
const pendingCreate = (s: Side): LinkStatus => (s === "a" ? "PendingCreateA" : "PendingCreateB");
const linkKey = (k: AncestorKey) => `${k.entityType}\x00${k.canonicalId}`;

export class BatchOrchestrator {
  private readonly side: Record<Side, BatchSystemPort>;
  private readonly clock: BatchClock;
  private readonly random: () => number;
  private readonly limiter: RateLimiter | undefined;
  private readonly retry: RetryPolicy;
  private readonly concurrency: number;
  private readonly ttlMs: number;
  private readonly policies: PolicyMap;
  private calls = { a: 0, b: 0 };

  constructor(private readonly config: BatchOrchestratorConfig) {
    this.side = { a: config.sideA, b: config.sideB };
    this.clock = config.clock ?? {
      nowMs: () => Date.now(),
      sleep: (ms) => new Promise((r) => setTimeout(r, ms)),
    };
    this.random = config.random ?? Math.random;
    this.limiter =
      config.rateLimiter ??
      (config.rateLimits && new TokenBucketRateLimiter(config.rateLimits, this.clock));
    this.retry = config.retry ?? { attempts: 3, baseMs: 500, capMs: 30_000 };
    this.concurrency = config.concurrency ?? 4;
    this.ttlMs = config.leaseTtlMs ?? 60_000;
    this.policies = buildPolicyDocument(parsePolicyDocument(config.policies));
  }

  async runBatch(entityType: string, input: BatchInput): Promise<BatchReport> {
    const store = batchStore(this.config.store);
    const start = this.clock.nowMs();
    this.calls = { a: 0, b: 0 };
    const leaseName = `batch:${entityType}`;
    const report = (lease: BatchReport["lease"], r?: Partial<BatchReport>): BatchReport => ({
      lease,
      seen: 0,
      noop: 0,
      synced: 0,
      escalated: 0,
      failed: [],
      ...r,
      apiCalls: { ...this.calls },
      durationMs: this.clock.nowMs() - start,
    });

    // TLA+: Acquire (BatchLease). No lease, no reads and no writes.
    const token = await store.acquireLease(leaseName, this.ttlMs, this.clock.nowMs());
    if (token === undefined) return report("Held");
    const fence = (): Fence => ({ name: leaseName, token, nowMs: this.clock.nowMs() });
    const renew = async () => {
      if (!(await store.renewLease(leaseName, token, this.ttlMs, this.clock.nowMs()))) {
        throw new LeaseLost(leaseName);
      }
    };
    try {
      return report("Acquired", await this.run(store, entityType, input, fence, renew));
    } finally {
      // TLA+: Release (BatchLease)
      await store.releaseLease(leaseName, token);
    }
  }

  private async run(
    store: BatchStore,
    et: string,
    input: BatchInput,
    fence: () => Fence,
    renew: () => Promise<void>,
  ): Promise<Partial<BatchReport>> {
    const checkpointName = `batch:${et}`;
    const failed = new Set<string>();
    const retryNext = new Set<string>();

    // ---- 1. Collect ----
    const views: Record<Side, Map<string, FetchedRecord>> = { a: new Map(), b: new Map() };
    // Records a side reported deleted, or does not have.
    const gone: Record<Side, Set<string>> = { a: new Set(), b: new Set() };
    let ids: string[];
    let cursors: Record<Side, Cursor | undefined> | undefined;
    if (input.kind === "ChangedSince") {
      const checkpoint = await store.getCheckpoint(checkpointName);
      cursors = {
        a: await this.listAll(et, "a", checkpoint?.a, views.a, gone.a),
        b: await this.listAll(et, "b", checkpoint?.b, views.b, gone.b),
      };
      ids = [
        ...new Set([
          ...views.a.keys(),
          ...views.b.keys(),
          ...gone.a,
          ...gone.b,
          ...(checkpoint?.retry ?? []),
        ]),
      ];
    } else {
      ids = [...new Set(input.ids)];
    }
    // TLA+: ReadA / ReadB, for records the listing did not return.
    for (const s of SIDES) {
      for (const cid of await this.fetchMissing(et, s, ids, views[s], gone[s])) failed.add(cid);
    }
    await renew();
    // TLA+: ReadState. Read after the listing, because the listing decides
    // which states to read. SyncCycle_StateLast shows this is unsafe if
    // another cycle commits in between; here the lease rules that out: only
    // the lease holder commits states of this entity type (BatchLease), so
    // do not run `Orchestrator` cycles on the same entity type meanwhile.
    const keys = ids.map((cid) => new AncestorKey(et, cid));
    const stored = await store.getMany(keys);
    const links = await store.getLinks(keys);

    // TLA+: EchoCheck
    const nowMs = this.clock.nowMs();
    const work: Array<{ i: number; state: SyncState; v: Record<Side, FetchedRecord> }> = [];
    let noop = 0;
    let escalated = 0;
    // ---- 2. Link ----
    const linkWrites = new Map<string, LinkEntry>();
    const setLink = (i: number, l: Omit<Link, "seq">) =>
      linkWrites.set(ids[i]!, {
        key: keys[i]!,
        expectedSeq: links[i]?.seq,
        link: { ...l, seq: (links[i]?.seq ?? 0) + 1 },
      });
    const creates: Create[] = [];
    const deletes: Array<{ i: number; survivor: FetchedRecord; side: Side }> = [];
    for (const [i, cid] of ids.entries()) {
      if (failed.has(cid)) continue;
      const link = links[i];
      const va = views.a.get(cid);
      const vb = views.b.get(cid);
      if (link?.status === "Deleted" || (va === undefined && vb === undefined)) {
        // A tombstone is never re-created; a record gone from both sides is done.
        if (link !== undefined && link.status !== "Deleted") {
          setLink(i, { aId: link.aId, bId: link.bId, status: "Deleted" });
        }
        noop += 1;
        continue;
      }
      if (va === undefined || vb === undefined) {
        const [s, source] = va !== undefined ? (["a", va] as const) : (["b", vb!] as const);
        const known = link?.status === "Linked" || (link === undefined && stored[i] !== undefined);
        if (known) {
          deletes.push({ i, survivor: source, side: s });
        } else {
          const to = other(s);
          creates.push({
            cid,
            i,
            to,
            source,
            parents: this.config.dependsOn?.(et, cid, source.canonical) ?? [],
          });
          if (link?.status !== pendingCreate(to)) {
            // Record the create before calling the vendor.
            setLink(i, {
              aId: s === "a" ? source.extRef.externalId : undefined,
              bId: s === "b" ? source.extRef.externalId : undefined,
              status: pendingCreate(to),
            });
          }
        }
        continue;
      }
      if (link?.status !== "Linked") {
        // Found on both sides (or a create that landed): link it.
        setLink(i, { aId: va.extRef.externalId, bId: vb.extRef.externalId, status: "Linked" });
      }
      const state = stored[i]?.clone() ?? new SyncState(va.canonical, nowMs);
      for (const s of SIDES) {
        const side = this.side[s];
        const v = s === "a" ? va : vb;
        const echoed = await echoCheck(
          {
            wasApplied: (e, c, k) =>
              this.request(s, () => side.wasApplied?.(e, c, k) ?? Promise.resolve(undefined)),
            normalize: (x) => normalize(side, x),
          },
          et,
          cid,
          v.canonical,
          v.extRef,
          state.agreed,
          s === "a"
            ? { base: state.baseA, holdsAgreed: state.holdsAgreedA, pending: state.pendingA }
            : { base: state.baseB, holdsAgreed: state.holdsAgreedB, pending: state.pendingB },
        );
        if (s === "a") {
          ({
            base: state.baseA,
            holdsAgreed: state.holdsAgreedA,
            pending: state.pendingA,
          } = echoed);
        } else {
          ({
            base: state.baseB,
            holdsAgreed: state.holdsAgreedB,
            pending: state.pendingB,
          } = echoed);
        }
      }
      work.push({ i, state, v: { a: va, b: vb } });
    }

    // ---- 3. Decide: split diff + resolve per record, as in
    // Orchestrator.runCycleAt. The benchmark gate kept this single-record
    // path: one decideBatch call was slower than per-record calls
    // (bench-results/decide-batch.json). ----
    const committed: Committed[] = [];
    const [systemA, systemB] = [this.side.a.systemType(), this.side.b.systemType()];
    const ctx = new MergeContext(systemA, systemB);
    const firstCtx = new MergeContext(systemA, systemB, true);
    for (const { i, state, v } of work) {
      const cid = ids[i]!;
      let changelog: Changelog;
      let merged: JsonValue;
      try {
        changelog = threeWayDiffSplit(
          state.agreed,
          state.baseA,
          v.a.canonical,
          state.baseB,
          v.b.canonical,
        );
        merged = state.agreed;
        if (changelog.changes.length > 0) {
          const resolution = resolve(
            changelog,
            this.policies,
            stored[i] === undefined ? firstCtx : ctx,
          );
          if (!resolution.isClean()) {
            escalated += 1;
            retryNext.add(cid);
            continue;
          }
          merged = applyResolution(state.agreed, resolution);
        }
      } catch {
        // One record's kernel error (e.g. a non-numeric Additive field)
        // fails that record only.
        failed.add(cid);
        continue;
      }
      // TLA+: CommitDecision. Same rule as Orchestrator.runCycleAt.
      const holds = (view: JsonValue, base: JsonValue, held: boolean) =>
        same(view, merged) || (jsonEqual(merged, state.agreed) && same(view, base) && held);
      const holdsA = holds(v.a.canonical, state.baseA, state.holdsAgreedA);
      const holdsB = holds(v.b.canonical, state.baseB, state.holdsAgreedB);
      const next = state.clone();
      next.holdsAgreedA = holdsA;
      next.holdsAgreedB = holdsB;
      next.agreed = merged;
      next.baseA = v.a.canonical;
      next.baseB = v.b.canonical;
      next.versionA = v.a.extRef.version;
      next.versionB = v.b.extRef.version;
      const push = {
        a: holdsA ? undefined : newPending(this.side.a, cid, merged, v.a.extRef),
        b: holdsB ? undefined : newPending(this.side.b, cid, merged, v.b.extRef),
      };
      if (push.a !== undefined) next.pendingA.push(push.a);
      if (push.b !== undefined) next.pendingB.push(push.b);
      const old = stored[i];
      if (old !== undefined && sameContent(old, next)) {
        noop += 1;
        continue;
      }
      // A record with no state gets one even when idle, so later runs diff
      // against what both sides held. A newly linked record counts as synced.
      const idle =
        old === undefined &&
        changelog.changes.length === 0 &&
        next.isSettled() &&
        !linkWrites.has(cid);
      if (idle) noop += 1;
      next.seq = (old?.seq ?? 0) + 1;
      next.updatedAtMs = nowMs;
      committed.push({ cid, key: keys[i]!, expectedSeq: old?.seq, next, views: v, push, idle });
    }

    // Compare-and-swap on seq, fenced by the lease: links first, then the
    // decisions. A record that loses a CAS is dropped from this run and
    // retried by the next.
    await renew();
    const lost = new Set<string>();
    const linkEntries = [...linkWrites.values()];
    for (const [j, r] of (await store.compareAndPutLinks(linkEntries, fence())).entries()) {
      if (r.ok) continue;
      if (r.error instanceof LeaseLost) throw r.error;
      lost.add(linkEntries[j]!.key.canonicalId);
      retryNext.add(linkEntries[j]!.key.canonicalId);
    }
    const toCommit = committed.filter((c) => !lost.has(c.cid));
    const results = await store.compareAndPutMany(
      toCommit.map((c): CasEntry => ({ key: c.key, expectedSeq: c.expectedSeq, state: c.next })),
      fence(),
    );
    const live: Committed[] = [];
    for (const [j, r] of results.entries()) {
      if (r.ok) live.push(toCommit[j]!);
      else if (r.error instanceof LeaseLost) throw r.error;
      else retryNext.add(toCommit[j]!.cid);
    }
    await this.config.hooks?.afterCommit?.();

    // ---- 4. Apply. TLA+: PushA / PushB ----
    await renew();
    const outcomes: Record<Side, Map<string, UpsertOutcome>> = { a: new Map(), b: new Map() };
    await Promise.all(
      SIDES.map(async (s) => {
        const todo = live.filter((c) => c.push[s] !== undefined);
        const side = this.side[s];
        const results = await this.chunked(s, todo, (chunk) =>
          side.upsertMany(
            et,
            chunk.map((c): UpsertItem => {
              const p = c.push[s]!;
              return {
                canonicalId: c.cid,
                payload: payloadFor(side, c.views[s].canonical, p.value),
                expectVersion: p.expectVersion,
                idempotencyKey: p.idempotencyKey,
              };
            }),
          ),
        );
        for (const [j, r] of results.entries()) if (r.ok) outcomes[s].set(todo[j]!.cid, r.value);
      }),
    );

    // ---- 5. Confirm. TLA+: Confirm ----
    const confirms: CasEntry[] = [];
    let synced = 0;
    for (const c of live) {
      const done = c.next.clone();
      let ok = true;
      let any = false;
      for (const s of SIDES) {
        const p = c.push[s];
        if (p === undefined) continue;
        const out = outcomes[s].get(c.cid);
        if (out === undefined) {
          ok = false;
          continue;
        }
        any = true;
        const saved =
          out.confirmed !== undefined ? out.confirmed : normalize(this.side[s], p.value);
        const keep = (q: Pending) =>
          !Buffer.from(q.idempotencyKey).equals(Buffer.from(p.idempotencyKey));
        if (s === "a") {
          done.baseA = saved;
          done.holdsAgreedA = true;
          done.pendingA = done.pendingA.filter(keep);
        } else {
          done.baseB = saved;
          done.holdsAgreedB = true;
          done.pendingB = done.pendingB.filter(keep);
        }
      }
      if (ok) synced += c.idle ? 0 : 1;
      else failed.add(c.cid);
      if (any) {
        done.seq += 1;
        confirms.push({ key: c.key, expectedSeq: c.next.seq, state: done });
      }
    }
    await renew();
    // A lost CAS here means another writer moved first; the next run's echo
    // check confirms the write through its idempotency key.
    for (const r of await store.compareAndPutMany(confirms, fence())) {
      if (!r.ok && r.error instanceof LeaseLost) throw r.error;
    }

    // ---- Deletes. Propagate deletes first and tombstones
    // after, so a failed delete is found again by the next run. ----
    const policy = this.config.deletePolicy ?? "Escalate";
    const tombstones: LinkEntry[] = [];
    const tombstone = (i: number) => {
      const l = links[i];
      tombstones.push({
        key: keys[i]!,
        expectedSeq: l?.seq,
        link: { aId: l?.aId, bId: l?.bId, status: "Deleted", seq: (l?.seq ?? 0) + 1 },
      });
    };
    if (policy === "Propagate") {
      for (const s of SIDES) {
        const todo = deletes.filter((d) => d.side === s);
        if (todo.length === 0) continue;
        const side = this.side[s];
        const del = side.deleteMany?.bind(side);
        const results = del
          ? await this.chunked(s, todo, (chunk) =>
              del(
                et,
                chunk.map((d) => d.survivor.extRef),
              ),
            )
          : todo.map(
              (): ItemResult<void> => ({
                ok: false,
                error: SyncError.unsupported(`${side.systemType()} cannot delete`),
              }),
            );
        for (const [j, r] of results.entries()) {
          if (r.ok) {
            tombstone(todo[j]!.i);
            synced += 1;
          } else failed.add(ids[todo[j]!.i]!);
        }
      }
    } else {
      for (const d of deletes) {
        tombstone(d.i);
        if (policy === "Escalate") escalated += 1;
        else noop += 1;
      }
    }

    // ---- Creates, parents before children ----
    const created = await this.runCreates(
      store,
      et,
      creates.filter((c) => !lost.has(c.cid)),
      links,
    );
    synced += created.synced;
    for (const cid of created.failed) failed.add(cid);
    await renew();
    for (const r of await store.compareAndPutLinks([...tombstones, ...created.links], fence())) {
      if (!r.ok && r.error instanceof LeaseLost) throw r.error;
    }
    for (const r of await store.compareAndPutMany(created.states, fence())) {
      if (!r.ok && r.error instanceof LeaseLost) throw r.error;
    }

    // ---- 6. Advance cursors, after the decisions are committed. Records
    // still pending are retried next run even if neither side changes. ----
    if (cursors !== undefined) {
      for (const cid of failed) retryNext.add(cid);
      const checkpoint: Checkpoint = { a: cursors.a, b: cursors.b, retry: [...retryNext] };
      await store.putCheckpoint(checkpointName, checkpoint, fence());
    }

    return { seen: ids.length, noop, synced, escalated, failed: [...failed] };
  }

  /**
   * Create records in waves: each wave holds the creates whose parents are
   * all `Linked`. A create is retried only on `RateLimited` (it was not
   * applied); after a timeout the next run's lookup finds the record if it
   * landed, so no duplicate is made.
   */
  private async runCreates(
    store: BatchStore,
    et: string,
    creates: readonly Create[],
    links: readonly (Link | undefined)[],
  ): Promise<{ synced: number; failed: string[]; links: LinkEntry[]; states: CasEntry[] }> {
    const parentKeys = creates.flatMap((c) => c.parents);
    const status = new Map<string, LinkStatus | undefined>();
    const parentLinks = await store.getLinks(parentKeys);
    for (const [j, k] of parentKeys.entries()) status.set(linkKey(k), parentLinks[j]?.status);
    const out = {
      synced: 0,
      failed: [] as string[],
      links: [] as LinkEntry[],
      states: [] as CasEntry[],
    };
    const nowMs = this.clock.nowMs();
    let waiting = [...creates];
    for (;;) {
      const ready = waiting.filter((c) =>
        c.parents.every((k) => status.get(linkKey(k)) === "Linked"),
      );
      if (ready.length === 0) break;
      waiting = waiting.filter((c) => !ready.includes(c));
      await Promise.all(
        SIDES.map(async (to) => {
          const todo = ready.filter((c) => c.to === to);
          const side = this.side[to];
          const results = await this.chunked(
            to,
            todo,
            (chunk) =>
              side.upsertMany(
                et,
                chunk.map(
                  (c): UpsertItem => ({
                    canonicalId: c.cid,
                    payload: { kind: "Full", value: c.source.canonical },
                    expectVersion: undefined,
                    idempotencyKey: idempotencyKey(
                      c.cid,
                      side.systemType(),
                      "create",
                      undefined,
                      c.source.canonical,
                    ),
                  }),
                ),
              ),
            (e) => e.kind === "RateLimited",
          );
          for (const [j, r] of results.entries()) {
            const c = todo[j]!;
            if (!r.ok) {
              out.failed.push(c.cid);
              continue;
            }
            const key = new AncestorKey(et, c.cid);
            const source = c.source;
            const made = r.value.extRef;
            const saved =
              r.value.confirmed !== undefined
                ? r.value.confirmed
                : normalize(side, source.canonical);
            const state = new SyncState(source.canonical, nowMs);
            if (to === "a") {
              state.baseA = saved;
              state.versionA = made.version;
              state.versionB = source.extRef.version;
            } else {
              state.baseB = saved;
              state.versionA = source.extRef.version;
              state.versionB = made.version;
            }
            state.seq = 1;
            const prev = links[c.i]?.seq ?? 0;
            out.links.push({
              key,
              // The PendingCreate row this run wrote (prev + 1), or the one a
              // previous run left (prev).
              expectedSeq: links[c.i]?.status === pendingCreate(to) ? prev : prev + 1,
              link: {
                aId: to === "a" ? made.externalId : source.extRef.externalId,
                bId: to === "b" ? made.externalId : source.extRef.externalId,
                status: "Linked",
                seq: (links[c.i]?.status === pendingCreate(to) ? prev : prev + 1) + 1,
              },
            });
            out.states.push({ key, expectedSeq: undefined, state });
            status.set(linkKey(key), "Linked");
            out.synced += 1;
          }
        }),
      );
    }
    for (const c of waiting) out.failed.push(c.cid);
    return out;
  }

  /** Page through a side's changes; returns the resume cursor. */
  private async listAll(
    et: string,
    s: Side,
    from: Cursor | undefined,
    into: Map<string, FetchedRecord>,
    gone: Set<string>,
  ): Promise<Cursor | undefined> {
    const side = this.side[s];
    let cursor = from;
    for (;;) {
      const page = await this.withRetry(s, () =>
        side.listChangedSince(et, cursor, side.maxBatchSize()),
      );
      for (const r of page.items) {
        if (r.canonicalId === undefined) continue;
        if (r.deleted === true) {
          into.delete(r.canonicalId);
          gone.add(r.canonicalId);
        } else {
          gone.delete(r.canonicalId);
          into.set(r.canonicalId, r);
        }
      }
      cursor = page.nextCursor ?? cursor;
      if (!page.hasMore) return cursor;
    }
  }

  /**
   * Read `ids` that are in neither `into` nor `gone` on side `s`; adds the
   * ones the side does not have to `gone`. Returns those that failed.
   */
  private async fetchMissing(
    et: string,
    s: Side,
    ids: readonly string[],
    into: Map<string, FetchedRecord>,
    gone: Set<string>,
  ): Promise<string[]> {
    const side = this.side[s];
    const missing = ids.filter((id) => !into.has(id) && !gone.has(id));
    const refs = await this.chunked(s, missing, (chunk) => side.findManyByCanonicalId(et, chunk));
    const found: Array<{ cid: string; ref: ExternalRef }> = [];
    const failed: string[] = [];
    for (const [j, r] of refs.entries()) {
      if (!r.ok) failed.push(missing[j]!);
      else if (r.value !== undefined) found.push({ cid: missing[j]!, ref: r.value });
      else gone.add(missing[j]!);
    }
    const fetched = await this.chunked(s, found, (chunk) =>
      side.fetchMany(
        et,
        chunk.map((f) => f.ref),
      ),
    );
    for (const [j, r] of fetched.entries()) {
      if (r.ok) into.set(found[j]!.cid, r.value);
      else failed.push(found[j]!.cid);
    }
    return failed;
  }

  /**
   * Split `inputs` into `maxBatchSize` chunks, run up to `concurrency` at a
   * time, and retry items that failed with a retryable error.
   * Results are positional.
   */
  private async chunked<I, T>(
    s: Side,
    inputs: readonly I[],
    call: (chunk: I[]) => Promise<ItemResult<T>[]>,
    retryOn: (e: SyncError) => boolean = retryable,
  ): Promise<ItemResult<T>[]> {
    const size = this.side[s].maxBatchSize();
    const out: ItemResult<T>[] = new Array(inputs.length);
    const tasks: Array<() => Promise<void>> = [];
    for (let c = 0; c < inputs.length; c += size) {
      tasks.push(async () => {
        let todo = Array.from({ length: Math.min(size, inputs.length - c) }, (_, k) => c + k);
        for (let attempt = 0; todo.length > 0; attempt++) {
          const results = await this.request(s, async () => {
            try {
              return await call(todo.map((k) => inputs[k]!));
            } catch (e) {
              if (!(e instanceof SyncError)) throw e;
              return todo.map((): ItemResult<T> => ({ ok: false, error: e }));
            }
          });
          const again: number[] = [];
          let waitMs = 0;
          for (const [j, r] of results.entries()) {
            out[todo[j]!] = r;
            if (!r.ok && retryOn(r.error) && attempt + 1 < this.retry.attempts) {
              again.push(todo[j]!);
              waitMs = Math.max(waitMs, this.delayMs(attempt, r.error));
            }
          }
          if (again.length > 0) await this.clock.sleep(waitMs);
          todo = again;
        }
      });
    }
    await pool(tasks, this.concurrency);
    return out;
  }

  /** One request, with retries for a thrown retryable error. */
  private async withRetry<T>(s: Side, f: () => Promise<T>): Promise<T> {
    for (let attempt = 0; ; attempt++) {
      try {
        return await this.request(s, f);
      } catch (e) {
        if (!(e instanceof SyncError) || !retryable(e) || attempt + 1 >= this.retry.attempts)
          throw e;
        await this.clock.sleep(this.delayMs(attempt, e));
      }
    }
  }

  /** Rate-limit, count, send. */
  private async request<T>(s: Side, f: () => Promise<T>): Promise<T> {
    await this.limiter?.acquire(this.side[s].systemType(), 1);
    this.calls[s] += 1;
    return f();
  }

  /** Exponential backoff with jitter; at least the vendor's retry-after. */
  private delayMs(attempt: number, e: SyncError): number {
    const backoff = Math.min(this.retry.capMs, this.retry.baseMs * 2 ** attempt);
    const jittered = backoff / 2 + (this.random() * backoff) / 2;
    return Math.max(jittered, e.kind === "RateLimited" ? (e.retryAfterMs ?? 0) : 0);
  }
}

function retryable(e: SyncError): boolean {
  return e.kind === "Transient" || e.kind === "RateLimited";
}

type BatchStore = Required<
  Pick<
    AncestorStore,
    | "getMany"
    | "compareAndPutMany"
    | "acquireLease"
    | "renewLease"
    | "releaseLease"
    | "getCheckpoint"
    | "putCheckpoint"
    | "getLinks"
    | "compareAndPutLinks"
  >
>;

function batchStore(store: AncestorStore): BatchStore {
  const names = [
    "getMany",
    "compareAndPutMany",
    "acquireLease",
    "renewLease",
    "releaseLease",
    "getCheckpoint",
    "putCheckpoint",
    "getLinks",
    "compareAndPutLinks",
  ] as const;
  const out: Record<string, unknown> = {};
  for (const n of names) {
    const f = store[n];
    if (typeof f !== "function") {
      throw new Error(`BatchOrchestrator: the store must implement ${n}`);
    }
    out[n] = f.bind(store);
  }
  return out as BatchStore;
}

/** Run `tasks` with at most `n` in flight. */
async function pool(tasks: ReadonlyArray<() => Promise<void>>, n: number): Promise<void> {
  let next = 0;
  await Promise.all(
    Array.from({ length: Math.min(n, tasks.length) }, async () => {
      while (next < tasks.length) await tasks[next++]!();
    }),
  );
}
