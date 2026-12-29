import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, it } from "vitest";
import { FilesystemAncestorStore } from "../../src/adapters/filesystemAncestor.js";
import { InMemoryAncestorStore } from "../../src/adapters/inMemoryAncestor.js";
import {
  assertAncestorStoreContract,
  assertBatchStoreContract,
  assertLinkStoreContract,
} from "../../src/ports/conformance.js";

// Every bundled store meets the compare-and-swap contract.
describe("AncestorStore CAS contract", () => {
  it("InMemoryAncestorStore", async () => {
    await assertAncestorStoreContract(new InMemoryAncestorStore());
  });
  it("FilesystemAncestorStore", async () => {
    const dir = await mkdtemp(join(tmpdir(), "df-cas-"));
    await assertAncestorStoreContract(await FilesystemAncestorStore.open(dir));
  });
});

describe("batch store rules", () => {
  it("in-memory store: getMany / compareAndPutMany positional, leases fence", async () => {
    await assertBatchStoreContract(new InMemoryAncestorStore());
  });
  it("filesystem store: getMany / compareAndPutMany positional, leases fence", async () => {
    await assertBatchStoreContract(
      await FilesystemAncestorStore.open(await mkdtemp(join(tmpdir(), "df-batch-"))),
    );
  });
});

describe("link table rules", () => {
  it("in-memory store", async () => {
    await assertLinkStoreContract(new InMemoryAncestorStore());
  });
  it("filesystem store", async () => {
    await assertLinkStoreContract(
      await FilesystemAncestorStore.open(await mkdtemp(join(tmpdir(), "df-links-"))),
    );
  });
});
