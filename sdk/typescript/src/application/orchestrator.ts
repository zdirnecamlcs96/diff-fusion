/**
 * The cycle — one pass of read state → read sides → echo check → split diff
 * → resolve → commit decision → push → confirm (plan § 1.2).
 *
 * Each step names the action it implements in `spec/tla/SyncCycle.tla`,
 * where the cycle is model-checked.
 *
 * Guarantees:
 * - A cycle that changes nothing writes nothing.
 * - Unresolved conflicts block both the pushes *and* the state update.
 * - The decision is committed BEFORE pushing, with a pending write per stale
 *   side. A failed push leaves its pending write; the next cycle confirms it
 *   (idempotency key, or best-effort value comparison) or retries it, so no
 *   change is merged twice.
 * - Every push carries a deterministic idempotency key and asserts the
 *   version the orchestrator last observed.
 *
 * Shadow mode: `runShadow` performs the diff and resolution but writes
 * nothing.
 */

import type { JsonValue } from "../domain/types.js";
import { type Changelog, threeWayDiffSplit } from "../domain/diff/threeWay.js";
import { SyncError } from "../domain/error.js";
import { idempotencyKey } from "../domain/idempotency.js";
import { setAtPath } from "../domain/jsonPath.js";
import {
  AncestorKey,
  AncestorStoreConflict,
  AncestorStoreError,
  type AncestorStore,
  jsonEqual,
  type Pending,
  SyncState,
} from "../ports/ancestor.js";
import { EscalationError, EscalationItem, type EscalationQueue } from "../ports/escalation.js";
import type { ExternalRef, SystemPort, UpsertPayload } from "../ports/system.js";
import { kernelCompareJson } from "../kernel.js";
import {
  MergeContext,
  PolicyMap,
  Resolution,
  resolve,
  type UnresolvedConflict,
} from "./policy/index.js";
import { InvariantSet } from "./policy/invariants.js";
import { OwnedBy } from "./policy/ownedBy.js";

/** Terminal result of one cycle. */
export type CycleOutcome =
  | { kind: "NoOp" }
  | { kind: "Synced"; pushedTo: string[] }
  | { kind: "Escalated"; conflicts: UnresolvedConflict[] };

/** Output of shadow mode — what the cycle *would* have done. */
export interface ShadowReport {
  changelog: Changelog;
  resolution: Resolution;
  /** Canonical value the cycle would have written, or `undefined` if escalated. */
  wouldWrite: JsonValue | undefined;
}

interface SideViews {
  viewA: JsonValue;
  viewB: JsonValue;
  freshRefA: ExternalRef;
  freshRefB: ExternalRef;
}

type Decision =
  | { kind: "Merged"; value: JsonValue }
  | { kind: "Escalated"; conflicts: UnresolvedConflict[] };

/**
 * Holds the two sides, the ancestor store, the policy map, and the
 * escalation queue. A single `Orchestrator` runs many cycles over time.
 */
export class Orchestrator {
  readonly sideA: SystemPort;
  readonly sideB: SystemPort;
  readonly ancestor: AncestorStore;
  readonly policies: PolicyMap;
  readonly escalation: EscalationQueue;
  /** Tier-2 post-merge invariants. Default empty; attach via `withInvariants`. */
  invariants: InvariantSet;

  constructor(
    sideA: SystemPort,
    sideB: SystemPort,
    ancestor: AncestorStore,
    policies: PolicyMap,
    escalation: EscalationQueue,
  ) {
    this.sideA = sideA;
    this.sideB = sideB;
    this.ancestor = ancestor;
    this.policies = policies;
    this.escalation = escalation;
    this.invariants = new InvariantSet();
  }

  /**
   * Attach a set of Tier-2 invariants. They run after Tier-1 resolution
   * produces a candidate merged value: a `Reject` blocks the cycle and
   * escalates; a `Transform` rewrites the value before push.
   */
  withInvariants(invariants: InvariantSet): this {
    this.invariants = invariants;
    return this;
  }

  /**
   * One-way orchestrator: `sideA` is the source of truth, `sideB` mirrors
   * it. Target-side edits revert on the next cycle (Synology's
   * "download only" semantics, expressed as an `OwnedBy` default).
   */
  static oneWay(
    sideA: SystemPort,
    sideB: SystemPort,
    ancestor: AncestorStore,
    escalation: EscalationQueue,
  ): Orchestrator {
    const policies = new PolicyMap().withDefault(new OwnedBy(sideA.systemType()));
    return new Orchestrator(sideA, sideB, ancestor, policies, escalation);
  }

  /**
   * Execute one full cycle. `nowMs` is the wall-clock timestamp stamped
   * onto the sync state; tests pass a fixed value.
   */
  async runCycleAt(entityType: string, canonicalId: string, nowMs: number): Promise<CycleOutcome> {
    const key = new AncestorKey(entityType, canonicalId);

    // TLA+: ReadState. The state is read BEFORE either side; reading it
    // last lets a concurrent commit slip in (spec: SyncCycle_StateLast).
    const stored = await this.getState(key);

    // TLA+: ReadA / ReadB
    const views = await this.readSides(entityType, canonicalId);

    // Bootstrap: no state yet means A's current view is the baseline, so
    // the first cycle propagates A -> B.
    const state = stored?.clone() ?? new SyncState(views.viewA, nowMs);

    // TLA+: EchoCheck (plan § 1.2 step 2)
    await this.echoChecks(entityType, canonicalId, views, state);

    // Plan § 1.2 step 3: split diff + resolve.
    const changelog = threeWayDiffSplit(
      state.agreed,
      state.baseA,
      views.viewA,
      state.baseB,
      views.viewB,
    );
    let merged = state.agreed;
    if (changelog.changes.length > 0) {
      const decision = await this.decide(entityType, canonicalId, state.agreed, changelog, nowMs);
      if (decision.kind === "Escalated") {
        return { kind: "Escalated", conflicts: decision.conflicts };
      }
      merged = decision.value;
    }

    // TLA+: CommitDecision (plan § 1.2 step 4). Bases become what we read;
    // every side that does not hold the decision gets a pending write. A
    // side holds it when it equals the decision, or when it is unchanged,
    // the decision is unchanged and it already held `agreed` in its own
    // (possibly reformatted) form (plan § 1.4).
    const holds = (view: JsonValue, base: JsonValue, held: boolean) =>
      same(view, merged) || (same(merged, state.agreed) && same(view, base) && held);
    const holdsA = holds(views.viewA, state.baseA, state.holdsAgreedA);
    const holdsB = holds(views.viewB, state.baseB, state.holdsAgreedB);
    const next = state.clone();
    next.holdsAgreedA = holdsA;
    next.holdsAgreedB = holdsB;
    next.agreed = merged;
    next.baseA = views.viewA;
    next.baseB = views.viewB;
    next.versionA = views.freshRefA.version;
    next.versionB = views.freshRefB.version;
    const pushA = holdsA ? undefined : newPending(this.sideA, canonicalId, merged, views.freshRefA);
    const pushB = holdsB ? undefined : newPending(this.sideB, canonicalId, merged, views.freshRefB);
    if (pushA !== undefined) next.pendingA.push(pushA);
    if (pushB !== undefined) next.pendingB.push(pushB);

    const unchanged =
      stored !== undefined
        ? sameContent(stored, next)
        : // Nothing stored and nothing to do: keep the old "no writes" rule.
          changelog.changes.length === 0 && next.isSettled();
    if (unchanged) return { kind: "NoOp" };
    next.seq = (stored?.seq ?? 0) + 1;
    next.updatedAtMs = nowMs;
    // Compare-and-swap (plan § 1.3): if another cycle committed since
    // ReadState, this one lost; it pushes nothing and reports StaleWrite.
    await this.putState(key, stored?.seq, next);

    // TLA+: PushA / PushB (plan § 1.2 step 5). Both sides are attempted; a
    // failed side keeps its pending write for the next cycle.
    const pushedTo: string[] = [];
    const confirmed: Array<{ side: "a" | "b"; pending: Pending; saved: JsonValue }> = [];
    let firstErr: unknown;
    for (const [side, port, pending, view] of [
      ["a", this.sideA, pushA, views.viewA],
      ["b", this.sideB, pushB, views.viewB],
    ] as const) {
      if (pending === undefined) continue;
      try {
        const out = await port.upsert(
          entityType,
          canonicalId,
          payloadFor(port, view, pending.value),
          pending.expectVersion,
          pending.idempotencyKey,
        );
        pushedTo.push(port.systemType());
        // The value the side saved: confirmed, else normalize(sent) (plan § 1.4).
        const saved = out.confirmed !== undefined ? out.confirmed : normalize(port, pending.value);
        confirmed.push({ side, pending, saved });
      } catch (e) {
        firstErr ??= e;
      }
    }

    // TLA+: Confirm (plan § 1.2 step 6): base_x = the value the side saved
    // (plan § 1.4), clear pending_x, compare-and-swap on our own commit. Skipped if another
    // cycle wrote meanwhile; the next cycle's echo check then confirms via
    // the idempotency key.
    if (confirmed.length > 0) {
      const done = next.clone();
      for (const { side, pending, saved } of confirmed) {
        const keep = (p: Pending) =>
          !Buffer.from(p.idempotencyKey).equals(Buffer.from(pending.idempotencyKey));
        if (side === "a") {
          done.baseA = saved;
          done.holdsAgreedA = true;
          done.pendingA = done.pendingA.filter(keep);
        } else {
          done.baseB = saved;
          done.holdsAgreedB = true;
          done.pendingB = done.pendingB.filter(keep);
        }
      }
      done.seq += 1;
      try {
        await this.putState(key, next.seq, done);
      } catch (e) {
        if (!(e instanceof SyncError && e.kind === "StaleWrite")) throw e;
      }
    }

    if (firstErr !== undefined) throw firstErr;
    return { kind: "Synced", pushedTo };
  }

  /** Shadow mode — reports what a cycle would do without writing anywhere. */
  async runShadow(entityType: string, canonicalId: string): Promise<ShadowReport> {
    const stored = await this.getState(new AncestorKey(entityType, canonicalId));
    const views = await this.readSides(entityType, canonicalId);
    const state = stored?.clone() ?? new SyncState(views.viewA, 0);
    await this.echoChecks(entityType, canonicalId, views, state);
    const changelog = threeWayDiffSplit(
      state.agreed,
      state.baseA,
      views.viewA,
      state.baseB,
      views.viewB,
    );

    if (changelog.changes.length === 0) {
      return {
        changelog,
        resolution: new Resolution(),
        wouldWrite: undefined,
      };
    }

    const ctx = new MergeContext(this.sideA.systemType(), this.sideB.systemType());
    const resolution = resolve(changelog, this.policies, ctx);

    const wouldWrite = resolution.isClean() ? applyResolution(state.agreed, resolution) : undefined;

    return {
      changelog,
      resolution,
      wouldWrite,
    };
  }

  /**
   * Resolve a non-empty changelog against `agreed`, apply Tier-2
   * invariants, and escalate on any conflict.
   */
  private async decide(
    entityType: string,
    canonicalId: string,
    agreed: JsonValue,
    changelog: Changelog,
    nowMs: number,
  ): Promise<Decision> {
    const ctx = new MergeContext(this.sideA.systemType(), this.sideB.systemType());
    const resolution = resolve(changelog, this.policies, ctx);

    if (!resolution.isClean()) {
      await this.enqueueEscalation(entityType, canonicalId, resolution.conflicts, nowMs);
      return { kind: "Escalated", conflicts: resolution.conflicts };
    }

    const candidate = applyResolution(agreed, resolution);

    // Tier-2: post-merge invariants. A Transform rewrites the value; a
    // Reject blocks the cycle — the Tier-1 result was structurally valid
    // but violated a rule about entity state.
    const outcome = this.invariants.apply(agreed, candidate);
    switch (outcome.kind) {
      case "Pass":
        return { kind: "Merged", value: candidate };
      case "Transform":
        return { kind: "Merged", value: outcome.value };
      case "Reject": {
        const conflicts: UnresolvedConflict[] = [
          invariantConflict(outcome.reason, agreed, candidate),
        ];
        await this.enqueueEscalation(entityType, canonicalId, conflicts, nowMs);
        return { kind: "Escalated", conflicts };
      }
      default: {
        const _exhaustive: never = outcome;
        throw new Error(`unreachable InvariantOutcome: ${JSON.stringify(_exhaustive)}`);
      }
    }
  }

  private async echoChecks(
    entityType: string,
    canonicalId: string,
    views: SideViews,
    state: SyncState,
  ): Promise<void> {
    const a = await echoCheck(
      this.sideA,
      entityType,
      canonicalId,
      views.viewA,
      views.freshRefA,
      state.agreed,
      { base: state.baseA, holdsAgreed: state.holdsAgreedA, pending: state.pendingA },
    );
    state.baseA = a.base;
    state.holdsAgreedA = a.holdsAgreed;
    state.pendingA = a.pending;
    const b = await echoCheck(
      this.sideB,
      entityType,
      canonicalId,
      views.viewB,
      views.freshRefB,
      state.agreed,
      { base: state.baseB, holdsAgreed: state.holdsAgreedB, pending: state.pendingB },
    );
    state.baseB = b.base;
    state.holdsAgreedB = b.holdsAgreed;
    state.pendingB = b.pending;
  }

  private async getState(key: AncestorKey): Promise<SyncState | undefined> {
    try {
      return await this.ancestor.get(key);
    } catch (e) {
      throw storeError(e);
    }
  }

  private async putState(
    key: AncestorKey,
    expectedSeq: number | undefined,
    state: SyncState,
  ): Promise<void> {
    try {
      await this.ancestor.compareAndPut(key, expectedSeq, state);
    } catch (e) {
      throw storeError(e);
    }
  }

  private async enqueueEscalation(
    entityType: string,
    canonicalId: string,
    conflicts: UnresolvedConflict[],
    nowMs: number,
  ): Promise<void> {
    try {
      await this.escalation.push(new EscalationItem(entityType, canonicalId, conflicts, nowMs));
    } catch (e) {
      if (e instanceof EscalationError) {
        throw SyncError.transient(e.message);
      }
      throw SyncError.transient(describeError(e));
    }
  }

  private async readSides(entityType: string, canonicalId: string): Promise<SideViews> {
    const refA = await this.sideA.findByCanonicalId(entityType, canonicalId);
    if (refA === undefined) {
      throw SyncError.transient(`entity ${canonicalId} not found on ${this.sideA.systemType()}`);
    }
    const refB = await this.sideB.findByCanonicalId(entityType, canonicalId);
    if (refB === undefined) {
      throw SyncError.transient(`entity ${canonicalId} not found on ${this.sideB.systemType()}`);
    }

    const fetchedA = await this.sideA.fetch(entityType, refA);
    const fetchedB = await this.sideB.fetch(entityType, refB);
    return {
      viewA: fetchedA.canonical,
      viewB: fetchedB.canonical,
      freshRefA: fetchedA.ref,
      freshRefB: fetchedB.ref,
    };
  }
}

/**
 * The write a side needs: the full merged value (field-level patches come
 * with plan § 1.6), asserting the version just read.
 */
function newPending(
  side: SystemPort,
  canonicalId: string,
  merged: JsonValue,
  fresh: ExternalRef,
): Pending {
  return {
    value: merged,
    idempotencyKey: idempotencyKey(canonicalId, side.systemType(), "upsert", fresh.version, merged),
    expectVersion: fresh.version,
  };
}

/**
 * Plan § 1.2 step 2, as model-checked in `spec/tla/SyncCycle.tla`.
 *
 * For each pending write to this side:
 * - the side reports the key applied (or, when it cannot tell, the side now
 *   equals the pushed value as the side would save it): the write landed,
 *   so the base moves to that saved value;
 * - it did not land and the side's version still equals the version the
 *   write asserted: it may still land, keep it;
 * - otherwise it can never land: drop it.
 */
async function echoCheck(
  side: SystemPort,
  entityType: string,
  canonicalId: string,
  view: JsonValue,
  fresh: ExternalRef,
  agreed: JsonValue,
  sideState: { base: JsonValue; holdsAgreed: boolean; pending: Pending[] },
): Promise<{ base: JsonValue; holdsAgreed: boolean; pending: Pending[] }> {
  let { base, holdsAgreed } = sideState;
  const kept: Pending[] = [];
  for (const p of sideState.pending) {
    const saved = normalize(side, p.value);
    const applied = await side.wasApplied?.(entityType, canonicalId, p.idempotencyKey);
    // `undefined`: the side cannot tell — best effort (see SystemPort.wasApplied).
    const landed = applied ?? same(view, saved);
    if (landed) {
      holdsAgreed = same(p.value, agreed);
      base = saved;
    } else if (fresh.version !== undefined && fresh.version === p.expectVersion) {
      kept.push(p);
    }
  }
  return { base, holdsAgreed, pending: kept };
}

/**
 * Equality as the diff sees it (kernel `compare_json`), so a side the diff
 * considers unchanged is not pushed again. Mirrors Rust `same`.
 */
function same(x: JsonValue, y: JsonValue): boolean {
  return kernelCompareJson(x, y).length === 0;
}

/**
 * What to send a side (plan § 1.6): only the paths where it (as read) differs
 * from the decision, unless it wants whole documents or differs at the root.
 */
function payloadFor(side: SystemPort, view: JsonValue, value: JsonValue): UpsertPayload {
  const changes = kernelCompareJson(view, value).map(
    ([path, [, next]]) => [path, next] as [string, JsonValue],
  );
  if (side.wantsFullDocument?.() === true || changes.some(([path]) => path === "")) {
    return { kind: "Full", value };
  }
  return { kind: "Patch", changes };
}

/** The value `side` would save for `value` (plan § 1.4); identity by default. */
function normalize(side: SystemPort, value: JsonValue): JsonValue {
  return side.normalize?.(value) ?? value;
}

/** "This cycle changes nothing": same decision, bases and pending writes. */
function sameContent(old: SyncState, next: SyncState): boolean {
  const pendingEq = (x: Pending[], y: Pending[]) =>
    x.length === y.length &&
    x.every(
      (p, i) =>
        jsonEqual(p.value, y[i]!.value) &&
        p.expectVersion === y[i]!.expectVersion &&
        Buffer.from(p.idempotencyKey).equals(Buffer.from(y[i]!.idempotencyKey)),
    );
  return (
    jsonEqual(old.agreed, next.agreed) &&
    jsonEqual(old.baseA, next.baseA) &&
    jsonEqual(old.baseB, next.baseB) &&
    pendingEq(old.pendingA, next.pendingA) &&
    pendingEq(old.pendingB, next.pendingB) &&
    old.holdsAgreedA === next.holdsAgreedA &&
    old.holdsAgreedB === next.holdsAgreedB
  );
}

/**
 * A lost compare-and-swap means another actor moved first: StaleWrite
 * (restart the cycle). Anything else is a transient backend failure.
 */
function storeError(e: unknown): SyncError {
  if (e instanceof AncestorStoreConflict) {
    return SyncError.staleWrite({ system: "sync_state", message: e.message });
  }
  if (e instanceof AncestorStoreError) return SyncError.transient(e.message);
  return SyncError.transient(describeError(e));
}

/** Wall-clock helper for tests that don't care about determinism. */
export function nowMs(): number {
  return Date.now();
}

/**
 * Start from the ancestor and overlay every `(path, value)` resolved by the
 * policies. Paths are dotted object keys (matching the three-way diff's
 * output). Intermediate objects are created when missing so resolutions onto
 * previously-unset nested fields work.
 */
export function applyResolution(base: JsonValue, resolution: Resolution): JsonValue {
  const out = deepClone(base);
  for (const [path, value] of resolution.resolved) {
    setAtPath(out, path, value);
  }
  return out;
}

/** Build the synthetic conflict that represents a Tier-2 invariant rejection. */
function invariantConflict(
  reason: string,
  ancestorView: JsonValue,
  candidate: JsonValue,
): UnresolvedConflict {
  return {
    path: "",
    reason,
    class: "InvariantViolation",
    change: {
      path: "",
      oldValue: ancestorView,
      newFromA: candidate,
      newFromB: undefined,
      source: "both",
    },
  };
}

function deepClone<T extends JsonValue>(v: T): T {
  // structuredClone is available in Node >=17. tsconfig targets ES2022 + Node
  // >=20 per package.json engines.
  return structuredClone(v);
}

function describeError(e: unknown): string {
  if (e instanceof Error) return e.message;
  return String(e);
}
