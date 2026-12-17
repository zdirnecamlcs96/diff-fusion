------------------------------ MODULE CreateLink ------------------------------
(***************************************************************************)
(* Plan § 3.3: create a record on side B without duplicates.               *)
(*                                                                         *)
(* Runs are serial (the lease, BatchLease.tla). A run writes the link row  *)
(* PendingCreateB with compare-and-swap, looks the record up on B by its   *)
(* canonical id, links it if found, and creates it otherwise. A create can *)
(* time out: the run ends, and the request may still land later, even      *)
(* after the next run's lookup.                                            *)
(*                                                                         *)
(*   UniqueExternalId = TRUE   B keys records by the canonical id stored   *)
(*                             in its external-id field, so a late create  *)
(*                             updates the record instead of adding one    *)
(*                             (the adapter requirement)                   *)
(*   UniqueExternalId = FALSE  a late create adds a second record          *)
(***************************************************************************)
EXTENDS Naturals
CONSTANTS UniqueExternalId, MaxSends
VARIABLES
    link,      \* "none" | "pending" | "linked"
    onB,       \* records with this canonical id on B
    inflight,  \* create requests sent that have not landed yet
    sends,     \* create requests sent (bounds the model)
    pc         \* the current run: "idle" | "find" | "create"
vars == <<link, onB, inflight, sends, pc>>

Init ==
    /\ link = "none" /\ onB = 0 /\ inflight = 0 /\ sends = 0 /\ pc = "idle"

Landed(n) == IF UniqueExternalId THEN 1 ELSE n + 1

\* Plan § 3.3 step 1: the link row before any vendor call.
Begin ==
    /\ pc = "idle" /\ link /= "linked"
    /\ link' = "pending"
    /\ pc' = "find"
    /\ UNCHANGED <<onB, inflight, sends>>

\* Step 2: look the record up on B first.
Find ==
    /\ pc = "find"
    /\ IF onB > 0
       THEN /\ link' = "linked" /\ pc' = "idle"
       ELSE /\ pc' = "create" /\ UNCHANGED link
    /\ UNCHANGED <<onB, inflight, sends>>

\* Step 3: the create answers; save B's id and link.
CreateOk ==
    /\ pc = "create" /\ sends < MaxSends
    /\ onB' = Landed(onB)
    /\ link' = "linked"
    /\ sends' = sends + 1
    /\ pc' = "idle"
    /\ UNCHANGED inflight

\* Step 4: the create times out; the run ends with the link still pending.
CreateTimeout ==
    /\ pc = "create" /\ sends < MaxSends
    /\ inflight' = inflight + 1
    /\ sends' = sends + 1
    /\ pc' = "idle"
    /\ UNCHANGED <<link, onB>>

\* A timed-out request lands, at any later time.
Land ==
    /\ inflight > 0
    /\ inflight' = inflight - 1
    /\ onB' = Landed(onB)
    /\ UNCHANGED <<link, sends, pc>>

Next == Begin \/ Find \/ CreateOk \/ CreateTimeout \/ Land
Spec == Init /\ [][Next]_vars

NoDuplicate == onB <= 1
LinkedExists == link = "linked" => onB = 1
===============================================================================
