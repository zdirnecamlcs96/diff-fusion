---
name: release-test
description: Use before pushing a release tag of diff-fusion, to compare the release commit with the previous tag in Rust, TypeScript and Go, and after the tag to check the published packages.
---

# Release test

Compare the release commit (NEW) with the previous tag (OLD). Report only: never merge, tag, publish or change non-test code. A pushed tag cannot be moved, so do steps 1 to 7 before it.

Work in a fresh clone. Check out OLD in a second worktree of that clone, with its own `target` folder. Run steps that don't depend on each other in parallel, but run step 6 alone.

1. **Read the change.** List every behavior change in `git diff OLD NEW` and check that `CHANGELOG.md` has it. Run `node scripts/check-versions.mjs`. Read every golden vector whose expected result is new or changed, and check it against its name and the spec: a regenerated vector always agrees with the code.
2. **Run the suites.** `cargo test` and `cargo test --features ion --test ion_store_tests` in `core/`; `npm ci`, `npm run lint`, `npm test` in `sdk/typescript/`; `go test -race ./...` in `sdk/golang/`; `scripts/tlc.sh` for the models that changed.
3. **Rebuild the wasm** with both build scripts. Compare the output of the committed and the rebuilt file on random records. Hashes can differ between compiler versions.
4. **Random syncs.** `SYNC_CASES=1000000 cargo test --release --test keyed_array_sync_tests -- --nocapture` in `core/`. Copy the test file into OLD and run it there too, to separate new bugs from old ones.
5. **Break it.** Follow the `adversarial-testing` skill in a fresh subagent. Then put each bug that this release fixes back into a copy, and check that a test fails.
6. **Speed.** Use the Go kernel: 1,000 records, 50 fields, 20 rows, with 2%, 20% and 100% changed; then one record with 200 and 1,000 rows. Alternate OLD and NEW on one machine. Report the median of 15 runs and the kernel memory. A few percent is noise.
7. **Report** (below), and wait for a decision.
8. **After the tag:** check that `vX.Y.Z` and `sdk/golang/vX.Y.Z` point to one commit. In empty projects, install the TypeScript package, `go get` the kernel and call `kernel.New`, and build a crate that uses the Rust tag. Run one fixed case of this release in each.

## Report

- First line: safe to upgrade, yes or no, and the worst open problem.
- A table: case, expected, actual, new or old bug, ran or only read.
- The smallest JSON input for each failure.
- What was not run.
