---
layout: default
title: TypeScript
parent: SDKs
nav_order: 2
---

# TypeScript

The full library — same layers as Rust (`domain / application / ports / adapters / drivers`) — with the kernel delivered as vendored WASM instead of a hand-written TS port. Full generated API docs: [typedoc](/diff-fusion/api/ts/).

## Install

Not published to npm — install the package attached to the GitHub release:

```bash
npm install https://github.com/zdirnecamlcs96/diff-fusion/releases/download/v0.4.0/diff-fusion-ts-0.4.0.tgz
```

**Requirements:** Node ≥ 20, ESM-only. Your `tsconfig.json` needs `"module": "NodeNext"` (or a bundler equivalent) — the package ships ESM with `.js` import specifiers.

## Kernel is vendored — no Rust toolchain needed

Core semantics (three-way diff, canonical JSON, idempotency keys, built-in policy resolution) are computed by the Rust `diff-fusion` crate, compiled to WASM and vendored at `sdk/typescript/wasm/` (`diff_fusion_bg.wasm`). Consuming the package needs nothing beyond Node — no Rust toolchain, no build step. Only `src/kernel.ts` inside the package touches the wasm module; you never call it directly.

Kernel output is checked against the golden vectors in `spec/vectors/`; the TS test suite asserts byte-exact agreement with Rust, including error strings.

## Root exports

The package root (`sdk/typescript/src/index.ts`) exports:

- **Facades**: `DiffFusion` (with the types `Conflict`, `ConflictReport`, `CompareResult`), `SyncEngine` and `SyncEngineBuilder` (with the types `SyncOutcome`, `FacadeConflict`, `FacadePreview`).
- **Policies**: `Additive`, `Append`, `OwnedBy`, `StateMachine`, `StateTransition`, `SetByKey`, `LastWriteWins`, `InvariantSet`, `PolicyMap`, `MergeContext`, `Resolution`, `resolve`, and the policy document functions `build`, `buildPolicyDocument`, `parsePolicyDocument`.
- **Orchestrators**: `Orchestrator`, `BatchOrchestrator`, `CapabilityError`, with their option and report types.
- **Ports**: all exports of `src/ports/{system,batchSystem,escalation,rateLimiter,conformance}.ts`, the ancestor store types of `src/ports/ancestor.ts` except `LeaseRow`, `SyncError`, the type `JsonValue`, `idempotencyKey` and `idempotencyKeyHex`.
- **Bundled adapters**: `TestMemoryAdapter`, `InMemoryAncestorStore`, `InMemoryEscalationQueue`, `FilesystemAncestorStore`.

```ts
import { DiffFusion, OwnedBy, SyncEngine, TestMemoryAdapter } from "diff-fusion-ts";
```

The root does not export the kernel bindings (`src/kernel.ts`), `src/application/transform.ts` or `src/domain/compare.ts`.

The `exports` field of `package.json` declares two entry points, `"."` and `"./domain/types"`. Node blocks every other deep import against the installed package (for example `diff-fusion-ts/dist/application/policy/additive.js`). The files in `sdk/typescript/examples/` import from `../src/` because they run inside the repository.

## `set_by_key` policy declarations

A `set_by_key` declaration carries the full configuration, including `on_both_changed` (`Escalate` by default, `OwnedByA`, `OwnedByB`, `Union`). With `OwnedByA` or `OwnedByB`, the owner's row wins when both sides changed or added it. Two options apply to `Union` only: `field_owner` (`A` by default, or `B`) wins a field that both changed, and `on_both_added` (`Escalate` by default, `Merge`) says whether two added rows with one identity are one row. Use `Merge` only when the identity is a business key such as `sku`.

With `Union`, a row that both sides changed is merged field by field. A row without an identity, or two rows with one identity, are a conflict. On a first sync side A's document is the baseline, so values that differ on B are read as B's changes and the policies decide them. The rows of both sides are kept (with the default `on_added_in_a` / `on_added_in_b` of `Include`).

## Behaviour to know

- A policy key `supplier.*` is a wildcard entry: it applies to `supplier` and to every path inside it.
- The orchestrators set `firstSync` on the `MergeContext` for an entity with no stored state. A caller of `resolve` that seeds the ancestor with one side's document sets it itself: `new MergeContext(systemA, systemB, true)`.
- A patch does not write `null` for a field the side does not hold.
- `BatchOrchestrator` reads a record blocked by a conflict again on every `ChangedSince` run until the conflict is gone.

See [Merge policies]({{ site.baseurl }}/concepts#merge-policies).
