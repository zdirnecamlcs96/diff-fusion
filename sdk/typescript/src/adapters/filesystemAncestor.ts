/**
 * Filesystem-backed {@link AncestorStore}.
 *
 * Stores each ancestor as a single JSON file under a root directory:
 *
 * ```text
 * <root>/
 * ├─ <sanitized_entity_type>/
 * │  ├─ <blake3(canonical_id)[0..16]-hex>.json
 * │  └─ ...
 * └─ ...
 * ```
 *
 * `canonicalId` is hashed (BLAKE3, first 16 bytes → 32 lowercase hex chars) to
 * produce the filename so arbitrary user-supplied strings (slashes, colons,
 * unicode) can't escape the root or collide with filesystem semantics. The
 * file's contents carry the original key, the canonical value, and the
 * updated-at timestamp.
 *
 * # Cross-runtime compatibility (plan §6)
 *
 * Filename derivation — `sanitize(entityType)` + BLAKE3 hex truncation — is
 * byte-identical to the Rust implementation. On-disk JSON uses the Rust
 * serde field names (`entity_type`, `canonical_id`, `agreed`, `base_a`,
 * `pending_a`, `idempotency_key` as 64 hex chars, `updated_at_ms`, ...) so a
 * state written by the Rust runtime is readable by the TS runtime and vice
 * versa.
 *
 * # Migration
 *
 * Files in the pre-0.2 `{ key, entry: { canonical, updated_at_ms } }` shape
 * are read as a settled state (`agreed = base_a = base_b = canonical`).
 * {@link FilesystemAncestorStore.migrateLegacyFiles} rewrites them in place.
 *
 * # Compare-and-swap
 *
 * `compareAndPut` takes an exclusive `<file>.json.lock` (`O_EXCL`), re-reads
 * `seq`, then does the atomic write below. **Single host only:** the lock
 * is not reliable on network filesystems. Verified by cross-language fixtures in
 * `spec/vectors/filesystem-filenames.json`.
 *
 * # Atomicity
 *
 * Writes go to a `.json.tmp` sibling, `fsync`, then `rename` into place so an
 * interrupted write can't leave a half-written ancestor on disk. `fs.rename`
 * is atomic on POSIX. On Windows it's atomic within a single volume but NOT
 * across volumes — callers on Windows should ensure the store root and
 * system temp live on the same volume, or accept that a crash mid-rename may
 * require manual cleanup of leftover `.json.tmp` files.
 *
 * # Formats
 *
 * `format` picks the encoding of new writes: `Json` (default), or Amazon Ion
 * `IonText` / `IonBinary` (needs the optional `ion-js` peer dependency).
 * File names keep `.json` whatever the format, and reads accept JSON and
 * Ion files alike, so a store can change format without losing state;
 * {@link FilesystemAncestorStore.convertFiles} rewrites the existing files.
 * `cifSchemas` types a record's fields in Ion (decimals, timestamps, typed
 * nulls). Mirrors the Rust store.
 */

import { mkdir, open, readFile, readdir, rename, rm, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { blake3 } from "@noble/hashes/blake3";
import { z } from "zod";
import { type JsonValue, jsonValueSchema } from "../domain/types.js";
import {
  type AncestorKey,
  type AncestorStore,
  AncestorStoreConflict,
  AncestorStoreError,
  type CasEntry,
  type CasResult,
  type Checkpoint,
  type Fence,
  LeaseLost,
  type LeaseRow,
  type Link,
  type LinkEntry,
  type Pending,
  SyncState,
  fenceOk,
} from "../ports/ancestor.js";

// On disk: `{"token":N,"expires_at_ms":N}` (snake_case, like the state files).
const cursorSchema = z
  .object({ opaque: z.string(), read_started_at_ms: z.number() })
  .nullable()
  .transform((c) =>
    c === null ? undefined : { opaque: c.opaque, readStartedAtMs: c.read_started_at_ms },
  );
const checkpointSchema = z.object({
  a: cursorSchema,
  b: cursorSchema,
  retry: z.array(z.string()),
});

const linkSchema = z
  .object({
    a_id: z.string().nullable(),
    b_id: z.string().nullable(),
    status: z.enum(["PendingCreateA", "PendingCreateB", "Linked", "Deleted"]),
    seq: z.number(),
  })
  .transform(
    (l): Link => ({
      aId: l.a_id ?? undefined,
      bId: l.b_id ?? undefined,
      status: l.status,
      seq: l.seq,
    }),
  );

const leaseRowSchema = z
  .object({ token: z.number(), expires_at_ms: z.number() })
  .transform((r): LeaseRow => ({ token: r.token, expiresAtMs: r.expires_at_ms }));

export type StoreFormat = "Json" | "IonText" | "IonBinary";

export interface FilesystemStoreOptions {
  /** Encoding of new writes. Default `Json`; reads accept every format. */
  readonly format?: StoreFormat;
  /**
   * Entity type -> `cif_schema`: types the record fields in Ion. `decimal`
   * and `datetime` fields become Ion decimals and timestamps, and nulls
   * become typed nulls. No effect on JSON files.
   */
  readonly cifSchemas?: Readonly<Record<string, JsonValue>>;
}

type IonCodec = typeof import("./ionCodec.js");
let codec: Promise<IonCodec> | undefined;

/** The Ion codec, loaded on first use so `ion-js` stays optional. */
function loadCodec(): Promise<IonCodec> {
  codec ??= import("./ionCodec.js").catch((e) => {
    codec = undefined;
    throw new AncestorStoreError(`Ion formats need the optional ion-js package: ${e}`);
  });
  return codec;
}

export class FilesystemAncestorStore implements AncestorStore {
  private readonly root: string;
  private readonly format: StoreFormat;
  private readonly schemas: Readonly<Record<string, JsonValue>>;

  private constructor(root: string, options: FilesystemStoreOptions) {
    this.root = root;
    this.format = options.format ?? "Json";
    this.schemas = options.cifSchemas ?? {};
  }

  /** Open a store rooted at `root`. Creates the directory if missing. */
  static async open(
    root: string,
    options: FilesystemStoreOptions = {},
  ): Promise<FilesystemAncestorStore> {
    try {
      await mkdir(root, { recursive: true });
    } catch (e) {
      throw wrapIo(e);
    }
    // Fail at open, not at the first write, when ion-js is missing.
    if ((options.format ?? "Json") !== "Json") await loadCodec();
    return new FilesystemAncestorStore(root, options);
  }

  /** `payload` in this store's format; `def` types its fields in Ion. */
  private async encode(payload: JsonValue, def?: JsonValue): Promise<string | Uint8Array> {
    if (this.format === "Json") {
      try {
        return JSON.stringify(payload);
      } catch (e) {
        throw wrapSerde(e);
      }
    }
    try {
      return (await loadCodec()).encode(payload, def, this.format);
    } catch (e) {
      if (e instanceof AncestorStoreError) throw e;
      throw wrapSerde(e);
    }
  }

  /** A state file, its records typed by the entity type's CIF schema. */
  private encodeState(entityType: string, canonicalId: string, state: SyncState) {
    const schema = this.schemas[entityType];
    let def: JsonValue | undefined;
    if (schema !== undefined) {
      const record = { type: "object", children: schema };
      const pending = {
        type: "array",
        element: { type: "object", children: { value: record } },
      };
      def = {
        type: "object",
        children: {
          state: {
            type: "object",
            children: {
              agreed: record,
              base_a: record,
              base_b: record,
              pending_a: pending,
              pending_b: pending,
            },
          },
        },
      };
    }
    return this.encode(toOnDisk(entityType, canonicalId, state), def);
  }

  /**
   * Rewrite every file under the root in this store's format: states
   * (legacy ones are migrated too), links, checkpoints and leases. Returns
   * how many files it wrote. Run it with no writer active.
   */
  async convertFiles(): Promise<number> {
    let n = 0;
    try {
      for (const dir of await readdir(this.root, { withFileTypes: true })) {
        if (!dir.isDirectory()) continue;
        const dirPath = join(this.root, dir.name);
        const files: string[] = [];
        for (const e of await readdir(dirPath, { withFileTypes: true })) {
          if (e.isDirectory()) {
            for (const f of await readdir(join(dirPath, e.name)))
              files.push(join(dirPath, e.name, f));
          } else {
            files.push(join(dirPath, e.name));
          }
        }
        for (const path of files.filter((f) => f.endsWith(".json"))) {
          const raw = await decode(await readFile(path));
          let out: string | Uint8Array;
          if (dir.name === "__leases") {
            const r = leaseRowSchema.parse(raw);
            out = await this.encode({
              token: r.token,
              expires_at_ms: r.expiresAtMs,
            });
          } else if (dir.name === "__checkpoints") {
            out = await this.encode(checkpointToDisk(checkpointSchema.parse(raw)));
          } else if (dir.name === "__links") {
            const l = raw as { entity_type: string; canonical_id: string };
            out = await this.encode(
              linkToDisk(l.entity_type, l.canonical_id, linkSchema.parse(raw)),
            );
          } else {
            const parsed = parseOnDisk(raw);
            out = await this.encodeState(parsed.entityType, parsed.canonicalId, parsed.state);
          }
          await writeAtomic(path, out);
          n++;
        }
      }
    } catch (e) {
      if (e instanceof AncestorStoreError) throw e;
      throw wrapIo(e);
    }
    return n;
  }

  /**
   * Absolute path where the entry for `key` is (or will be) stored. Exposed
   * so tests and cross-runtime checks can assert layout compatibility.
   */
  pathFor(key: AncestorKey): string {
    const entityDir = join(this.root, sanitize(key.entityType));
    const file = `${hashId(key.canonicalId)}.json`;
    return join(entityDir, file);
  }

  async get(key: AncestorKey): Promise<SyncState | undefined> {
    const path = this.pathFor(key);
    let bytes: Buffer;
    try {
      bytes = await readFile(path);
    } catch (e) {
      if (isNotFound(e)) return undefined;
      throw wrapIo(e);
    }
    return parseOnDisk(await decode(bytes)).state;
  }

  async compareAndPut(
    key: AncestorKey,
    expectedSeq: number | undefined,
    state: SyncState,
  ): Promise<void> {
    const path = this.pathFor(key);
    await ensureParent(path);
    const release = await acquireLock(path);
    try {
      const actual = (await this.get(key))?.seq;
      if (actual !== expectedSeq) throw new AncestorStoreConflict(expectedSeq, actual);
      await writeAtomic(path, await this.encodeState(key.entityType, key.canonicalId, state));
    } finally {
      await release();
    }
  }

  async getMany(keys: readonly AncestorKey[]): Promise<(SyncState | undefined)[]> {
    return Promise.all(keys.map((k) => this.get(k)));
  }

  /**
   * With a fence, the lease file stays locked for the whole batch, so the
   * lease cannot change hands between the fence check and the writes.
   */
  async compareAndPutMany(entries: readonly CasEntry[], fence?: Fence): Promise<CasResult[]> {
    const run = async (): Promise<CasResult[]> => {
      const out: CasResult[] = [];
      for (const { key, expectedSeq, state } of entries) {
        try {
          await this.compareAndPut(key, expectedSeq, state);
          out.push({ ok: true });
        } catch (e) {
          if (!(e instanceof AncestorStoreConflict)) throw e;
          out.push({ ok: false, error: e });
        }
      }
      return out;
    };
    if (fence === undefined) return run();
    return this.withLease(fence.name, async (row) =>
      fenceOk(row, fence)
        ? [await run(), row]
        : [
            entries.map(() => ({
              ok: false,
              error: new LeaseLost(fence.name),
            })),
            row,
          ],
    );
  }

  async acquireLease(name: string, ttlMs: number, nowMs: number): Promise<number | undefined> {
    return this.withLease(name, async (row) => {
      if (row !== undefined && row.expiresAtMs > nowMs) return [undefined, row];
      const token = (row?.token ?? 0) + 1;
      return [token, { token, expiresAtMs: nowMs + ttlMs }];
    });
  }

  async renewLease(name: string, token: number, ttlMs: number, nowMs: number): Promise<boolean> {
    return this.withLease(name, async (row) =>
      fenceOk(row, { name, token, nowMs })
        ? [true, { token, expiresAtMs: nowMs + ttlMs }]
        : [false, row],
    );
  }

  async releaseLease(name: string, token: number): Promise<void> {
    await this.withLease(name, async (row) => [
      undefined,
      row?.token === token ? { token, expiresAtMs: 0 } : row,
    ]);
  }

  /** Links live in `<root>/__links/<entity>/<hash>.json`, like the states. */
  private linkPath(key: AncestorKey): string {
    return join(this.root, "__links", sanitize(key.entityType), `${hashId(key.canonicalId)}.json`);
  }

  async getLinks(keys: readonly AncestorKey[]): Promise<(Link | undefined)[]> {
    return Promise.all(keys.map((k) => this.readLink(k)));
  }

  private async readLink(key: AncestorKey): Promise<Link | undefined> {
    try {
      return linkSchema.parse(await decode(await readFile(this.linkPath(key))));
    } catch (e) {
      if (isNotFound(e)) return undefined;
      throw wrapIo(e);
    }
  }

  /** The lease lock is held for the whole batch, as in `compareAndPutMany`. */
  async compareAndPutLinks(entries: readonly LinkEntry[], fence: Fence): Promise<CasResult[]> {
    return this.withLease(fence.name, async (row) => {
      if (!fenceOk(row, fence)) {
        return [entries.map(() => ({ ok: false, error: new LeaseLost(fence.name) })), row];
      }
      const out: CasResult[] = [];
      for (const { key, expectedSeq, link } of entries) {
        const path = this.linkPath(key);
        await ensureParent(path);
        const release = await acquireLock(path);
        try {
          const actual = (await this.readLink(key))?.seq;
          if (actual !== expectedSeq) {
            out.push({
              ok: false,
              error: new AncestorStoreConflict(expectedSeq, actual),
            });
            continue;
          }
          await writeAtomic(
            path,
            await this.encode(linkToDisk(key.entityType, key.canonicalId, link)),
          );
          out.push({ ok: true });
        } finally {
          await release();
        }
      }
      return [out, row];
    });
  }

  /** `<root>/__checkpoints/<name>.json`, written under the fence's lease lock. */
  async getCheckpoint(name: string): Promise<Checkpoint | undefined> {
    try {
      return checkpointSchema.parse(await decode(await readFile(this.checkpointPath(name))));
    } catch (e) {
      if (isNotFound(e)) return undefined;
      throw wrapIo(e);
    }
  }

  async putCheckpoint(name: string, checkpoint: Checkpoint, fence: Fence): Promise<void> {
    const path = this.checkpointPath(name);
    await ensureParent(path);
    await this.withLease(fence.name, async (row) => {
      if (!fenceOk(row, fence)) throw new LeaseLost(fence.name);
      await writeAtomic(path, await this.encode(checkpointToDisk(checkpoint)));
      return [undefined, row];
    });
  }

  private checkpointPath(name: string): string {
    return join(this.root, "__checkpoints", `${sanitize(name)}.json`);
  }

  /** Lease rows live in `<root>/__leases/<name>.json`, under its lock. */
  private async withLease<T>(
    name: string,
    f: (row: LeaseRow | undefined) => Promise<[T, LeaseRow | undefined]>,
  ): Promise<T> {
    const path = join(this.root, "__leases", `${sanitize(name)}.json`);
    await ensureParent(path);
    const release = await acquireLock(path);
    try {
      let row: LeaseRow | undefined;
      try {
        row = leaseRowSchema.parse(await decode(await readFile(path)));
      } catch (e) {
        if (!isNotFound(e)) throw wrapIo(e);
      }
      const [out, next] = await f(row);
      if (next !== undefined && next !== row) {
        await writeAtomic(
          path,
          await this.encode({
            token: next.token,
            expires_at_ms: next.expiresAtMs,
          }),
        );
      }
      return out;
    } finally {
      await release();
    }
  }

  /**
   * One-shot converter: rewrite every pre-0.2 file under the store root in
   * the current format. Returns how many files it rewrote. Reads already
   * convert legacy files on the fly; run this so other tools see only the
   * new shape.
   */
  async migrateLegacyFiles(): Promise<number> {
    let migrated = 0;
    try {
      for (const dir of await readdir(this.root, { withFileTypes: true })) {
        // `__leases`, `__checkpoints`, `__links`: batch bookkeeping, not states.
        if (!dir.isDirectory() || dir.name.startsWith("__")) continue;
        const dirPath = join(this.root, dir.name);
        for (const file of await readdir(dirPath)) {
          if (!file.endsWith(".json")) continue;
          const path = join(dirPath, file);
          const parsed = parseOnDisk(await decode(await readFile(path)));
          if (!parsed.legacy) continue;
          await writeAtomic(
            path,
            await this.encodeState(parsed.entityType, parsed.canonicalId, parsed.state),
          );
          migrated++;
        }
      }
    } catch (e) {
      if (e instanceof AncestorStoreError) throw e;
      throw wrapIo(e);
    }
    return migrated;
  }
}

/**
 * Exclusive per-entity lock: `<file>.json.lock`, created with `O_EXCL`
 * (`wx`) and removed on release. The Rust store uses the same file, so
 * writers from both runtimes exclude each other. Single host only.
 */
// Known limit: spin with a fixed budget; a crashed writer leaves a stale lock
// that must be removed by hand (the error names the file).
const LOCK_WAIT_MS = 5_000;

async function acquireLock(path: string): Promise<() => Promise<void>> {
  const lock = `${path}.lock`;
  const start = Date.now();
  for (;;) {
    try {
      await (await open(lock, "wx")).close();
      return async () => {
        await rm(lock, { force: true });
      };
    } catch (e) {
      if (!(typeof e === "object" && e !== null && (e as { code?: string }).code === "EEXIST")) {
        throw wrapIo(e);
      }
      if (Date.now() - start > LOCK_WAIT_MS) {
        throw new AncestorStoreError(
          `lock ${lock} held for over ${LOCK_WAIT_MS}ms; remove it if no writer is running`,
        );
      }
      await new Promise((r) => setTimeout(r, 2));
    }
  }
}

/**
 * Atomic write: write to a sibling `.json.tmp`, fsync, then rename.
 * `rename` is atomic on POSIX; on Windows this is best-effort within a
 * single volume (see module doc).
 */
async function writeAtomic(path: string, bytes: string | Uint8Array): Promise<void> {
  const tmp = `${path}.tmp`;
  try {
    await writeFile(tmp, bytes);
    // fsync so the rename can't expose a truncated file on power loss.
    const handle = await open(tmp, "r+");
    try {
      await handle.sync();
    } finally {
      await handle.close();
    }
    await rename(tmp, path);
  } catch (e) {
    // Best-effort cleanup of the temp file; ignore secondary failures.
    try {
      await rm(tmp, { force: true });
    } catch {
      // swallow — primary error below is what the caller cares about
    }
    throw wrapIo(e);
  }
}

// ---------------------------------------------------------------------------
// Internal helpers — exported for cross-language fixture tests.
// ---------------------------------------------------------------------------

/**
 * Mirrors Rust `sanitize()`: allow `[A-Za-z0-9_-]`, replace anything else
 * with `_`, and return `"_"` for an empty string. Exposed for the
 * cross-language filename fixture test.
 */
export function sanitize(raw: string): string {
  let out = "";
  for (const ch of raw) {
    if (isAsciiAlnumOrDashUnderscore(ch)) {
      out += ch;
    } else {
      out += "_";
    }
  }
  if (out.length === 0) return "_";
  return out;
}

/**
 * Mirrors Rust `hash_id()`: BLAKE3 of the UTF-8 bytes, first 16 bytes
 * lowercase-hex-encoded. Exposed for the cross-language filename fixture
 * test.
 */
export function hashId(raw: string): string {
  const digest = blake3(new TextEncoder().encode(raw));
  let out = "";
  for (let i = 0; i < 16; i++) {
    const b = digest[i]!;
    out += HEX[(b >> 4) & 0xf];
    out += HEX[b & 0xf];
  }
  return out;
}

const HEX = "0123456789abcdef";

function isAsciiAlnumOrDashUnderscore(ch: string): boolean {
  if (ch.length !== 1) return false;
  const c = ch.charCodeAt(0);
  return (
    (c >= 0x30 && c <= 0x39) || // 0-9
    (c >= 0x41 && c <= 0x5a) || // A-Z
    (c >= 0x61 && c <= 0x7a) || // a-z
    c === 0x2d || // -
    c === 0x5f // _
  );
}

const keySchema = z.object({
  entity_type: z.string(),
  canonical_id: z.string(),
});
const versionSchema = z.string().nullable().optional();
const pendingSchema = z.object({
  value: jsonValueSchema,
  idempotency_key: z.string().regex(/^[0-9a-f]{64}$/),
  expect_version: versionSchema,
});
const currentSchema = z.object({
  key: keySchema,
  state: z.object({
    agreed: jsonValueSchema,
    base_a: jsonValueSchema,
    base_b: jsonValueSchema,
    pending_a: z.array(pendingSchema).default([]),
    pending_b: z.array(pendingSchema).default([]),
    holds_agreed_a: z.boolean().default(false),
    holds_agreed_b: z.boolean().default(false),
    version_a: versionSchema,
    version_b: versionSchema,
    seq: z.number().default(0),
    updated_at_ms: z.number(),
  }),
});
const legacySchema = z.object({
  key: keySchema,
  entry: z.object({ canonical: jsonValueSchema, updated_at_ms: z.number() }),
});

type PendingOnDisk = z.infer<typeof pendingSchema>;

interface Parsed {
  entityType: string;
  canonicalId: string;
  state: SyncState;
  legacy: boolean;
}

/** A file in any format: JSON, or Ion text or binary (via ion-js). */
async function decode(bytes: Buffer): Promise<unknown> {
  try {
    return JSON.parse(bytes.toString("utf8"));
  } catch (e) {
    const ion = await loadCodec().catch(() => undefined);
    if (ion !== undefined) {
      try {
        return ion.ionToJson(bytes);
      } catch {}
    }
    throw wrapSerde(e);
  }
}

function linkToDisk(entityType: string, canonicalId: string, link: Link) {
  return {
    entity_type: entityType,
    canonical_id: canonicalId,
    a_id: link.aId ?? null,
    b_id: link.bId ?? null,
    status: link.status,
    seq: link.seq,
  };
}

function checkpointToDisk(c: Checkpoint) {
  const cursor = (x: Checkpoint["a"]) =>
    x === undefined ? null : { opaque: x.opaque, read_started_at_ms: x.readStartedAtMs };
  return { a: cursor(c.a), b: cursor(c.b), retry: [...c.retry] };
}

function parseOnDisk(raw: unknown): Parsed {
  const current = currentSchema.safeParse(raw);
  if (current.success) {
    const { key, state: d } = current.data;
    const state = new SyncState(d.agreed, d.updated_at_ms);
    state.baseA = d.base_a;
    state.baseB = d.base_b;
    state.pendingA = d.pending_a.map(pendingFromDisk);
    state.pendingB = d.pending_b.map(pendingFromDisk);
    state.holdsAgreedA = d.holds_agreed_a;
    state.holdsAgreedB = d.holds_agreed_b;
    state.versionA = d.version_a ?? undefined;
    state.versionB = d.version_b ?? undefined;
    state.seq = d.seq;
    return {
      entityType: key.entity_type,
      canonicalId: key.canonical_id,
      state,
      legacy: false,
    };
  }
  const legacy = legacySchema.safeParse(raw);
  if (legacy.success) {
    const { key, entry } = legacy.data;
    return {
      entityType: key.entity_type,
      canonicalId: key.canonical_id,
      state: new SyncState(entry.canonical, entry.updated_at_ms),
      legacy: true,
    };
  }
  throw wrapSerde(current.error);
}

function pendingFromDisk(p: PendingOnDisk): Pending {
  return {
    value: p.value,
    idempotencyKey: Uint8Array.from(Buffer.from(p.idempotency_key, "hex")),
    expectVersion: p.expect_version ?? undefined,
  };
}

function pendingToDisk(p: Pending) {
  return {
    value: p.value,
    idempotency_key: Buffer.from(p.idempotencyKey).toString("hex"),
    expect_version: p.expectVersion ?? null,
  };
}

/** Same field order and `null`s as Rust serde, so files are byte-identical. */
function toOnDisk(entityType: string, canonicalId: string, s: SyncState) {
  return {
    key: { entity_type: entityType, canonical_id: canonicalId },
    state: {
      agreed: s.agreed,
      base_a: s.baseA,
      base_b: s.baseB,
      pending_a: s.pendingA.map(pendingToDisk),
      pending_b: s.pendingB.map(pendingToDisk),
      holds_agreed_a: s.holdsAgreedA,
      holds_agreed_b: s.holdsAgreedB,
      version_a: s.versionA ?? null,
      version_b: s.versionB ?? null,
      seq: s.seq,
      updated_at_ms: s.updatedAtMs,
    },
  };
}

async function ensureParent(path: string): Promise<void> {
  const parent = dirname(path);
  try {
    await mkdir(parent, { recursive: true });
  } catch (e) {
    throw wrapIo(e);
  }
}

function isNotFound(e: unknown): boolean {
  return (
    typeof e === "object" && e !== null && "code" in e && (e as { code: unknown }).code === "ENOENT"
  );
}

function wrapIo(e: unknown): AncestorStoreError {
  const msg = e instanceof Error ? e.message : String(e);
  return new AncestorStoreError(`io: ${msg}`);
}

function wrapSerde(e: unknown): AncestorStoreError {
  const msg = e instanceof Error ? e.message : String(e);
  return new AncestorStoreError(`serde: ${msg}`);
}
