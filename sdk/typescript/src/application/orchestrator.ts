/**
 * The cycle — one pass of read state → read sides → echo check → split diff
 * → resolve → commit decision → push → confirm.
 *
 * Each step names the action it implements in `spec/tla/SyncCycle.tla`,
 * where the cycle is model-checked.
 *
 * Guarantees:
 * - A cycle that changes nothing writes to no system, and stores no state
 *   except on a first sync.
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

import { type Changelog, threeWayDiffSplit } from "../domain/diff/threeWay.js";
import { SyncError } from "../domain/error.js";
import { idempotencyKey } from "../domain/idempotency.js";
import { getAtPath, setAtPath } from "../domain/jsonPath.js";
import type { JsonValue } from "../domain/types.js";
import { kernelCompareJson } from "../kernel.js";
import {
  AncestorKey,
  type AncestorStore,
  AncestorStoreConflict,
  AncestorStoreError,
  type Pending,
  SyncState,
  jsonEqual,
} from "../ports/ancestor.js";
import {
  EscalationError,
  EscalationItem,
  type EscalationKey,
  type EscalationQueue,
} from "../ports/escalation.js";
import type { ConditionalWrites, ExternalRef, SystemPort, UpsertPayload } from "../ports/system.js";
import {
  MergeContext,
  PolicyMap,
  Resolution,
  type UnresolvedConflict,
  resolve,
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

/**
 * `blocked`: conflicted paths left at `agreed` (BlockField).
 * `chosen`: paths set from a reviewer's choice.
 */
type Decision =
  | { kind: "Merged"; value: JsonValue; blocked: string[]; chosen: string[] }
  | { kind: "Escalated"; conflicts: UnresolvedConflict[] };

/** Construction options. */
export interface OrchestratorOptions {
  /**
   * Allow shared (non-`OwnedBy`) fields on a side without `"Strong"`
   * conditional writes. Such fields are then best effort: a concurrent write
   * on that side can be lost.
   */
  readonly allowBestEffortSharedFields?: boolean | undefined;
}

/**
 * A shared field targets a side without strong conditional writes, and
 * `allowBestEffortSharedFields` is not set. Mirrors Rust `CapabilityError`.
 */
export class CapabilityError extends Error {
  override readonly name = "CapabilityError";

  constructor(
    readonly path: string,
    readonly policy: string,
    readonly system: string,
    readonly strength: ConditionalWrites,
  ) {
    super(
      [
        `field '${path}' uses policy '${policy}', which writes to both sides, but system`,
        `'${system}' declares ${strength} conditional writes; a concurrent write there can`,
        "be lost. Use a Strong adapter, make the field OwnedBy, or set",
        "allowBestEffortSharedFields",
      ].join(" "),
    );
  }
}

/** Refuse the first shared field when a side is not Strong. */
function checkCapabilities(policies: PolicyMap, sides: readonly SystemPort[]): void {
  const first = policies.sharedFields()[0];
  if (first === undefined) return;
  for (const side of sides) {
    const strength = side.capabilities?.().conditionalWrites ?? "None";
    if (strength !== "Strong") {
      throw new CapabilityError(first[0], first[1], side.systemType(), strength);
    }
  }
}

/**
 * What a cycle does with a conflict it cannot resolve.
 * - `BlockEntity` (default): nothing is committed or pushed for the entity
 *   until the conflict is resolved.
 * - `BlockField`: clean paths sync. A conflicted path keeps `agreed`, and
 *   each side keeps its own value there. On a first sync, a conflict at or
 *   above the path of a `firstSyncAware` policy blocks the entity instead.
 */
export type ConflictMode = "BlockEntity" | "BlockField";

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
  /** Default `BlockEntity`; set via `withConflictMode`. */
  conflictMode: ConflictMode = "BlockEntity";

  constructor(
    sideA: SystemPort,
    sideB: SystemPort,
    ancestor: AncestorStore,
    policies: PolicyMap,
    escalation: EscalationQueue,
    options: OrchestratorOptions = {},
  ) {
    // Throws CapabilityError unless every shared field can be
    // written safely, or the caller opts into best effort.
    if (options.allowBestEffortSharedFields !== true) {
      checkCapabilities(policies, [sideA, sideB]);
    }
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

  /** Set what a cycle does with an unresolved conflict. */
  withConflictMode(mode: ConflictMode): this {
    this.conflictMode = mode;
    return this;
  }

  /**
   * Record a reviewer's choice for an escalated path. The next cycle for the
   * entity uses `chosen` at that path (in place of its policy), writes it to
   * both sides, and removes the item.
   */
  async resolveEscalation(key: EscalationKey, chosen: JsonValue): Promise<void> {
    await this.escalationCall(() => this.escalation.resolve(key, chosen));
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

    // Bootstrap: no state yet means A's current view is the baseline, so B's
    // differing values merge onto it. A keyed array has no agreed rows on
    // this first sync: each side's rows are additions.
    const firstSync = stored === undefined;
    const state = stored?.clone() ?? new SyncState(views.viewA, nowMs);

    // TLA+: EchoCheck
    await this.echoChecks(entityType, canonicalId, views, state);

    // Split diff + resolve.
    const changelog = threeWayDiffSplit(
      state.agreed,
      state.baseA,
      views.viewA,
      state.baseB,
      views.viewB,
    );
    let merged = state.agreed;
    let blocked: string[] = [];
    let chosen: string[] = [];
    if (changelog.changes.length > 0) {
      const decision = await this.decide(
        entityType,
        canonicalId,
        state.agreed,
        changelog,
        firstSync,
        nowMs,
      );
      if (decision.kind === "Escalated") {
        return { kind: "Escalated", conflicts: decision.conflicts };
      }
      ({ value: merged, blocked, chosen } = decision);
    }
    // BlockField: at a blocked path each side keeps its own value
    // (it is not pushed), and its base keeps the old value there, so the
    // next cycle sees the same conflict again.
    const targetA = keepBlocked(merged, views.viewA, blocked);
    const targetB = keepBlocked(merged, views.viewB, blocked);

    // TLA+: CommitDecision. Bases become what we read;
    // every side that does not hold the decision gets a pending write. A
    // side holds it when it equals the decision, or when it is unchanged,
    // the decision is unchanged and it already held `agreed` in its own
    // (possibly reformatted) form.
    const holds = (view: JsonValue, target: JsonValue, base: JsonValue, held: boolean) =>
      same(view, target) || (jsonEqual(merged, state.agreed) && same(view, base) && held);
    const holdsA = holds(views.viewA, targetA, state.baseA, state.holdsAgreedA);
    const holdsB = holds(views.viewB, targetB, state.baseB, state.holdsAgreedB);
    const next = state.clone();
    next.holdsAgreedA = holdsA;
    next.holdsAgreedB = holdsB;
    next.agreed = merged;
    next.baseA = keepBlocked(views.viewA, state.baseA, blocked);
    next.baseB = keepBlocked(views.viewB, state.baseB, blocked);
    next.versionA = views.freshRefA.version;
    next.versionB = views.freshRefB.version;
    const pushA = holdsA
      ? undefined
      : newPending(this.sideA, canonicalId, targetA, views.freshRefA);
    const pushB = holdsB
      ? undefined
      : newPending(this.sideB, canonicalId, targetB, views.freshRefB);
    if (pushA !== undefined) next.pendingA.push(pushA);
    if (pushB !== undefined) next.pendingB.push(pushB);

    const idle =
      stored !== undefined
        ? sameContent(stored, next)
        : changelog.changes.length === 0 && next.isSettled();
    // A first cycle stores its state even when idle: without one, the next
    // cycle is a first sync again and brings removed rows back.
    if (idle && stored !== undefined) return { kind: "NoOp" };
    next.seq = (stored?.seq ?? 0) + 1;
    next.updatedAtMs = nowMs;
    // Compare-and-swap: if another cycle committed since
    // ReadState, this one lost; it pushes nothing and reports StaleWrite.
    await this.putState(key, stored?.seq, next);
    // The reviewer's choices are now in `agreed`: their items are done.
    for (const path of chosen) {
      await this.escalationCall(() => this.escalation.remove({ entityType, canonicalId, path }));
    }
    if (idle) return { kind: "NoOp" };

    // TLA+: PushA / PushB. Both sides are attempted; a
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
        // The value the side saved: confirmed, else normalize(sent).
        const saved = out.confirmed !== undefined ? out.confirmed : normalize(port, pending.value);
        confirmed.push({ side, pending, saved });
      } catch (e) {
        firstErr ??= e;
      }
    }

    // TLA+: Confirm: base_x = the value the side saved,
    // clear pending_x, compare-and-swap on our own commit. Skipped if another
    // cycle wrote meanwhile; the next cycle's echo check then confirms via
    // the idempotency key.
    if (confirmed.length > 0) {
      const done = next.clone();
      for (const { side, pending, saved } of confirmed) {
        const keep = (p: Pending) =>
          !Buffer.from(p.idempotencyKey).equals(Buffer.from(pending.idempotencyKey));
        if (side === "a") {
          done.baseA = keepBlocked(saved, done.baseA, blocked);
          done.holdsAgreedA = true;
          done.pendingA = done.pendingA.filter(keep);
        } else {
          done.baseB = keepBlocked(saved, done.baseB, blocked);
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
    const firstSync = stored === undefined;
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

    const ctx = new MergeContext(this.sideA.systemType(), this.sideB.systemType(), firstSync);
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
    firstSync: boolean,
    nowMs: number,
  ): Promise<Decision> {
    const ctx = new MergeContext(this.sideA.systemType(), this.sideB.systemType(), firstSync);
    const resolution = resolve(changelog, this.policies, ctx);

    // A reviewer's choice replaces the policy for its path.
    const items = await this.escalationCall(() => this.escalation.openFor(entityType, canonicalId));
    const chosen = items.filter((i) => i.resolution !== undefined);
    for (const item of chosen) {
      const path = item.conflict.path;
      const i = resolution.conflicts.findIndex((c) => c.path === path);
      if (i >= 0) resolution.conflicts.splice(i, 1);
      resolution.resolved.set(path, item.resolution as JsonValue);
    }
    const chosenPaths = chosen.map((i) => i.conflict.path);

    if (!resolution.isClean()) {
      await this.enqueueEscalation(entityType, canonicalId, resolution.conflicts, nowMs);
      // Storing a state would end the first sync with the conflicted rows
      // unmerged.
      const staysFirstSync =
        firstSync && resolution.conflicts.some((c) => this.policies.firstSyncAwareWithin(c.path));
      if (this.conflictMode === "BlockEntity" || staysFirstSync) {
        return { kind: "Escalated", conflicts: resolution.conflicts };
      }
    }
    // BlockField: conflicted paths are not in `resolved`, so they keep `agreed`.
    const blocked = resolution.conflicts.map((c) => c.path);

    const candidate = applyResolution(agreed, resolution);

    // Tier-2: post-merge invariants. A Transform rewrites the value; a
    // Reject blocks the cycle — the Tier-1 result was structurally valid
    // but violated a rule about entity state.
    const outcome = this.invariants.apply(agreed, candidate);
    switch (outcome.kind) {
      case "Pass":
        return { kind: "Merged", value: candidate, blocked, chosen: chosenPaths };
      case "Transform":
        return { kind: "Merged", value: outcome.value, blocked, chosen: chosenPaths };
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
    // One item per path; the same conflict seen again is not added twice.
    for (const conflict of conflicts) {
      await this.escalationCall(() =>
        this.escalation.upsert(new EscalationItem(entityType, canonicalId, conflict, nowMs)),
      );
    }
  }

  /** Run an escalation-queue call; its errors become transient `SyncError`s. */
  private async escalationCall<T>(call: () => Promise<T>): Promise<T> {
    try {
      return await call();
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
 * The write a side needs: the full merged value, asserting the version just read.
 */
export function newPending(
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
 * The echo check, as model-checked in `spec/tla/SyncCycle.tla`.
 *
 * For each pending write to this side:
 * - the side reports the key applied (or, when it cannot tell, the side now
 *   equals the pushed value as the side would save it): the write landed,
 *   so the base moves to that saved value;
 * - it did not land and the side's version still equals the version the
 *   write asserted: it may still land, keep it;
 * - otherwise it can never land: drop it.
 */
export async function echoCheck(
  side: Pick<SystemPort, "wasApplied" | "normalize">,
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
      holdsAgreed = jsonEqual(p.value, agreed);
      base = saved;
    } else if (fresh.version !== undefined && fresh.version === p.expectVersion) {
      kept.push(p);
    }
  }
  return { base, holdsAgreed, pending: kept };
}

/** `into` with the value of `from` at each blocked path. */
function keepBlocked(into: JsonValue, from: JsonValue, blocked: readonly string[]): JsonValue {
  if (blocked.length === 0) return into;
  const out = structuredClone(into);
  for (const path of blocked) setAtPath(out, path, getAtPath(from, path));
  return out;
}

/**
 * The writes that bring `current` to `target`: kernel `compare_json` without
 * missing-against-`null`. A write of `null` cannot tell "remove" from "set to null".
 */
function writeList(current: JsonValue, target: JsonValue): Array<[string, JsonValue]> {
  return kernelCompareJson(current, target)
    .filter(([, [old, next]]) => old !== null || next !== null)
    .map(([path, [, next]]) => [path, next]);
}

/**
 * No write needed (`writeList`), so a side with nothing to write is not
 * pushed again. Mirrors Rust `same`.
 */
export function same(x: JsonValue, y: JsonValue): boolean {
  return writeList(x, y).length === 0;
}

/**
 * What to send a side: only the paths where it (as read) differs
 * from the decision, unless it wants whole documents or differs at the root.
 */
export function payloadFor(side: SystemPort, view: JsonValue, value: JsonValue): UpsertPayload {
  const changes = writeList(view, value);
  if (side.wantsFullDocument?.() === true || changes.some(([path]) => path === "")) {
    return { kind: "Full", value };
  }
  return { kind: "Patch", changes };
}

/** The value `side` would save for `value`; identity by default. */
export function normalize(side: Pick<SystemPort, "normalize">, value: JsonValue): JsonValue {
  return side.normalize?.(value) ?? value;
}

/** "This cycle changes nothing": same decision, bases and pending writes. */
export function sameContent(old: SyncState, next: SyncState): boolean {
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
