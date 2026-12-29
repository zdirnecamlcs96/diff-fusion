# TLA+ models of the sync protocol

These models check the sync cycle, the batch
lease, the batch retry list, state transitions, the ownership of a
replaced object, and the row matching and element merge of a keyed array before the code
changes, so a race or a wrong merge shows
up as a TLC trace, not as corrupted data.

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
| `SyncCycleLegacy.tla` | The cycle before 0.2: one ancestor, advanced after every push succeeds |
| `SyncCycle.tla` | The current cycle: `agreed`, per-side `base`, per-side `pending`, `seq`; an Additive field `c` and an `OwnedBy(A)` field `o` |
| `BatchLease.tla` | Batch lease with fencing tokens; runners may pause and lose the lease |
| `CreateLink.tla` | Create without duplicates: `PendingCreateB` link row, lookup on B, create; a timed-out create may land after the next lookup |
| `Transitions.tla` | Accept an enum state change of which only the start and end states are seen |
| `BlockedRecord.tla` | Batch cursor and retry list for a record blocked by an unresolved conflict |
| `Ownership.tla` | One object with two fields, owned by A: a wildcard policy entry, and a diff that folds changes inside a replaced object |
| `ElementMerge.tla` | One row of a keyed array that both sides changed in different ways, merged field by field with `Union` |
| `FirstCycle.tla` | A keyed array from the first cycle on: a first cycle keeps every row, a later one reads a missing row as removed |
| `RowMatch.tla` | Matching the rows of a keyed array to the agreed rows by anchor, then by identity, when rows are inserted, renumbered or split |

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
| `SyncCycleLegacy_Trace` | `NotDoubleApplyTrace` violated: the 10 → 15 → 18 run (+2, +3, then +3 again) | violated: 10 → 18 trace | — | < 1 s |
| `SyncCycle_EchoValue` | `NoDoubleApply` violated (echo check by value) | violated | — | < 1 s |
| `SyncCycle_None` | `NoDoubleApply` violated (shared Additive without conditional writes) | violated | — | < 1 s |
| `SyncCycle_StateLast` | `NoDoubleApply` violated | violated | — | < 1 s |
| `BatchLease` | `SingleCommitter`, `TokensIncrease` hold (3 runners) | holds | 48,340 | < 1 s |
| `BatchLease_HighestSeen` | `SingleCommitter` violated | violated | — | < 1 s |
| `CreateLink` | `NoDuplicate`, `LinkedExists` hold (B keys records by a unique external id) | holds | 36 | < 1 s |
| `CreateLink_NoUniqueId` | `NoDuplicate` violated: a late create adds a second record | violated | — | < 1 s |
| `Transitions` | `LegalHistoryAccepted`, `UnreachableRejected` hold (every start/end pair declared) | holds | 40 | 1 s |
| `Transitions_SingleMoves` | `LegalHistoryAccepted` violated (only the single moves declared) | violated | — | 1 s |
| `BlockedRecord` | `ConflictStaysVisible` holds | holds | 36 | < 1 s |
| `BlockedRecord_Forget` | `ConflictStaysVisible` violated | violated | — | < 1 s |
| `Ownership` | `NonOwnerNeverWins`, `OwnerRemovalStands` hold | holds | 32 | < 1 s |
| `Ownership_NoWildcard` | `NonOwnerNeverWins` violated (an entry on the object alone) | violated | — | < 1 s |
| `Ownership_NoFold` | `OwnerRemovalStands` violated (a field resolved apart from its object) | violated | — | < 1 s |
| `ElementMerge` | `NoLostEdit`, `WinnerOnClash`, `UntouchedStays` hold (every combination of 2 fields in which both sides changed the row in different ways) | holds | 1,008 | < 1 s |
| `ElementMerge_Layered` | `NoLostEdit` violated (whole sides laid over the agreed row) | violated | — | < 1 s |
| `ElementMerge_AbsentRemoves` | `UntouchedStays` violated (a field a side does not hold read as removed) | violated | — | < 1 s |
| `FirstCycle` | `RemovalStands` holds (2 rows, a first cycle always stores the state) | holds | 37 | < 1 s |
| `FirstCycle_OnChange` | `RemovalStands` violated (a first cycle of equal sides stores nothing) | violated | — | < 1 s |
| `RowMatch` | `RowsKept`, `OneRowPerLine`, `OneSideMerges` hold (every agreed array and pair of sides with 2 lines, 2 refs, 2 values) | holds | 117,649 | 11 s (host JVM, 2 workers) |
| `RowMatch_KeyTaken` | `RowsKept` violated (a new row and a moved row share one key) | violated | — | seconds |
| `RowMatch_OneRef` | `RowsKept` violated (two rows with the ref of one agreed row share one key) | violated | — | seconds |
| `RowMatch_SharedRef` | `OneSideMerges` violated (a ref that agreed rows share matches the last of them) | violated | — | seconds |
| `RowMatch_SameLine` | `OneRowPerLine` violated (a moved row lands on the line of an added row) | violated | — | seconds |
| `RowMatch_BothAdded` | `RowsKept` violated (both sides add a row on one line, one of them is kept) | violated | — | seconds |

The full bounds (2 runners × 3 edits × 2 failures) are not one config.
That configuration passed 13M states with no violation but did
not finish in 9 minutes, so it is split into `SyncCycle` (concurrency) and
`SyncCycle_Deep` (edit/failure depth).

## Design findings

1. **The echo check must not compare values.**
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
7. **Declare every start/end pair one sync can observe**
   (`Transitions_SingleMoves`). The merge sees only where a side started and
   where it ended. A side can make several allowed moves between syncs, so a
   transition list that holds only the single moves rejects a legal history.
8. **Keep a blocked record on the retry list** (`BlockedRecord_Forget`). A
   run advances the cursor past every record it read. A record it could not
   merge is read again only if the checkpoint remembers it or a side edits
   it.
9. **One owner for a whole object takes a wildcard entry and a folded diff.**
   An entry on `supplier` alone leaves its fields to the default owner
   (`Ownership_NoWildcard`). A field resolved apart from the replacement of
   its object rebuilds the object (`Ownership_NoFold`).
10. **`Union` decides each field against the agreed row.** Laying one whole
    row over the other lets an unchanged field overwrite an edit
    (`ElementMerge_Layered`). In a row that both sides changed, a field
    that a side does not hold is not a removal
    (`ElementMerge_AbsentRemoves`).
11. **Two rows never share a key.** The anchor decides first: a row on the
    line of a row that moved away is new (`RowMatch_KeyTaken`), and two rows
    with the anchor of one agreed row are a conflict (`RowMatch_OneRef`). An
    anchor that agreed rows share identifies none of them
    (`RowMatch_SharedRef`), and a result with two rows of one identity is a
    conflict (`RowMatch_SameLine`). Two different rows that both sides added
    are a conflict (`RowMatch_BothAdded`), unless one side owns the rows or
    the policy says that one identity is one row (`on_both_added: "Merge"`). `core/tests/keyed_array_exhaustive_tests.rs`
    checks the same rule against the Rust code.
