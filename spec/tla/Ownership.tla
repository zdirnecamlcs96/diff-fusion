------------------------------ MODULE Ownership ------------------------------
(***************************************************************************)
(* One owner for everything inside an object. A policy entry is for one    *)
(* path; a wildcard entry "supplier.*" also covers every path inside. The  *)
(* document gives "supplier" to A and everything else to B by default. In  *)
(* one sync each side leaves the object as it is, edits one inner field,   *)
(* or replaces the whole object with a non-object value (removal).         *)
(*                                                                         *)
(*   Entry = "Wildcard"   the entry is "supplier.*"                        *)
(*   Entry = "Exact"      the entry is "supplier" and covers no inner path *)
(*                                                                         *)
(*   Fold = TRUE          a change at the object and changes inside it are *)
(*                        one change at the object                         *)
(*   Fold = FALSE         they are reported and resolved apart             *)
(***************************************************************************)
CONSTANTS Entry, Fold, Removed

\* The object and its inner fields; "name" stands for the path supplier.name.
Object == "supplier"
Fields == {"name", "tax"}

\* A field value names its writer; "absent" is a field lost in a rebuild.
Agreed == [f \in Fields |-> "agreed"]

\* A side's value after its edit: unchanged, one field edited, or removed.
Edits(side) ==
    {Agreed, Removed} \cup {[Agreed EXCEPT ![f] = side] : f \in Fields}

VARIABLES
    a, b,       \* the two sides' values of the object
    result,     \* the agreed value after the sync
    synced
vars == <<a, b, result, synced>>

\* Two-way diff: it goes inside only when both values are objects.
Diff(v) ==
    IF v = Removed THEN {Object} ELSE {f \in Fields : v[f] /= Agreed[f]}

\* Three-way diff: with a change at the object, fold everything inside it
\* into that one change.
Reported ==
    LET union == Diff(a) \cup Diff(b)
    IN IF Fold /\ Object \in union THEN {Object} ELSE union

\* A side has a new value at p. A folded change holds the whole value of each
\* side that changed anything at or inside p.
HasNew(v, p) ==
    IF p = Object /\ Fold THEN v /= Agreed ELSE p \in Diff(v)

\* A side's value at p.
At(v, p) == IF p = Object THEN v ELSE v[p]

\* Lookup: the exact entry, else the wildcard entry, else the default. An
\* exact entry and a wildcard on the object give it the same owner.
Owner(p) == IF p = Object \/ Entry = "Wildcard" THEN "A" ELSE "B"

\* owned_by: the owner's value if the owner changed the path, else agreed.
Resolve(p) ==
    LET v == IF Owner(p) = "A" THEN a ELSE b
    IN IF HasNew(v, p) THEN At(v, p) ELSE At(Agreed, p)

\* Apply: every resolved path is written onto the agreed value, the object
\* before its fields. A field written into a removed object rebuilds the
\* object with only the written fields.
Applied ==
    LET top == IF Object \in Reported THEN Resolve(Object) ELSE Agreed
        inner == Reported \cap Fields
    IN IF inner = {} THEN top
       ELSE [f \in Fields |->
                IF f \in inner THEN Resolve(f)
                ELSE IF top = Removed THEN "absent" ELSE top[f]]

Init ==
    /\ a \in Edits("A")
    /\ b \in Edits("B")
    /\ result = Agreed
    /\ synced = FALSE

\* One sync cycle: diff, resolve, apply.
Sync ==
    /\ ~synced
    /\ result' = Applied
    /\ synced' = TRUE
    /\ UNCHANGED <<a, b>>

Spec == Init /\ [][Sync]_vars

\* Nothing in the result is B's doing: no field that B wrote, and no removal
\* unless A removed.
NonOwnerNeverWins ==
    /\ result = Removed => a = Removed
    /\ result /= Removed => \A f \in Fields : result[f] /= "B"

\* A's replacement of the object stands.
OwnerRemovalStands == synced /\ a = Removed => result = Removed
===============================================================================
