import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, it } from "vitest";
import { FilesystemAncestorStore } from "../../src/adapters/filesystemAncestor.js";
import { InMemoryAncestorStore } from "../../src/adapters/inMemoryAncestor.js";
import { assertAncestorStoreContract } from "../../src/ports/conformance.js";

// plan § 1.3: every bundled store meets the compare-and-swap contract.
describe("AncestorStore CAS contract", () => {
  it("InMemoryAncestorStore", async () => {
    await assertAncestorStoreContract(new InMemoryAncestorStore());
  });
  it("FilesystemAncestorStore", async () => {
    const dir = await mkdtemp(join(tmpdir(), "df-cas-"));
    await assertAncestorStoreContract(await FilesystemAncestorStore.open(dir));
  });
});
