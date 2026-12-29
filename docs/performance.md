---
layout: default
title: Performance
nav_order: 4
---

# Performance

Batch runs make a sync much faster because they make far fewer API calls.
One small part of a run, the in-memory merge decision, does not get faster
when it is batched. This page shows both, with the measurements.

![One record at a time compared with a batch run](assets/batch-sync.gif)

## One record at a time compared with a batch run

10,000 records exist in both systems. About 5% are edited on each side, 949
in total. The vendors are simulated: 200 ms per call, at most 10 calls per
second per side, and up to 100 records per call for batch runs.

| | API calls | Simulated time | CPU time |
| --- | --- | --- | --- |
| One at a time, all records | 40,973 | 68 min 18 s | 2.4 s |
| One at a time, only the changed records | 4,769 | 7 min 57 s | 0.45 s |
| **Batch run** | **40** | **4.4 s** | 0.45 s |

After each of the three, both systems hold the same data.

- `Orchestrator.runCycleAt` cannot ask a system what changed. Without your
  own change feed you are in the first row; with one, in the second.
- The one-at-a-time rows run records one after another. Running them in
  parallel helps only up to the rate limit: 40,973 calls at 10 per second
  per side still take about 34 minutes.
- The batch row is a regular run. The first run has no cursor yet, so it
  lists every record.

### Before

Every record costs a lookup and a read on each side, changed or not.

```mermaid
sequenceDiagram
    participant O as Orchestrator
    participant A as System A
    participant B as System B
    loop each of 10,000 records
        O->>A: find 1 record
        O->>B: find 1 record
        O->>A: fetch 1 record
        O->>B: fetch 1 record
        O->>O: diff, merge, save
        opt record changed
            O->>A: write 1 record
            O->>B: write 1 record
        end
    end
    Note over O,B: 40,973 calls, 68 min
```

### Now

The run asks each side what changed, then moves records 100 at a time.

```mermaid
sequenceDiagram
    participant O as BatchOrchestrator
    participant S as State store
    participant A as System A
    participant B as System B
    O->>S: take the lease
    O->>A: list changes since last run (100 per page)
    O->>B: list changes since last run (100 per page)
    O->>A: find and fetch what only B listed (100 per call)
    O->>B: find and fetch what only A listed (100 per call)
    O->>O: diff and merge each record
    O->>S: save all decisions
    O->>A: write changes (100 per call)
    O->>B: write changes (100 per call)
    O->>S: confirm, save cursors, release the lease
    Note over O,B: 40 calls, 4.4 s
```

### What happens when a call fails

Decisions are saved before anything is written to a vendor, so a failed or
lost write is retried without merging the same edit twice.

```mermaid
flowchart LR
    M[Merge] --> C[Save decision<br/>write marked pending]
    C --> W{Write to<br/>the system}
    W -->|ok| D[Clear pending]
    W -->|failed or<br/>timed out| P[Stays pending]
    P --> N[Next run asks:<br/>did my write land?]
    N -->|yes| D
    N -->|no| R[Decide again from<br/>the saved state]
    R --> W
```

## Why the batched merge decision is slower

`decideBatch` (`decide_batch` in Rust) merges many records in one WebAssembly
call. From TypeScript it takes **about 1.5× as long** as one call per record:
0.14 ms per record compared with 0.09 ms. Next to a 200 ms API call, either
is negligible.

1,000 records of 50 fields and 20 line items, 10% edited per side, p50 of 15:

| Stage | One call per record | One `decideBatch` call |
| --- | --- | --- |
| Encode the records as JSON | 18.3 ms | 18.3 ms |
| WebAssembly kernel | 67.1 ms | 84.5 ms |
| Decode the result | 7.5 ms (with the merge) | 4.6 ms |
| Validate the result | included above | 32.0 ms |
| **Total** | **92.8 ms** | **142.5 ms** |
| JSON sent to the kernel | 5.7 MB | 5.7 MB |
| JSON returned | 0.04 MB | 1.28 MB |

Stages are timed separately, so they do not add up exactly to the total.

```mermaid
flowchart TB
    subgraph one["One call per record: 93 ms"]
        direction LR
        a1["Encode<br/>5.7 MB"] --> a2["Kernel<br/>parse, diff"] --> a3["Returns only<br/>the changes<br/>0.04 MB"] --> a4["Merge in<br/>TypeScript"]
    end
    subgraph many["One decideBatch call: 143 ms"]
        direction LR
        b1["Encode<br/>5.7 MB"] --> b2["Kernel<br/>parse, diff, merge,<br/>compare both sides"] --> b3["Returns every full<br/>merged record<br/>1.28 MB"] --> b4["Decode and<br/>validate it all"]
    end
    one ~~~ many
```

1. **Batching saves nothing on input.** Both ways encode and parse the same
   5.7 MB, and that is most of the work. Crossing into WebAssembly 1,000
   times is cheap by comparison.
2. **The batch returns about 34 times more data.** It sends back every full
   merged record, including the 80% or so that did not change. Validating
   that takes 32 ms.
3. **The kernel does more per record.** It also builds the merged record and
   the list of changes for each side.

Inside the kernel (native build, same records, `profile_decide`), parsing
takes 52 ms and deciding 23 ms. A second copy of every parsed record used to
take another 34 ms. It is gone, which cut the WebAssembly time from 114 ms to
84.5 ms and the whole call from 175 ms to 143 ms.

Removing validation as well would only bring the call to about 110 ms, still
slower than 93 ms. So the TypeScript batch run merges record by record. The
Rust batch run calls `decide`, the per-record function behind `decide_batch`,
with no JSON in between.

## Memory

Peak memory of the Rust end-to-end benchmark (10,000 records):

| Scenario | Before | After |
| --- | --- | --- |
| `e2e-steady`, 5% edited per side | 3.4 GB | 1.9 GB |
| `e2e-burst`, 60% edited on both sides | 4.8 GB | 3.1 GB |

A run used to copy every listed record and its saved state several times. It
now reads saved states 1,000 at a time and moves records instead of copying
them. The figures include the benchmark's own in-memory systems and store,
which keep five copies of each record.

## Measure it yourself

Measured on an Apple M2 Pro with Node 24.18. CPU times vary by machine; API
calls and simulated time do not.

```bash
npm --prefix sdk/typescript run bench:profile                # both comparisons
cargo run --release --example profile_decide --manifest-path core/Cargo.toml
cargo run --release --example bench_batch --manifest-path core/Cargo.toml -- e2e-steady
```
