#!/usr/bin/env node
// Every SDK ships at the same version. Usage: node scripts/check-versions.mjs [TAG]
// Compares the manifests, lockfiles, changelog and pinned install commands
// (and TAG, when given) with core/Cargo.toml. Go has no manifest version: its
// install commands are checked here and release.yml creates its tag.
import { readFileSync } from "node:fs";

const read = (path) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");
const found = []; // [where, version]
const add = (where, version) => found.push([where, version ?? "missing"]);

const version = read("core/Cargo.toml").match(/^version = "(.+)"/m)[1];
add("core/Cargo.lock", read("core/Cargo.lock").match(/name = "diff_fusion"\nversion = "(.+)"/)?.[1]);
add("sdk/typescript/package.json", JSON.parse(read("sdk/typescript/package.json")).version);
const lock = JSON.parse(read("sdk/typescript/package-lock.json"));
add("sdk/typescript/package-lock.json", lock.version);
add("sdk/typescript/package-lock.json (root package)", lock.packages[""].version);
add("CHANGELOG.md (first entry)", read("CHANGELOG.md").match(/^## (\S+)/m)?.[1]);

const RUST = /diff-fusion\.git"(?:, tag = "v([^"]+)")?/g;
const TS = /npm install \S*diff-fusion(?:\/releases\/download\/v([^/\s]+)\/diff-fusion-ts-\1\.tgz)?(?=[\s`])/g;
const GO = /go get github\.com\/zdirnecamlcs96\/diff-fusion\/sdk\/golang(?:\/kernel)?(?:@v([^\s`]+))?/g;
const docs = {
  "README.md": [RUST],
  "docs/getting-started.md": [RUST, TS, GO],
  "docs/index.md": [RUST, TS, GO],
  "docs/sdks/index.md": [TS, GO],
  "docs/sdks/rust.md": [RUST],
  "docs/sdks/typescript.md": [TS],
  "docs/sdks/go.md": [GO],
  "sdk/typescript/README.md": [TS],
  "sdk/golang/README.md": [GO],
};
for (const [path, patterns] of Object.entries(docs)) {
  for (const pattern of patterns) {
    const matches = [...read(path).matchAll(pattern)];
    if (matches.length === 0) add(`${path} (install command)`);
    for (const m of matches) add(`${path}: ${m[0]}`, m[1]);
  }
}
if (process.argv[2]) add("release tag", process.argv[2].replace(/^v/, ""));

const wrong = found.filter(([, v]) => v !== version);
for (const [where, v] of wrong) console.error(`${where}: ${v}, expected ${version}`);
if (wrong.length > 0) process.exit(1);
console.log(`All SDKs are at ${version}`);
