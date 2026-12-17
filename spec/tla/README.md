# TLA+ models of the sync protocol

Plan Phase 0. These models check the sync cycle (plan § 1.2) and the batch
lease (§ 3.4) before the code changes, so a race shows up as a TLC trace,
not as corrupted data.

Run every config (TLC runs in a container; needs podman or docker):

```bash
scripts/tlc.sh                          # all configs
scripts/tlc.sh spec/tla/SyncCycle.cfg   # one config
```

A config whose first line is `\* EXPECT-VIOLATION: <Name>` passes only when
TLC finds that violation. CI (`.github/workflows/tla.yml`) runs every small
config in one job on PRs; `SyncCycle_Deep` and `SyncCycle_NoneOwner` (minutes
each) run weekly and on manual dispatch.

## Models

| File | Models |
| --- | --- |
| `SyncCycleLegacy.tla` | The cycle on `dev` before § 1.2: one ancestor, advanced after every push succeeds |
| `SyncCycle.tla` | The § 1.2 cycle: `agreed`, per-side `base`, per-side `pending`, `seq`; an Additive field `c` and an `OwnedBy(A)` field `o` |
| `BatchLease.tla` | § 3.4 lease with fencing tokens; runners may pause and lose the lease |
| `CreateLink.tla` | § 3.3 create without duplicates: `PendingCreateB` link row, lookup on B, create; a timed-out create may land after the next lookup |

`SyncCycle.tla` knobs: `Capability` (`Strong` = a push checks the expected
version, `None` = it does not), `EchoMode` (how the cycle decides a pending
write landed) and `ReadOrder` (whether the state is read before or after A
and B).

## Results

Times are from TLC in the `eclipse-temurin:17-jre` container (6 CPUs).

| Config | Expectation | Result | States | Time |
| --- | --- | --- | --- | --- |
| `SyncCycle` | all properties hold, incl. liveness (2 runners, 1 edit/side, 1 failure) | holds | 359,430 | 17 s |
| `SyncCycle_Deep` | invariants hold (1 runner, 3 edits/side, 2 failures) | holds | 12,086,112 | 3 min |
| `SyncCycle_NoneOwner` | `NoLostOwnerEdit`, `HonestBase`, `SingleCommitter` hold without conditional writes | holds | 20,266,406 | 5 min 41 s |
| `SyncCycleLegacy` | `NoDoubleApply` violated | violated (shortest trace: 10 → 17, B's +2 merged twice) | 507 | < 1 s |
| `SyncCycleLegacy_Trace` | `NotPlanTrace` violated: the plan's 10 → 15 → 18 run (+2, +3, then +3 again) | violated: 10 → 18 trace | — | < 1 s |
| `SyncCycle_EchoValue` | `NoDoubleApply` violated (§ 0.3 suspected gap) | violated | — | < 1 s |
| `SyncCycle_None` | `NoDoubleApply` violated (shared Additive without conditional writes) | violated | — | < 1 s |
| `SyncCycle_StateLast` | `NoDoubleApply` violated | violated | — | < 1 s |
| `BatchLease` | `SingleCommitter`, `TokensIncrease` hold (3 runners) | holds | 48,340 | < 1 s |
| `BatchLease_HighestSeen` | `SingleCommitter` violated | violated | — | < 1 s |
| `CreateLink` | `NoDuplicate`, `LinkedExists` hold (B keys records by a unique external id) | holds | 36 | < 1 s |
| `CreateLink_NoUniqueId` | `NoDuplicate` violated: a late create adds a second record | violated | — | < 1 s |

Bounds differ from plan § 0.4 (2 runners × 3 edits × 2 failures in one
config). That configuration passed 13M states with no violation but did
not finish in 9 minutes, so it is split into `SyncCycle` (concurrency) and
`SyncCycle_Deep` (edit/failure depth).

## Findings that change plan § 1.2

1. **The echo check must not compare values (§ 0.3 gap confirmed).**
   `SyncCycle_EchoValue`: a push to B fails, then a user sets B to exactly
   the pending value. "B equals `pending_b.value`" is read as "our write
   landed", and the user's delta is lost (`agreed.c = 1`, user deltas = 2).
   The model that passes (`EchoMode = "Key"`) decides "landed" by asking
   the system whether the pending write's idempotency key was applied.
2. **A pending write that did not land stays pending until it provably
   cannot land.** With two runners, a write committed by one runner can
   land after another runner already replaced it. The passing model keeps
   such writes in a per-side set and drops one only when the side's version
   has moved past its `expect_version` (so a Strong system will reject it).
3. **Rebase only the pushed paths.** On echo or confirm, `base_x` takes the
   pushed value for the patched paths only; other paths keep their base.
4. **Read the state first, then A and B** (`SyncCycle_StateLast`).
   Otherwise a concurrent commit between the reads and the state read makes
   the CAS pass on stale data.
5. **Fencing compares against the current lease token**
   (`BatchLease_HighestSeen`). Checking "token ≥ highest token any commit
   used" lets a runner whose lease expired commit before the new holder's
   first commit.
6. **`Capability = None` is best effort.** Shared Additive fields lose
   updates (`SyncCycle_None`), and two runners can overwrite each other
   indefinitely, so `SyncCycle_NoneOwner` needs a version bound
   (`SmallVersions`). Owner fields are still never written to their owner.
