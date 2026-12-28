# AGENTS.md

## What this project is

diff-fusion reconciles two authoritative systems with a three-way diff and per-field merge policies.
The kernel is Rust, delivered to TypeScript and Go as WebAssembly.

## Repository map

- `core/`: Rust crate with the kernel and the full library.
  - `core/src/`: `domain`, `application`, `ports`, `adapters`, `drivers`.
  - `core/examples/`: runnable examples, golden vector and schema generators, benchmark runners.
  - `core/tests/`: Rust tests.
  - `core/crates/observe/`: companion crate with an HTTP observer.
- `sdk/typescript/`: TypeScript package with its own application layer.
  - `sdk/typescript/wasm/`: committed wasm-bindgen build of the kernel.
  - `sdk/typescript/src/generated/`: code generated from `spec/schema/`.
- `sdk/golang/`: Go module, kernel only.
  - `sdk/golang/kernel/`: Go wrapper and the committed `diff_fusion.wasm`.
  - `sdk/golang/examples/`: application-layer examples.
- `spec/`: cross-language contract.
  - `spec/schema/`: JSON Schemas for the wire shapes.
  - `spec/vectors/`: golden vectors.
  - `spec/scenarios/`: scenarios run by the Rust and TypeScript orchestrators.
  - `spec/fixtures/`: Ion store fixtures.
  - `spec/tla/`: TLA+ models checked with TLC. `spec/tla/README.md` lists them.
- `scripts/`: wasm builds, version check, benchmark gates, TLC runner, site generators.
- `docs/`: documentation site sources.
- `.github/workflows/`: CI, benchmarks, TLA+, site deploy, release.

## Source-of-truth rules

- Rust is the source of truth for the kernel. Change merge semantics in `core/`, not in an SDK.
- In TypeScript, only `sdk/typescript/src/kernel.ts` touches the wasm module.
- Do not reintroduce native TypeScript copies of kernel functions.
- `sdk/typescript/src/application/policy/invariants.ts` is deliberately not kernel-backed.
- Golden vectors are produced only by the Rust generators. TypeScript and Go read them; they never generate their own.
- Do not edit `spec/schema/*.json` or `sdk/typescript/src/generated/*.ts` by hand. Both are generated.
- The `.wasm` files under `sdk/` are build output. Rebuild them with the scripts.
- Root `ARCHITECTURE.md`, `ROADMAP.md` and `CONTRIBUTING.md` are the originals. Their copies in `docs/reference/` are generated and ignored by git.
- Inner layers must not import from outer layers (`ARCHITECTURE.md`, section 3); the existing exceptions are `core/src/ports/escalation.rs` and `core/src/ports/policy_store.rs`, which import from `application::policy`.

## Commands

Rust, from `core/`:

```bash
cargo test
cargo test --features ion --test ion_store_tests
cargo clippy --all-targets
cargo build --release
```

TypeScript, from `sdk/typescript/`:

```bash
npm ci
npm run lint
npm test
```

Go, from `sdk/golang/`:

```bash
go test ./...
```

From the repository root:

```bash
node scripts/check-versions.mjs
cargo install wasm-bindgen-cli --version 0.2.100
./scripts/build-wasm.sh
./scripts/build-wasm-wasip1.sh
./scripts/tlc.sh spec/tla/<name>.cfg
make docs
make docs-stop
```

- `cargo test` must report 0 failed and 0 ignored. `cargo clippy --all-targets` must report 0 warnings.
- The tree is not rustfmt-clean and CI does not check formatting. Do not run `cargo fmt` on the whole crate; format only the code you change.
- The wasm builds need rustup-managed `cargo` with the `wasm32-unknown-unknown` and `wasm32-wasip1` targets.
- `scripts/tlc.sh` and `make docs` run containers. `scripts/tlc.sh` takes podman or docker; the `Makefile` uses podman.

## After changing each area

- Kernel behavior in `core/`: regenerate the affected vectors and schemas, rebuild both wasm artifacts, then run the Rust, TypeScript and Go tests. Each generator in `core/examples/gen_*.rs` shows its command in its header comment.
- Wire types: regenerate `spec/schema/` with `cargo run --example gen_schema --features schema-gen` in `core/`, then run the `gen:wire-schemas` script from `sdk/typescript/package.json`.
- A vector count: update the count assertions in the tests of every runtime that reads the file.
- The sync cycle, the compare-and-swap commit or the batch lease: update the models in `spec/tla/` in the same pull request.
- Orchestrator behavior: keep Rust and TypeScript producing the same results for `spec/scenarios/`.
- A public API: add tests and update the docs.
- A version: follow the Releases section of `CONTRIBUTING.md`. All SDKs share one version.
- Docs pages: preview with `make docs`.

## Documentation map

- [README.md](README.md): overview and Rust quick start.
- [ARCHITECTURE.md](ARCHITECTURE.md): layers, data flow, extension points, invariants.
- [CONTRIBUTING.md](CONTRIBUTING.md): code style, tests, commits, releases.
- [ROADMAP.md](ROADMAP.md): scope and status.
- [CHANGELOG.md](CHANGELOG.md): changes and migration notes.
- [docs/concepts.md](docs/concepts.md): vocabulary, sync state, policies, batch runs.
- [docs/getting-started.md](docs/getting-started.md): install and first use.
- [docs/guides/](docs/guides/index.md): two-way sync and adapter guides.
- [docs/sdks/](docs/sdks/index.md): per-language SDK pages.
- [docs/reference/spec.md](docs/reference/spec.md): schemas and golden vectors.
- [spec/tla/README.md](spec/tla/README.md): models and design findings.
- [docs/llms.txt](docs/llms.txt): link index for users of the library.

## Things that will break CI

- Version mismatch between manifests, lockfiles, `CHANGELOG.md` and the install commands in the docs.
- A failing test in Rust, TypeScript or Go, or a TypeScript lint error.
- Kernel changes without matching vectors. The TypeScript and Go suites also run against freshly built wasm.
- Stale files in `sdk/typescript/src/generated/`; a drift test compares them with `spec/schema/`.
- A TLC config that no longer gets its expected result.
- A benchmark gate: more API calls per record, duplicate records, or records not converged after the second run.
