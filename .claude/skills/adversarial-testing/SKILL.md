---
name: adversarial-testing
description: Adversarial testing, also called a break-it review. Use when reviewing, testing or releasing code where a wrong result can lose or corrupt data, such as merge, sync or diff logic. Tries to break it with real data before calling it safe.
---

# Adversarial testing

Review as an outsider whose job is to find the input that breaks the code. Passing tests only show that the cases someone thought of work.

## How to think

1. **Start from the real world, not the code.** Ask what users do: insert a line on top, delete one, retry, edit on both sides, send null. Then see what the code does with it.
2. **Write the expected result first.** Decide what a person would expect before you run it, so the code's answer doesn't become the right answer.
3. **Question every assumption.** For each ID, order, default and flag, ask: what if it changes, repeats, is missing or is null? Example: a line number used as an ID shifts when a row is inserted.
4. **Fear silent failures most.** Rank lost data with no error above conflicts, crashes and slowness.
5. **Name rules that must always hold, then test them with random data.** Examples: no row disappears without a conflict; both sides end up equal; a second sync with no edits writes nothing.
6. **Try to prove yourself wrong.** Treat each suspected bug as a guess until a small test fails. Check whether docs or tests say it is intended.
7. **After a fix, attack the fix.** Ask what is next to it. If one side inserting a row works, try both sides inserting one.
8. **Compare with the old version.** Run the same test on both, to tell a new bug from an old one.

## How to work

- Review in a fresh session or subagent that did not write the code. Give it the diff and the goal, not the author's reasoning.
- Reduce each failure to the smallest input that shows it, with readable data.
- Run the case through the real entry point too (SDK, full cycle), not only the inner function.
- Fix the cause, not the one test case.
- Measure speed before and after on the same machine. Never guess it.

## In this repo

- **Try every strategy.** Run each case with `Escalate`, `PreferA`, `PreferB` and `Union`, flat and `nested`. A rule that holds for `Escalate` proves nothing about the others.
- **Try both kinds of identity:** a business key (`sku`) and a position (`line`).
- **Fast probe:** `require("./sdk/typescript/wasm/diff_fusion.js").decide_batch(items, policies, ctx)`, all JSON strings. Get an older version's wasm with `git show <tag>:sdk/typescript/wasm/<file>`.
- **Extend what exists:** `core/tests/keyed_array_exhaustive_tests.rs` (every small case), `core/tests/keyed_array_sync_tests.rs` (random edits, pushes and a second sync), `spec/tla/RowMatch.tla` (matching rules).
- **A new test must fail without the fix.** Put the bug back in a copy and check.
- **Known open problems** are listed in the newest file in `docs/superpowers/specs/`. Retest them, but don't report them as new.

## How to report

- First line: safe or not, and the worst open problem.
- For each bug: input, expected, actual, and whether it is new or old.
- Separate what you ran from what you only read, and say what you did not check.
- If you missed something earlier, say so.
