/** The optional Ion formats of the filesystem store. Mirrors core/tests/ion_store_tests.rs. */
import { readFileSync } from "node:fs";
import { mkdtemp, readFile, readdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { IonTypes, makeReader } from "ion-js";
import { afterAll, describe, expect, it } from "vitest";
import {
  FilesystemAncestorStore,
  type StoreFormat,
} from "../../../src/adapters/filesystemAncestor.js";
import { ionToJson, jsonToIon } from "../../../src/adapters/ionCodec.js";
import type { JsonValue } from "../../../src/domain/types.js";
import { AncestorKey, SyncState } from "../../../src/ports/ancestor.js";
import {
  assertAncestorStoreContract,
  assertBatchStoreContract,
  assertLinkStoreContract,
} from "../../../src/ports/conformance.js";

const IONS = ["IonText", "IonBinary"] as const satisfies readonly StoreFormat[];
const SPEC = new URL("../../../../../spec/", import.meta.url);
const fixture = JSON.parse(readFileSync(new URL("fixtures/ion-store/expected.json", SPEC), "utf8"));
const ET: string = fixture.entity_type;
const SCHEMA: JsonValue = fixture.cif_schema;

const dirs: string[] = [];
async function freshDir(name: string): Promise<string> {
  const d = await mkdtemp(join(tmpdir(), `df-ion-${name}-`));
  dirs.push(d);
  return d;
}
afterAll(async () => {
  for (const d of dirs) await rm(d, { recursive: true, force: true });
});

interface PendingFixture {
  value: JsonValue;
  idempotency_key: string;
  expect_version: string | null;
}

/** The fixture's on-disk state as a SyncState. */
// biome-ignore lint/suspicious/noExplicitAny: fixture JSON
function stateOf(d: any): SyncState {
  const st = new SyncState(d.agreed, d.updated_at_ms);
  st.baseA = d.base_a;
  st.baseB = d.base_b;
  const pending = (p: PendingFixture) => ({
    value: p.value,
    idempotencyKey: Uint8Array.from(Buffer.from(p.idempotency_key, "hex")),
    expectVersion: p.expect_version ?? undefined,
  });
  st.pendingA = d.pending_a.map(pending);
  st.pendingB = d.pending_b.map(pending);
  st.holdsAgreedA = d.holds_agreed_a;
  st.holdsAgreedB = d.holds_agreed_b;
  st.versionA = d.version_a ?? undefined;
  st.versionB = d.version_b ?? undefined;
  st.seq = d.seq;
  return st;
}

/** Every file under `dir` (hex bytes), by relative path. */
async function snapshot(dir: string): Promise<Map<string, string>> {
  const out = new Map<string, string>();
  for (const e of await readdir(dir, {
    recursive: true,
    withFileTypes: true,
  })) {
    if (e.isFile()) {
      const p = join(e.parentPath, e.name);
      out.set(p.slice(dir.length), (await readFile(p)).toString("hex"));
    }
  }
  return out;
}

describe("Ion store format", () => {
  it("every vector document round-trips through Ion text and binary", () => {
    let n = 0;
    for (const file of ["vectors/kernel-vectors.json", "vectors/decide-batch-vectors.json"]) {
      const doc = JSON.parse(readFileSync(new URL(file, SPEC), "utf8"));
      for (const list of Object.values(doc) as Record<string, unknown>[][]) {
        for (const v of list) {
          for (const s of Object.values(v)) {
            if (typeof s !== "string") continue;
            let j: JsonValue;
            try {
              j = JSON.parse(s);
            } catch {
              continue;
            }
            for (const format of IONS) {
              expect(JSON.stringify(ionToJson(jsonToIon(j, format)))).toBe(JSON.stringify(j));
              n++;
            }
          }
        }
      }
    }
    expect(n).toBeGreaterThanOrEqual(700);
  });

  it("schema types map to Ion decimal, timestamp and typed nulls", () => {
    const record = {
      price: "0.10",
      due: "2024-01-02T03:04:05Z",
      note: "2024-01-02",
      lines: [{ amount: "1.50" }],
      qty: null,
      bad: "x",
    };
    for (const format of IONS) {
      const bytes = jsonToIon(record, format, SCHEMA);
      const r = makeReader(bytes);
      r.next();
      r.stepIn();
      const types: Record<string, string> = {};
      while (r.next() !== null) types[r.fieldName() as string] = r.type()?.name ?? "";
      // Untyped (string-typed) text is never guessed to be a date.
      expect(types).toMatchObject({
        price: "decimal",
        due: "timestamp",
        note: "string",
        qty: "float",
      });
      // Exact digits back.
      expect(ionToJson(bytes)).toEqual(record);
    }
    // Typed nulls for decimal and datetime; Absent stays omitted.
    const text = Buffer.from(jsonToIon({ price: null, due: null }, "IonText", SCHEMA)).toString(
      "utf8",
    );
    expect(text).toContain("null.decimal");
    expect(text).toContain("null.timestamp");
    expect(text).not.toContain("note");
    // A string that is not a valid decimal stays a string.
    const r = makeReader(jsonToIon({ price: "1e3" }, "IonBinary", SCHEMA));
    r.next();
    r.stepIn();
    r.next();
    expect(r.type()).toBe(IonTypes.STRING);
  });

  it("the store conformance suites pass with each Ion format", async () => {
    for (const format of IONS) {
      const open = async (name: string) =>
        FilesystemAncestorStore.open(await freshDir(`${name}-${format}`), {
          format,
        });
      await assertAncestorStoreContract(await open("cas"));
      await assertBatchStoreContract(await open("batch"));
      await assertLinkStoreContract(await open("links"));
    }
  });

  it("converting a store to Ion and back changes nothing", async () => {
    const dir = await freshDir("convert");
    const cifSchemas = { [ET]: SCHEMA };
    const jsonStore = await FilesystemAncestorStore.open(dir, { cifSchemas });
    for (const s of fixture.states) {
      await jsonStore.compareAndPut(
        new AncestorKey(ET, s.canonical_id),
        undefined,
        stateOf(s.state),
      );
    }
    const before = await snapshot(dir);
    for (const format of IONS) {
      const ion = await FilesystemAncestorStore.open(dir, {
        format,
        cifSchemas,
      });
      expect(await ion.convertFiles()).toBe(before.size);
      for (const [p, bytes] of await snapshot(dir)) expect(bytes, p).not.toBe(before.get(p));
      for (const s of fixture.states) {
        expect(await ion.get(new AncestorKey(ET, s.canonical_id))).toEqual(stateOf(s.state));
      }
      expect(await jsonStore.convertFiles()).toBe(before.size);
      expect(await snapshot(dir)).toEqual(before);
    }
  });

  it("files written by Rust and TypeScript read back identically", async () => {
    for (const runtime of ["rust", "typescript"]) {
      for (const format of IONS) {
        const dir = new URL(`fixtures/ion-store/${runtime}/${format}/`, SPEC).pathname;
        const store = await FilesystemAncestorStore.open(dir, {
          format,
          cifSchemas: { [ET]: SCHEMA },
        });
        for (const s of fixture.states) {
          expect(
            await store.get(new AncestorKey(ET, s.canonical_id)),
            `${runtime} ${format}`,
          ).toEqual(stateOf(s.state));
        }
      }
    }
  });
});
