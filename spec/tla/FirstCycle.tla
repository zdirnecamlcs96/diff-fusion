----------------------------- MODULE FirstCycle -----------------------------
(***************************************************************************)
(* A keyed array on two sides, from the first cycle on.                    *)
(*                                                                         *)
(* With no stored state a cycle keeps every row: a row only one side has   *)
(* counts as added by that side. With a stored state a row that a side no  *)
(* longer holds was removed by that side. Between cycles a user removes    *)
(* rows on one side.                                                       *)
(*                                                                         *)
(*   Store = "Always"     every cycle stores the rows both sides now hold  *)
(*   Store = "OnChange"   a cycle that finds the sides equal and has no    *)
(*                        stored state stores nothing                      *)
(***************************************************************************)
CONSTANTS Store, None
Rows == {"x", "y"}
VARIABLES
    a, b,     \* the rows each side holds
    stored,   \* None, or the rows both sides held after the last cycle
    removed,  \* rows a user removed after a cycle left both sides equal
    synced    \* TRUE right after a cycle
vars == <<a, b, stored, removed, synced>>

Init ==
    /\ a \in SUBSET Rows /\ b \in SUBSET Rows
    /\ stored = None /\ removed = {} /\ synced = FALSE

Merged ==
    IF stored = None THEN a \cup b
    ELSE (a \cap b) \cup ((a \cup b) \ stored)

Cycle ==
    /\ ~synced
    /\ a' = Merged /\ b' = Merged
    /\ stored' = IF stored = None /\ a = b /\ Store = "OnChange" THEN None ELSE Merged
    /\ removed' = removed
    /\ synced' = TRUE

\* A user removes one row on one side while both sides hold the same rows.
Remove ==
    /\ synced
    /\ \E r \in a :
        /\ \/ a' = a \ {r} /\ b' = b
           \/ b' = b \ {r} /\ a' = a
        /\ removed' = removed \cup {r}
    /\ stored' = stored
    /\ synced' = FALSE

Next == Cycle \/ Remove
Spec == Init /\ [][Next]_vars

\* A row that a user removed after a cycle does not come back.
RemovalStands == synced => removed \cap (a \cup b) = {}
===============================================================================
