// diff-fusion: TypeScript port — public entry point.

export {
  DiffFusion,
  type Conflict,
  type ConflictReport,
  type CompareResult,
} from "./drivers/facade.js";

export {
  SyncEngine,
  SyncEngineBuilder,
  type SyncOutcome,
  type FacadeConflict,
  type FacadePreview,
} from "./drivers/syncEngine.js";

// Policies
export { Additive } from "./application/policy/additive.js";
export { Append } from "./application/policy/append.js";
export {
  build,
  buildPolicyDocument,
  type MergePolicyRef,
  type PolicyDocument,
  parsePolicyDocument,
} from "./application/policy/declaration.js";
export { LastWriteWins } from "./application/policy/escapeHatch.js";
export {
  type ConflictClass,
  MergeContext,
  type MergeOutcome,
  type MergePolicy,
  PolicyMap,
  Resolution,
  resolve,
  type UnresolvedConflict,
} from "./application/policy/index.js";
export {
  type Invariant,
  type InvariantOutcome,
  InvariantSet,
} from "./application/policy/invariants.js";
export { OwnedBy } from "./application/policy/ownedBy.js";
export { StateMachine, StateTransition } from "./application/policy/stateMachine.js";
export {
  type FieldOwner,
  type OnAdded,
  type OnBothAdded,
  type OnBothChanged,
  type OnRemoved,
  SetByKey,
} from "./application/policy/structural.js";

// Orchestrators
export {
  type BatchInput,
  BatchOrchestrator,
  type BatchOrchestratorConfig,
  type BatchReport,
  type DeletePolicy,
  type RetryPolicy,
} from "./application/batchOrchestrator.js";
export {
  CapabilityError,
  type ConflictMode,
  type CycleOutcome,
  Orchestrator,
  type OrchestratorOptions,
  type ShadowReport,
} from "./application/orchestrator.js";

// Ports: what an adapter, store or queue implements
export {
  AncestorKey,
  type AncestorStore,
  AncestorStoreConflict,
  AncestorStoreError,
  type CasEntry,
  type CasResult,
  type Checkpoint,
  type Fence,
  LeaseLost,
  type Link,
  type LinkEntry,
  type LinkStatus,
  type Pending,
  SyncState,
} from "./ports/ancestor.js";
export * from "./ports/batchSystem.js";
export * from "./ports/escalation.js";
export * from "./ports/rateLimiter.js";
export * from "./ports/system.js";
export * from "./ports/conformance.js";
export { SyncError, type SyncErrorKind } from "./domain/error.js";
export type { JsonValue } from "./domain/types.js";
export { idempotencyKey, idempotencyKeyHex } from "./domain/idempotency.js";

// Bundled adapters
export {
  FilesystemAncestorStore,
  type FilesystemStoreOptions,
  type StoreFormat,
} from "./adapters/filesystemAncestor.js";
export { InMemoryAncestorStore } from "./adapters/inMemoryAncestor.js";
export { InMemoryEscalationQueue } from "./adapters/inMemoryEscalation.js";
export { TestMemoryAdapter } from "./adapters/testMemory.js";
