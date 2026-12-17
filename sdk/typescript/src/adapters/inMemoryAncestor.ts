/**
 * In-memory `AncestorStore` — reference impl used by tests and the default
 * `SyncEngine` configuration.
 *
 * Not durable. Real deployments implement the interface against filesystem,
 * Postgres, Redis, etc. This one exists so nothing blocks on a storage
 * decision before the hot path is proven.
 *
 * Node's event loop is single-threaded, so no lock is needed around the
 * backing map — the Rust `Mutex<HashMap>` was load-bearing for thread
 * safety, not for cycle ordering. Methods are still `async` per plan §6 so
 * the interface can host Postgres/Redis-backed adapters later without
 * rippling through callers.
 */

import {
  type AncestorKey,
  type AncestorStore,
  AncestorStoreConflict,
  type CasEntry,
  type Checkpoint,
  type CasResult,
  type Fence,
  fenceOk,
  LeaseLost,
  type LeaseRow,
  type Link,
  type LinkEntry,
  type SyncState,
} from "../ports/ancestor.js";

export class InMemoryAncestorStore implements AncestorStore {
  // Keys are composed from (entityType, canonicalId). A NUL separator keeps
  // distinct `(a, "b\0c")` / `(a\0b, "c")` pairs from colliding — neither
  // entity types nor canonical ids are expected to contain control chars.
  private readonly entries = new Map<string, SyncState>();
  private readonly leases = new Map<string, LeaseRow>();
  private readonly checkpoints = new Map<string, Checkpoint>();
  private readonly links = new Map<string, Link>();

  // Copies in and out, like a real store: a caller mutating a state it got
  // or put must not change what is stored.
  async get(key: AncestorKey): Promise<SyncState | undefined> {
    return this.entries.get(composite(key))?.clone();
  }

  /**
   * Synchronous overwrite, bypassing compare-and-swap. For seeding before
   * any cycle runs (`SyncEngine.seedAncestor`); not for use mid-sync.
   */
  seed(key: AncestorKey, state: SyncState): void {
    this.entries.set(composite(key), state.clone());
  }

  // Single-threaded event loop: the check and the set run without an await
  // between them, so they are atomic.
  async compareAndPut(
    key: AncestorKey,
    expectedSeq: number | undefined,
    state: SyncState,
  ): Promise<void> {
    const actual = this.entries.get(composite(key))?.seq;
    if (actual !== expectedSeq) throw new AncestorStoreConflict(expectedSeq, actual);
    this.entries.set(composite(key), state.clone());
  }

  async getMany(keys: readonly AncestorKey[]): Promise<(SyncState | undefined)[]> {
    return keys.map((k) => this.entries.get(composite(k))?.clone());
  }

  // No await inside: the fence check and every write are atomic.
  async compareAndPutMany(entries: readonly CasEntry[], fence?: Fence): Promise<CasResult[]> {
    if (fence !== undefined && !fenceOk(this.leases.get(fence.name), fence)) {
      return entries.map(() => ({ ok: false, error: new LeaseLost(fence.name) }));
    }
    return entries.map(({ key, expectedSeq, state }): CasResult => {
      const actual = this.entries.get(composite(key))?.seq;
      if (actual !== expectedSeq) {
        return { ok: false, error: new AncestorStoreConflict(expectedSeq, actual) };
      }
      this.entries.set(composite(key), state.clone());
      return { ok: true };
    });
  }

  async acquireLease(name: string, ttlMs: number, nowMs: number): Promise<number | undefined> {
    const row = this.leases.get(name);
    if (row !== undefined && row.expiresAtMs > nowMs) return undefined;
    const token = (row?.token ?? 0) + 1;
    this.leases.set(name, { token, expiresAtMs: nowMs + ttlMs });
    return token;
  }

  async renewLease(name: string, token: number, ttlMs: number, nowMs: number): Promise<boolean> {
    const row = this.leases.get(name);
    if (!fenceOk(row, { name, token, nowMs })) return false;
    this.leases.set(name, { token, expiresAtMs: nowMs + ttlMs });
    return true;
  }

  async getLinks(keys: readonly AncestorKey[]): Promise<(Link | undefined)[]> {
    return keys.map((k) => this.links.get(composite(k)));
  }

  async compareAndPutLinks(entries: readonly LinkEntry[], fence: Fence): Promise<CasResult[]> {
    if (!fenceOk(this.leases.get(fence.name), fence)) {
      return entries.map(() => ({ ok: false, error: new LeaseLost(fence.name) }));
    }
    return entries.map(({ key, expectedSeq, link }): CasResult => {
      const actual = this.links.get(composite(key))?.seq;
      if (actual !== expectedSeq) {
        return { ok: false, error: new AncestorStoreConflict(expectedSeq, actual) };
      }
      this.links.set(composite(key), link);
      return { ok: true };
    });
  }

  async getCheckpoint(name: string): Promise<Checkpoint | undefined> {
    return structuredClone(this.checkpoints.get(name));
  }

  async putCheckpoint(name: string, checkpoint: Checkpoint, fence: Fence): Promise<void> {
    if (!fenceOk(this.leases.get(fence.name), fence)) throw new LeaseLost(fence.name);
    this.checkpoints.set(name, structuredClone(checkpoint));
  }

  async releaseLease(name: string, token: number): Promise<void> {
    const row = this.leases.get(name);
    if (row?.token === token) this.leases.set(name, { token, expiresAtMs: 0 });
  }
}

function composite(key: AncestorKey): string {
  return `${key.entityType}\x00${key.canonicalId}`;
}
