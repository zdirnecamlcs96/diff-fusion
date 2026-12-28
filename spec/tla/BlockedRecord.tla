---------------------------- MODULE BlockedRecord ----------------------------
(***************************************************************************)
(* A batch run reads the records changed since its cursor plus the retry   *)
(* list of its checkpoint, then advances the cursor. A record whose merge  *)
(* ends in an unresolved conflict is blocked: nothing is written for it.   *)
(*                                                                         *)
(*   Retry = "Requeue"  a blocked record goes on the retry list            *)
(*   Retry = "Forget"   the retry list holds no blocked record             *)
(***************************************************************************)
CONSTANTS Retry, Records
VARIABLES
    changed,    \* records edited after the cursor
    conflict,   \* records whose current content cannot be merged
    retry       \* the checkpoint's retry list
vars == <<changed, conflict, retry>>

Init == changed = {} /\ conflict = {} /\ retry = {}

\* A side edits r. The edit may create a conflict or clear one.
Edit(r) ==
    /\ changed' = changed \cup {r}
    /\ conflict' \in {conflict \cup {r}, conflict \ {r}}
    /\ UNCHANGED retry

Run ==
    LET work == changed \cup retry
    IN /\ retry' = IF Retry = "Requeue" THEN work \cap conflict ELSE {}
       /\ changed' = {}
       /\ UNCHANGED conflict

Next == Run \/ \E r \in Records : Edit(r)
Spec == Init /\ [][Next]_vars

\* The next run reads every record that is still in conflict.
ConflictStaysVisible == conflict \subseteq changed \cup retry
===============================================================================
