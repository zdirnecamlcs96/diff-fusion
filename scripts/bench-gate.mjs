#!/usr/bin/env node
// Plan § 5.4 benchmark gates. Usage: node scripts/bench-gate.mjs HEAD_DIR [BASE_DIR]
// Each dir holds <runtime>/<scenario>.json (bench-results layout).
// Hard gates fail the run (exit 1). Soft gates print a warning.
// Writes a Markdown summary to stdout.
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const [head, base] = process.argv.slice(2);
const load = (dir) => {
  const out = {};
  if (!dir || !existsSync(dir)) return out;
  for (const rt of readdirSync(dir, { withFileTypes: true }).filter((d) => d.isDirectory())) {
    for (const f of readdirSync(join(dir, rt.name)).filter((f) => f.endsWith(".json"))) {
      out[`${rt.name}/${f.slice(0, -5)}`] = JSON.parse(readFileSync(join(dir, rt.name, f), "utf8"));
    }
  }
  return out;
};
const now = load(head);
const was = load(base);
const hard = [];
const soft = [];
const rows = [];
const perRecord = (r) => Math.max(r.apiCallsPerRecordPerSide.a, r.apiCallsPerRecordPerSide.b);

for (const [name, r] of Object.entries(now).sort()) {
  const b = was[name];
  if (r.apiCallsPerRecordPerSide) {
    if (r.duplicates > 0) hard.push(`${name}: ${r.duplicates} duplicates created`);
    if (r.convergedAfterRun2 < r.changedRecords)
      hard.push(`${name}: ${r.changedRecords - r.convergedAfterRun2} records not converged after run 2`);
    if (b?.apiCallsPerRecordPerSide && perRecord(r) > perRecord(b))
      hard.push(`${name}: API calls per record rose from ${perRecord(b)} to ${perRecord(r)}`);
    if (name.endsWith("/e2e-burst") && perRecord(r) >= 0.2)
      hard.push(`${name}: ${perRecord(r)} API calls per record per side (limit 0.2)`);
    rows.push(`| ${name} | ${perRecord(r)} | ${b ? perRecord(b) : "–"} | ${r.convergedAfterRun1}/${r.convergedAfterRun2} of ${r.changedRecords} | ${r.duplicates} |`);
  } else if (r.p50Ms !== undefined) {
    if (b?.p50Ms && r.p50Ms > b.p50Ms * 1.2)
      soft.push(`${name}: p50 ${r.p50Ms.toFixed(4)} ms vs ${b.p50Ms.toFixed(4)} ms on main (> 20% slower)`);
  }
}

console.log("## Benchmarks\n");
console.log("| Scenario | API calls/record/side | main | Converged run 1/run 2 | Duplicates |");
console.log("| --- | --- | --- | --- | --- |");
for (const row of rows) console.log(row);
for (const s of soft) console.log(`\n> ⚠️ ${s}`);
for (const h of hard) console.log(`\n**FAIL:** ${h}`);
if (rows.length === 0) hard.push("no end-to-end results found");
if (hard.length > 0) {
  for (const h of hard) console.error(`hard gate: ${h}`);
  process.exit(1);
}
