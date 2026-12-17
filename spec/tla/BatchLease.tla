------------------------------ MODULE BatchLease ------------------------------
(***************************************************************************)
(* Plan § 3.4: one batch runner per entity type, enforced by a lease with  *)
(* fencing tokens. A runner may pause at any point; its lease may expire  *)
(* meanwhile and another runner may take over. Every store commit is a    *)
(* compare-and-swap on seq that also checks the runner's fencing token.   *)
(*                                                                         *)
(*   FenceCheck = "Current"     the token must equal the store's current   *)
(*                              lease token (the design)                   *)
(*   FenceCheck = "HighestSeen" the token must be >= the highest token any *)
(*                              commit used (a common shortcut; unsafe)    *)
(***************************************************************************)
EXTENDS Integers, FiniteSets, TLC

CONSTANTS Runners, FenceCheck, MaxTokens

ASSUME FenceCheck \in {"Current", "HighestSeen"}

VARIABLES
    lease,     \* [tok, live]: the store's lease row
    seq,       \* the store's seq
    fence,     \* highest token any commit used
    pc, tok, rseq,
    commits    \* ghost: <<seq, runner, token, latestTokenAtCommit>>

vars == <<lease, seq, fence, pc, tok, rseq, commits>>

Init ==
    /\ lease = [tok |-> 0, live |-> FALSE]
    /\ seq = 0
    /\ fence = 0
    /\ pc = [r \in Runners |-> "idle"]
    /\ tok = [r \in Runners |-> 0]
    /\ rseq = [r \in Runners |-> 0]
    /\ commits = {}

\* TLA+: AcquireLease. A runner that finds a live lease exits without writing.
Acquire(r) ==
    /\ pc[r] = "idle"
    /\ lease.tok < MaxTokens
    /\ IF lease.live
       THEN UNCHANGED <<lease, pc, tok>>
       ELSE /\ lease' = [tok |-> lease.tok + 1, live |-> TRUE]
            /\ tok' = [tok EXCEPT ![r] = lease.tok + 1]
            /\ pc' = [pc EXCEPT ![r] = "read"]
    /\ UNCHANGED <<seq, fence, rseq, commits>>

Read(r) ==
    /\ pc[r] = "read"
    /\ rseq' = [rseq EXCEPT ![r] = seq]
    /\ pc' = [pc EXCEPT ![r] = "commit"]
    /\ UNCHANGED <<lease, seq, fence, tok, commits>>

FenceOk(r) ==
    IF FenceCheck = "Current" THEN lease.live /\ tok[r] = lease.tok
    ELSE tok[r] >= fence

\* TLA+: CommitDecision (CAS on seq + fencing token)
Commit(r) ==
    /\ pc[r] = "commit"
    /\ IF seq = rseq[r] /\ FenceOk(r)
       THEN /\ seq' = seq + 1
            /\ fence' = IF tok[r] > fence THEN tok[r] ELSE fence
            /\ commits' = commits \cup {<<seq + 1, r, tok[r], lease.tok>>}
       ELSE UNCHANGED <<seq, fence, commits>>
    /\ pc' = [pc EXCEPT ![r] = "release"]
    /\ UNCHANGED <<lease, tok, rseq>>

Release(r) ==
    /\ pc[r] = "release"
    /\ lease' = IF lease.tok = tok[r] THEN [lease EXCEPT !.live = FALSE] ELSE lease
    /\ pc' = [pc EXCEPT ![r] = "idle"]
    /\ UNCHANGED <<seq, fence, tok, rseq, commits>>

\* The holder paused past its TTL.
Expire ==
    /\ lease.live
    /\ lease' = [lease EXCEPT !.live = FALSE]
    /\ UNCHANGED <<seq, fence, pc, tok, rseq, commits>>

Next ==
    \/ \E r \in Runners : Acquire(r) \/ Read(r) \/ Commit(r) \/ Release(r)
    \/ Expire

Spec == Init /\ [][Next]_vars

\* At most one commit per seq, and no commit with a token that is not the
\* newest one the store has issued.
SingleCommitter ==
    /\ \A x, y \in commits : x[1] = y[1] => x = y
    /\ \A x \in commits : x[3] = x[4]

\* Fencing tokens strictly increase.
TokensIncrease == lease.tok >= fence
===============================================================================
