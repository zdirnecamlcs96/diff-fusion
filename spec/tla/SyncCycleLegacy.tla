--------------------------- MODULE SyncCycleLegacy ---------------------------
(***************************************************************************)
(* The cycle before version 0.2 (core/src/application/                    *)
(* orchestrator.rs): one shared ancestor, advanced only after every push  *)
(* succeeds. A single Additive counter is enough to show the bug.          *)
(*                                                                         *)
(* Expected result: NoDoubleApply is VIOLATED with the 10 -> 18 trace from *)
(* ancestor 10, A +2, B +3, push A ok, push B fails, retry.                *)
(***************************************************************************)
EXTENDS Integers, TLC

CONSTANTS
    Runners,    \* sync runners
    InitC,      \* initial counter value
    Deltas,     \* sizes of a single user edit
    MaxEdits,   \* user edits per side
    MaxFail     \* injected push failures, total

Sides == {"A", "B"}

VARIABLES
    sys,      \* sys[s]: [c, ver]
    anc,      \* the shared ancestor
    pc, rd, merged,
    edits, fails,
    delta     \* ghost: sum of every user delta

vars == <<sys, anc, pc, rd, merged, edits, fails, delta>>

Init ==
    /\ sys = [s \in Sides |-> [c |-> InitC, ver |-> 0]]
    /\ anc = InitC
    /\ pc = [r \in Runners |-> "idle"]
    /\ rd = [r \in Runners |-> [s \in Sides |-> [c |-> InitC, ver |-> 0]]]
    /\ merged = [r \in Runners |-> InitC]
    /\ edits = [s \in Sides |-> 0]
    /\ fails = 0
    /\ delta = 0

\* Read A, then B (the orchestrator's `prepare`).
ReadA(r) ==
    /\ pc[r] = "idle"
    /\ rd' = [rd EXCEPT ![r]["A"] = sys["A"]]
    /\ pc' = [pc EXCEPT ![r] = "readB"]
    /\ UNCHANGED <<sys, anc, merged, edits, fails, delta>>

ReadB(r) ==
    /\ pc[r] = "readB"
    /\ rd' = [rd EXCEPT ![r]["B"] = sys["B"]]
    /\ pc' = [pc EXCEPT ![r] = "decide"]
    /\ UNCHANGED <<sys, anc, merged, edits, fails, delta>>

\* Additive: anc + (a - anc) + (b - anc). No change on either side -> NoOp.
Decide(r) ==
    /\ pc[r] = "decide"
    /\ LET a == rd[r]["A"].c
           b == rd[r]["B"].c
       IN  IF a = anc /\ b = anc
           THEN /\ pc' = [pc EXCEPT ![r] = "idle"]
                /\ UNCHANGED merged
           ELSE /\ merged' = [merged EXCEPT ![r] = anc + (a - anc) + (b - anc)]
                /\ pc' = [pc EXCEPT ![r] = "pushA"]
    /\ UNCHANGED <<sys, anc, rd, edits, fails, delta>>

\* Push to a stale side with its read version. A failure aborts the cycle
\* and leaves the ancestor frozen.
Push(r, s, cur, nxt) ==
    /\ pc[r] = cur
    /\ IF merged[r] = rd[r][s].c
       THEN /\ pc' = [pc EXCEPT ![r] = nxt]
            /\ UNCHANGED <<sys, fails>>
       ELSE IF sys[s].ver # rd[r][s].ver
            THEN /\ pc' = [pc EXCEPT ![r] = "idle"]          \* stale write
                 /\ UNCHANGED <<sys, fails>>
            ELSE \/ /\ sys' = [sys EXCEPT ![s] = [c |-> merged[r], ver |-> @.ver + 1]]
                    /\ pc' = [pc EXCEPT ![r] = nxt]
                    /\ UNCHANGED fails
                 \/ /\ fails < MaxFail
                    /\ fails' = fails + 1
                    /\ pc' = [pc EXCEPT ![r] = "idle"]
                    /\ UNCHANGED sys
    /\ UNCHANGED <<anc, rd, merged, edits, delta>>

\* TLA+: CommitAncestor (last, only after both pushes succeeded).
Commit(r) ==
    /\ pc[r] = "commit"
    /\ anc' = merged[r]
    /\ pc' = [pc EXCEPT ![r] = "idle"]
    /\ UNCHANGED <<sys, rd, merged, edits, fails, delta>>

Edit(s) ==
    /\ edits[s] < MaxEdits
    /\ \E d \in Deltas :
         /\ sys' = [sys EXCEPT ![s] = [c |-> @.c + d, ver |-> @.ver + 1]]
         /\ delta' = delta + d
    /\ edits' = [edits EXCEPT ![s] = @ + 1]
    /\ UNCHANGED <<anc, pc, rd, merged, fails>>

Next ==
    \/ \E r \in Runners :
         \/ ReadA(r) \/ ReadB(r) \/ Decide(r)
         \/ Push(r, "A", "pushA", "pushB")
         \/ Push(r, "B", "pushB", "commit")
         \/ Commit(r)
    \/ \E s \in Sides : Edit(s)

Spec == Init /\ [][Next]_vars

Quiet == \A r \in Runners : pc[r] = "idle" /\ \A s \in Sides : sys[s].c = anc

\* Once quiet, the counter holds the initial value plus every user delta once.
NoDoubleApply == Quiet => anc = InitC + delta

\* The documented trace: edits of +2 and +3 (expected 15) settle at 18,
\* because a retry merges the +3 again. SyncCycleLegacy_Trace.cfg expects
\* this to be violated, so TLC prints that exact run.
NotDoubleApplyTrace == ~(Quiet /\ delta = 5 /\ anc = InitC + 8)
==============================================================================
