/**
 * The batch orchestrator (plan § 3): collect → decide → apply → confirm
 * over many records, with the same per-record rules as `Orchestrator`.
 *
 * A run holds the lease for its entity type (plan § 3.4) and fences every
 * store write with it (spec/tla/BatchLease.tla). Every decision is committed
 * before either vendor is written; a write that fails afterwards stays
 * pending and the next run confirms or retries it (spec/tla/SyncCycle.tla).
 *
 * Not in this version (PR 13): creating records missing on one side,
 * links, `depends_on` and deletes. A record missing on a side is reported
 * as failed. Unresolved conflicts block the record (`BlockEntity`) and are
 * counted in `escalated`; they are not written to an escalation queue.
 */

import { SyncError } from "../domain/error.js";
import type { JsonValue } from "../domain/types.js";
import { type DecideBatchItem, kernelDecideBatch } from "../kernel.js";
import {
  AncestorKey,
  type AncestorStore,
  type CasEntry,
  type Checkpoint,
  type Fence,
  LeaseLost,
  type Pending,
  SyncState,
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
import { echoCheck, newPending, normalize, payloadFor, same, sameContent } from "./orchestrator.js";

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
  /** Default: 3 attempts, base 500 ms, cap 30 s (plan § 3.2). */
  readonly retry?: RetryPolicy;
  /** Chunks in flight per side. Default 4. */
  readonly concurrency?: number;
  /** Default 60 s. */
  readonly leaseTtlMs?: number;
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
}

const SIDES: readonly Side[] = ["a", "b"];
const DECIDE_CHUNK = 1000;

export class BatchOrchestrator {
  private readonly side: Record<Side, BatchSystemPort>;
  private readonly clock: BatchClock;
  private readonly random: () => number;
  private readonly limiter: RateLimiter | undefined;
  private readonly retry: RetryPolicy;
  private readonly concurrency: number;
  private readonly ttlMs: number;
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

    // ---- 1. Collect (plan § 3.1) ----
    const views: Record<Side, Map<string, FetchedRecord>> = { a: new Map(), b: new Map() };
    let ids: string[];
    let cursors: Record<Side, Cursor | undefined> | undefined;
    if (input.kind === "ChangedSince") {
      const checkpoint = await store.getCheckpoint(checkpointName);
      cursors = {
        a: await this.listAll(et, "a", checkpoint?.a, views.a),
        b: await this.listAll(et, "b", checkpoint?.b, views.b),
      };
      ids = [...new Set([...views.a.keys(), ...views.b.keys(), ...(checkpoint?.retry ?? [])])];
    } else {
      ids = [...new Set(input.ids)];
    }
    // TLA+: ReadA / ReadB, for records the listing did not return.
    for (const s of SIDES) {
      for (const cid of await this.fetchMissing(et, s, ids, views[s])) failed.add(cid);
    }
    await renew();
    // TLA+: ReadState. Read after the listing, because the listing decides
    // which states to read. SyncCycle_StateLast shows this is unsafe if
    // another cycle commits in between; here the lease rules that out: only
    // the lease holder commits states of this entity type (BatchLease), so
    // do not run `Orchestrator` cycles on the same entity type meanwhile.
    const keys = ids.map((cid) => new AncestorKey(et, cid));
    const stored = await store.getMany(keys);

    // TLA+: EchoCheck (plan § 1.2 step 2)
    const nowMs = this.clock.nowMs();
    const work: Array<{ i: number; state: SyncState; v: Record<Side, FetchedRecord> }> = [];
    for (const [i, cid] of ids.entries()) {
      const va = views.a.get(cid);
      const vb = views.b.get(cid);
      if (va === undefined || vb === undefined) {
        // Missing on a side: create and link come with plan § 3.3.
        failed.add(cid);
        continue;
      }
      const state = stored[i]?.clone() ?? new SyncState(va.canonical, nowMs);
      for (const s of SIDES) {
        const side = this.side[s];
        const v = s === "a" ? va : vb;
        const echoed = await echoCheck(
          {
            wasApplied: (e, c, k) => this.request(s, () => side.wasApplied?.(e, c, k) ?? Promise.resolve(undefined)),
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
          ({ base: state.baseA, holdsAgreed: state.holdsAgreedA, pending: state.pendingA } = echoed);
        } else {
          ({ base: state.baseB, holdsAgreed: state.holdsAgreedB, pending: state.pendingB } = echoed);
        }
      }
      work.push({ i, state, v: { a: va, b: vb } });
    }

    // ---- 3. Decide (plan § 4: one kernel call per 1,000 records) ----
    let noop = 0;
    let escalated = 0;
    const committed: Committed[] = [];
    const ctx = { system_a: this.side.a.systemType(), system_b: this.side.b.systemType() };
    for (let c = 0; c < work.length; c += DECIDE_CHUNK) {
      const chunk = work.slice(c, c + DECIDE_CHUNK);
      const items: DecideBatchItem[] = chunk.map(({ i, state, v }) => ({
        canonical_id: ids[i]!,
        agreed: state.agreed,
        base_a: state.baseA,
        a: v.a.canonical,
        base_b: state.baseB,
        b: v.b.canonical,
      }));
      const outs = kernelDecideBatch(items, this.config.policies, ctx);
      for (const [j, { i, state, v }] of chunk.entries()) {
        const cid = ids[i]!;
        const out = outs[j]!;
        if (out.error !== undefined) {
          failed.add(cid);
          continue;
        }
        if (out.agreed_new === undefined) {
          escalated += 1;
          continue;
        }
        const merged = out.agreed_new;
        // TLA+: CommitDecision. Same rule as Orchestrator.runCycleAt.
        const holds = (view: JsonValue, base: JsonValue, held: boolean) =>
          same(view, merged) || (same(merged, state.agreed) && same(view, base) && held);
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
        const unchanged =
          old !== undefined
            ? sameContent(old, next)
            : (out.changelog?.changes.length ?? 0) === 0 && next.isSettled();
        if (unchanged) {
          noop += 1;
          continue;
        }
        next.seq = (old?.seq ?? 0) + 1;
        next.updatedAtMs = nowMs;
        committed.push({ cid, key: keys[i]!, expectedSeq: old?.seq, next, views: v, push });
      }
    }

    // Compare-and-swap on seq, fenced by the lease. A record that loses the
    // CAS is dropped from this run and retried by the next.
    await renew();
    const results = await store.compareAndPutMany(
      committed.map((c): CasEntry => ({ key: c.key, expectedSeq: c.expectedSeq, state: c.next })),
      fence(),
    );
    const live: Committed[] = [];
    for (const [j, r] of results.entries()) {
      if (r.ok) live.push(committed[j]!);
      else if (r.error instanceof LeaseLost) throw r.error;
      else retryNext.add(committed[j]!.cid);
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
        const saved = out.confirmed !== undefined ? out.confirmed : normalize(this.side[s], p.value);
        const keep = (q: Pending) => !Buffer.from(q.idempotencyKey).equals(Buffer.from(p.idempotencyKey));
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
      if (ok) synced += 1;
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

    // ---- 6. Advance cursors, after the decisions are committed. Records
    // still pending are retried next run even if neither side changes. ----
    if (cursors !== undefined) {
      for (const cid of failed) retryNext.add(cid);
      const checkpoint: Checkpoint = { a: cursors.a, b: cursors.b, retry: [...retryNext] };
      await store.putCheckpoint(checkpointName, checkpoint, fence());
    }

    return { seen: ids.length, noop, synced, escalated, failed: [...failed] };
  }

  /** Page through a side's changes; returns the resume cursor. */
  private async listAll(
    et: string,
    s: Side,
    from: Cursor | undefined,
    into: Map<string, FetchedRecord>,
  ): Promise<Cursor | undefined> {
    const side = this.side[s];
    let cursor = from;
    for (;;) {
      const page = await this.withRetry(s, () => side.listChangedSince(et, cursor, side.maxBatchSize()));
      for (const r of page.items) if (r.canonicalId !== undefined) into.set(r.canonicalId, r);
      cursor = page.nextCursor ?? cursor;
      if (!page.hasMore) return cursor;
    }
  }

  /** Read `ids` missing from `into` on side `s`; returns those that failed. */
  private async fetchMissing(
    et: string,
    s: Side,
    ids: readonly string[],
    into: Map<string, FetchedRecord>,
  ): Promise<string[]> {
    const side = this.side[s];
    const missing = ids.filter((id) => !into.has(id));
    const refs = await this.chunked(s, missing, (chunk) => side.findManyByCanonicalId(et, chunk));
    const found: Array<{ cid: string; ref: ExternalRef }> = [];
    const failed: string[] = [];
    for (const [j, r] of refs.entries()) {
      if (!r.ok) failed.push(missing[j]!);
      else if (r.value !== undefined) found.push({ cid: missing[j]!, ref: r.value });
    }
    const fetched = await this.chunked(s, found, (chunk) => side.fetchMany(et, chunk.map((f) => f.ref)));
    for (const [j, r] of fetched.entries()) {
      if (r.ok) into.set(found[j]!.cid, r.value);
      else failed.push(found[j]!.cid);
    }
    return failed;
  }

  /**
   * Split `inputs` into `maxBatchSize` chunks, run up to `concurrency` at a
   * time, and retry items that failed with a retryable error (plan § 3.2).
   * Results are positional.
   */
  private async chunked<I, T>(
    s: Side,
    inputs: readonly I[],
    call: (chunk: I[]) => Promise<ItemResult<T>[]>,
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
            if (!r.ok && retryable(r.error) && attempt + 1 < this.retry.attempts) {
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
        if (!(e instanceof SyncError) || !retryable(e) || attempt + 1 >= this.retry.attempts) throw e;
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
  >
>;

function batchStore(store: AncestorStore): BatchStore {
  const { getMany, compareAndPutMany, acquireLease, renewLease, releaseLease, getCheckpoint, putCheckpoint } =
    store;
  if (!getMany || !compareAndPutMany || !acquireLease || !renewLease || !releaseLease || !getCheckpoint || !putCheckpoint) {
    throw new Error("BatchOrchestrator: the store must implement the batch, lease and checkpoint methods");
  }
  return {
    getMany: getMany.bind(store),
    compareAndPutMany: compareAndPutMany.bind(store),
    acquireLease: acquireLease.bind(store),
    renewLease: renewLease.bind(store),
    releaseLease: releaseLease.bind(store),
    getCheckpoint: getCheckpoint.bind(store),
    putCheckpoint: putCheckpoint.bind(store),
  };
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
