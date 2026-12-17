------------------------------ MODULE SyncCycle ------------------------------
(***************************************************************************)
(* The per-side sync-state cycle from plan § 1.2.                          *)
(*                                                                         *)
(* Systems A and B each hold two fields:                                   *)
(*   c  an Additive counter                                                *)
(*   o  a field OwnedBy(A)                                                 *)
(* The store holds agreed, base[A], base[B], pend[A], pend[B] and seq.     *)
(* Runners interleave freely with each other and with user edits. Every   *)
(* push ends ok, failed (did not land) or lost (landed, reported failed). *)
(*                                                                         *)
(* Knobs:                                                                  *)
(*   Capability = "Strong" | "None"   push checks the expected version?    *)
(*   EchoMode   = "Value" | "Key"     how step 2 decides a write landed:   *)
(*       "Value" - plan § 1.2 as written: side X equals pending value      *)
(*       "Key"   - the system reports whether the idempotency key was      *)
(*                 applied; a pending that did not land is kept until it   *)
(*                 provably cannot land (its expected version is gone)     *)
(*   ReadOrder  = "StateFirst" | "StateLast"                               *)
(***************************************************************************)
EXTENDS Integers, FiniteSets, TLC

CONSTANTS
    Runners,
    Capability,
    EchoMode,
    ReadOrder,
    InitC,
    MaxEdits,   \* user edits per side
    MaxFail     \* injected push failures (failed + lost), total

ASSUME /\ Capability \in {"Strong", "None"}
       /\ EchoMode \in {"Value", "Key"}
       /\ ReadOrder \in {"StateFirst", "StateLast"}

Sides == {"A", "B"}
Paths == {"c", "o"}
InitRec == [c |-> InitC, o |-> 0, ver |-> 0, keys |-> {}]
InitVal == [c |-> InitC, o |-> 0]
InitState == [agreed |-> InitVal,
              base   |-> [s \in Sides |-> InitVal],
              pend   |-> [s \in Sides |-> {}],
              seq    |-> 0]

\* Runner steps in read order.
Steps == IF ReadOrder = "StateFirst"
         THEN <<"readS", "readA", "readB">>
         ELSE <<"readA", "readB", "readS">>

VARIABLES
    sys,        \* sys[s] = [c, o, ver, keys]: the record system s holds
    st,         \* the sync-state store
    pc, rd, rs, mine, res, myseq,   \* runner-local
    edits, fails,                   \* bounds
    delta,      \* ghost: sum of every user delta on c
    hist,       \* ghost: hist[s][p] = every value field p ever held on s
    ownerWrite, \* ghost: a runner wrote field o to A
    committed,  \* ghost: every seq a decision commit produced
    dupCommit   \* ghost: two decision commits produced the same seq

vars == <<sys, st, pc, rd, rs, mine, res, myseq, edits, fails, delta, hist,
          ownerWrite, committed, dupCommit>>

Proj(rec) == [p \in Paths |-> rec[p]]
Rebase(base, P) == [p \in Paths |-> IF p \in P.paths THEN P.val[p] ELSE base[p]]

RECURSIVE RebaseAll(_, _)
RebaseAll(base, S) ==
    IF S = {} THEN base
    ELSE LET P == CHOOSE x \in S : \A y \in S : x.key[2] <= y.key[2]
         IN  RebaseAll(Rebase(base, P), S \ {P})

Landed(P, rec) ==
    IF EchoMode = "Key" THEN P.key \in rec.keys
    ELSE \A p \in P.paths : rec[p] = P.val[p]

\* A pending write that has not landed is dropped only when it can never land.
CannotLand(P, rec) ==
    \/ EchoMode = "Value"      \* plan § 1.2 as written: replaced every cycle
    \/ Capability = "None"     \* best effort: nothing proves it is dead
    \/ rec.ver # P.ev          \* Strong: its version check can no longer pass

\* TLA+: EchoCheck (plan § 1.2 step 2)
Echo(s, ss, rec) ==
    LET landed == {P \in ss.pend[s] : Landed(P, rec)}
        dead   == {P \in ss.pend[s] \ landed : CannotLand(P, rec)}
    IN  [base |-> RebaseAll(ss.base[s], landed),
         pend |-> ss.pend[s] \ (landed \cup dead)]

Init ==
    /\ sys = [s \in Sides |-> InitRec]
    /\ st = InitState
    /\ pc = [r \in Runners |-> "idle"]
    /\ rd = [r \in Runners |-> [s \in Sides |-> InitRec]]
    /\ rs = [r \in Runners |-> InitState]
    /\ mine = [r \in Runners |-> [s \in Sides |-> {}]]
    /\ res = [r \in Runners |-> [s \in Sides |-> "none"]]
    /\ myseq = [r \in Runners |-> 0]
    /\ edits = [s \in Sides |-> 0]
    /\ fails = 0
    /\ delta = 0
    /\ hist = [s \in Sides |-> [p \in Paths |-> {InitVal[p]}]]
    /\ ownerWrite = FALSE
    /\ committed = {}
    /\ dupCommit = FALSE

Local == <<mine, res, myseq>>
Ghost == <<edits, fails, delta, hist, ownerWrite, committed, dupCommit>>

\* A runner going idle forgets its snapshot (keeps the state space small;
\* the next cycle re-reads everything anyway).
GoIdle(r) ==
    /\ pc' = [pc EXCEPT ![r] = "idle"]
    /\ rd' = [rd EXCEPT ![r] = [s \in Sides |-> InitRec]]
    /\ rs' = [rs EXCEPT ![r] = InitState]
    /\ mine' = [mine EXCEPT ![r] = [s \in Sides |-> {}]]
    /\ res' = [res EXCEPT ![r] = [s \in Sides |-> "none"]]
    /\ myseq' = [myseq EXCEPT ![r] = 0]

NextPc(r) == IF pc[r] = "idle" THEN Steps[1]
             ELSE IF pc[r] = Steps[1] THEN Steps[2]
             ELSE IF pc[r] = Steps[2] THEN Steps[3]
             ELSE "commit"

\* TLA+: ReadState / ReadA / ReadB (plan § 1.2 step 1)
Begin(r) ==
    /\ pc[r] = "idle"
    /\ pc' = [pc EXCEPT ![r] = Steps[1]]
    /\ UNCHANGED <<sys, st, rd, rs, Local, Ghost>>

Read(r) ==
    /\ pc[r] \in {"readA", "readB", "readS"}
    /\ CASE pc[r] = "readA" -> rd' = [rd EXCEPT ![r]["A"] = sys["A"]] /\ UNCHANGED rs
         [] pc[r] = "readB" -> rd' = [rd EXCEPT ![r]["B"] = sys["B"]] /\ UNCHANGED rs
         [] pc[r] = "readS" -> rs' = [rs EXCEPT ![r] = st] /\ UNCHANGED rd
    /\ pc' = [pc EXCEPT ![r] = NextPc(r)]
    /\ UNCHANGED <<sys, st, Local, Ghost>>

\* TLA+: CommitDecision (plan § 1.2 steps 2-4, CAS from § 1.3)
Commit(r) ==
    /\ pc[r] = "commit"
    /\ LET ss == rs[r]
           ra == rd[r]["A"]
           rb == rd[r]["B"]
           eA == Echo("A", ss, ra)
           eB == Echo("B", ss, rb)
           an == [c |-> ss.agreed.c + (ra.c - eA.base.c) + (rb.c - eB.base.c),
                  o |-> IF ra.o # eA.base.o THEN ra.o ELSE ss.agreed.o]
           n  == ss.seq + 1
           New(s, rec) ==
               LET ps == {p \in Paths : rec[p] # an[p]}
               IN  IF ps = {} THEN {}
                   ELSE {[key |-> <<s, n>>, paths |-> ps, val |-> an, ev |-> rec.ver]}
           newA == New("A", ra)
           newB == New("B", rb)
           ns == [agreed |-> an,
                  base   |-> [A |-> Proj(ra), B |-> Proj(rb)],
                  pend   |-> [A |-> eA.pend \cup newA, B |-> eB.pend \cup newB],
                  seq    |-> n]
       IN  IF \/ st.seq # ss.seq                      \* lost the CAS
              \/ /\ ns.agreed = ss.agreed             \* nothing to write
                 /\ ns.base = ss.base
                 /\ ns.pend = ss.pend
           THEN /\ GoIdle(r)
                /\ UNCHANGED <<st, committed, dupCommit>>
           ELSE /\ st' = ns
                /\ mine' = [mine EXCEPT ![r] = [A |-> newA, B |-> newB]]
                /\ res' = [res EXCEPT ![r] = [s \in Sides |-> "none"]]
                /\ myseq' = [myseq EXCEPT ![r] = n]
                /\ committed' = committed \cup {n}
                /\ dupCommit' = (dupCommit \/ n \in committed)
                /\ pc' = [pc EXCEPT ![r] = "pushA"]
                /\ UNCHANGED <<rd, rs>>
    /\ UNCHANGED <<sys, edits, fails, delta, hist, ownerWrite>>

\* TLA+: PushA / PushB (plan § 1.2 step 5, patches from § 1.6)
Push(r, s, nxt) ==
    /\ pc[r] = IF s = "A" THEN "pushA" ELSE "pushB"
    /\ pc' = [pc EXCEPT ![r] = nxt]
    /\ IF mine[r][s] = {}
       THEN UNCHANGED <<sys, res, fails, hist, ownerWrite>>
       ELSE LET P   == CHOOSE x \in mine[r][s] : TRUE
                rec == sys[s]
                landedRec == [c    |-> IF "c" \in P.paths THEN P.val.c ELSE rec.c,
                              o    |-> IF "o" \in P.paths THEN P.val.o ELSE rec.o,
                              ver  |-> rec.ver + 1,
                              keys |-> rec.keys \cup {P.key}]
                Land == /\ sys' = [sys EXCEPT ![s] = landedRec]
                        /\ hist' = [hist EXCEPT ![s] =
                                      [p \in Paths |-> hist[s][p] \cup {landedRec[p]}]]
                        /\ ownerWrite' = (ownerWrite \/ (s = "A" /\ "o" \in P.paths))
                NoLand == UNCHANGED <<sys, hist, ownerWrite>>
                Report(x) == res' = [res EXCEPT ![r][s] = x]
            IN  IF Capability = "Strong" /\ rec.ver # P.ev
                THEN NoLand /\ Report("fail") /\ UNCHANGED fails      \* stale write
                ELSE \/ Land /\ Report("ok") /\ UNCHANGED fails
                     \/ /\ fails < MaxFail                          \* failed
                        /\ fails' = fails + 1
                        /\ NoLand /\ Report("fail")
                     \/ /\ fails < MaxFail                          \* lost response
                        /\ fails' = fails + 1
                        /\ Land /\ Report("fail")
    /\ UNCHANGED <<st, rd, rs, mine, myseq, edits, delta, committed, dupCommit>>

\* TLA+: Confirm (plan § 1.2 step 6): base_x = confirmed value, clear pending_x.
Confirm(r) ==
    /\ pc[r] = "confirm"
    /\ GoIdle(r)
    /\ LET ok == {s \in Sides : res[r][s] = "ok"}
       IN  IF ok # {} /\ st.seq = myseq[r]
           THEN st' = [st EXCEPT
                   !.base = [s \in Sides |-> IF s \in ok THEN RebaseAll(st.base[s], mine[r][s])
                                             ELSE st.base[s]],
                   !.pend = [s \in Sides |-> IF s \in ok THEN st.pend[s] \ mine[r][s]
                                             ELSE st.pend[s]],
                   !.seq  = st.seq + 1]
           ELSE UNCHANGED st
    /\ UNCHANGED <<sys, Ghost>>

EditC(s) ==
    /\ edits[s] < MaxEdits
    /\ sys' = [sys EXCEPT ![s].c = @ + 1, ![s].ver = @ + 1]
    /\ hist' = [hist EXCEPT ![s]["c"] = @ \cup {sys[s].c + 1}]
    /\ edits' = [edits EXCEPT ![s] = @ + 1]
    /\ delta' = delta + 1
    /\ UNCHANGED <<st, pc, rd, rs, Local, fails, ownerWrite, committed, dupCommit>>

\* Only the owner (A) edits o.
EditO ==
    /\ edits["A"] < MaxEdits
    /\ sys' = [sys EXCEPT !["A"].o = @ + 1, !["A"].ver = @ + 1]
    /\ hist' = [hist EXCEPT !["A"]["o"] = @ \cup {sys["A"].o + 1}]
    /\ edits' = [edits EXCEPT !["A"] = @ + 1]
    /\ UNCHANGED <<st, pc, rd, rs, Local, fails, delta, ownerWrite, committed, dupCommit>>

RunnerStep(r) ==
    \/ Begin(r) \/ Read(r) \/ Commit(r)
    \/ Push(r, "A", "pushB") \/ Push(r, "B", "confirm")
    \/ Confirm(r)

Next ==
    \/ \E r \in Runners : RunnerStep(r)
    \/ \E s \in Sides : EditC(s)
    \/ EditO

Spec == Init /\ [][Next]_vars /\ \A r \in Runners : WF_vars(RunnerStep(r))

-----------------------------------------------------------------------------
Converged ==
    \A s \in Sides :
        /\ Proj(sys[s]) = st.agreed
        /\ st.base[s] = Proj(sys[s])
        /\ st.pend[s] = {}

Quiet == Converged /\ \A r \in Runners : pc[r] = "idle"

\* Once quiet, the counter holds the initial value plus every user delta,
\* each counted exactly once (no double apply, no lost update).
NoDoubleApply == Quiet => st.agreed.c = InitC + delta

\* A runner never writes the OwnedBy(A) field to A.
NoLostOwnerEdit == ~ownerWrite

\* Every base value was really held by that system at some point.
HonestBase == \A s \in Sides, p \in Paths : st.base[s][p] \in hist[s][p]

\* At most one decision commit per seq.
SingleCommitter == ~dupCommit

\* State constraint for Capability = "None": without version checks two
\* runners can overwrite each other indefinitely, so versions are unbounded.
SmallVersions == \A s \in Sides : sys[s].ver <= 6

\* Once edits and failures stop, both sides converge on agreed.
EventuallyConverged == <>[]Converged
==============================================================================
