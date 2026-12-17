/**
 * Plan § 7.3: write spec/fixtures/ion-store/typescript/{IonText,IonBinary}/
 * from spec/fixtures/ion-store/expected.json. Rust reads them back (and
 * core/examples/gen_ion_fixtures.rs writes the rust/ twin).
 *
 * `npx tsx scripts/gen-ion-fixtures.ts`
 */
import { readFileSync } from "node:fs";
import { FilesystemAncestorStore } from "../src/adapters/filesystemAncestor.js";
import { AncestorKey, SyncState } from "../src/ports/ancestor.js";

const root = new URL("../../../spec/fixtures/ion-store/", import.meta.url);
const f = JSON.parse(readFileSync(new URL("expected.json", root), "utf8"));
for (const format of ["IonText", "IonBinary"] as const) {
	const dir = new URL(`typescript/${format}/`, root).pathname;
	const store = await FilesystemAncestorStore.open(dir, {
		format,
		cifSchemas: { [f.entity_type]: f.cif_schema },
	});
	for (const { canonical_id, state: d } of f.states) {
		const st = new SyncState(d.agreed, d.updated_at_ms);
		st.baseA = d.base_a;
		st.baseB = d.base_b;
		// biome-ignore lint/suspicious/noExplicitAny: fixture JSON
		const pending = (p: any) => ({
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
		const key = new AncestorKey(f.entity_type, canonical_id);
		// On a rerun, replace the file in place.
		await store.compareAndPut(key, (await store.get(key))?.seq, st);
	}
	console.log(`wrote ${dir}`);
}
