------------------------------ MODULE RowMatch ------------------------------
(***************************************************************************)
(* Match the rows of a keyed array to the agreed rows, then merge them. A  *)
(* row has a line number (its identity), which a user can change, and a    *)
(* ref (its anchor), which stays. Every agreed array and every pair of     *)
(* sides within the bounds is an initial state.                            *)
(*                                                                         *)
(* A row matches the agreed row with its ref, else the one with its line.  *)
(*                                                                         *)
(*   KeyTaken = "New"          a row whose line belongs to an agreed row   *)
(*                             that another row matched by ref is new      *)
(*   KeyTaken = "Overwrite"    both rows get one key and the last one stays *)
(*   OneRef = "Conflict"       two rows with the ref of one agreed row are *)
(*                             a conflict                                  *)
(*   OneRef = "Overwrite"      the last one stays                          *)
(*   SharedRef = "Ignore"      a ref that agreed rows share matches none   *)
(*   SharedRef = "Last"        it matches the last of them                 *)
(*   SameLine = "Conflict"     a result with two rows on one line is a     *)
(*                             conflict                                    *)
(*   SameLine = "Keep"         it is accepted                              *)
(*   BothAdded = "Conflict"    a different row that each side added on one *)
(*                             line is a conflict                          *)
(*   BothAdded = "KeepA"       A's row stays: right when A owns the rows,  *)
(*                             wrong when the rows of both sides must stay *)
(***************************************************************************)
EXTENDS Integers, FiniteSets
CONSTANTS KeyTaken, OneRef, SharedRef, SameLine, BothAdded, NoRef, NoRow
Lines == 1..2
Refs == {"r", "s", NoRef}
Rows == [line : Lines, ref : Refs, value : {1, 2}]
Arrays == {S \in SUBSET Rows :
    Cardinality(S) <= 2 /\ \A r, q \in S : r.line = q.line => r = q}
VARIABLES agreed, a, b
vars == <<agreed, a, b>>

Init == agreed \in Arrays /\ a \in Arrays /\ b \in Arrays
Next == UNCHANGED vars
Spec == Init /\ [][Next]_vars

Last(S) == CHOOSE r \in S : \A q \in S : q.line <= r.line

\* The line of the agreed row that has r's ref; 0 when there is none.
Anchor(r) ==
    LET held == {e \in agreed : r.ref /= NoRef /\ e.ref = r.ref}
    IN IF held = {} \/ (SharedRef = "Ignore" /\ Cardinality(held) > 1)
       THEN 0 ELSE Last(held).line

Keys == Lines \X {"agreed", "new"}
Key(S, r) ==
    IF Anchor(r) /= 0 THEN <<Anchor(r), "agreed">>
    ELSE IF KeyTaken = "New" /\ \E q \in S : Anchor(q) = r.line
    THEN <<r.line, "new">>
    ELSE <<r.line, "agreed">>

At(S, k) ==
    LET held == {r \in S : Key(S, r) = k}
    IN IF held = {} THEN NoRow ELSE Last(held)
AgreedAt(k) ==
    LET held == {e \in agreed : k = <<e.line, "agreed">>}
    IN IF held = {} THEN NoRow ELSE Last(held)

\* A side changed a row when it differs from the agreed one, also by removal.
BothChanged(k) ==
    /\ At(a, k) /= At(b, k)
    /\ At(a, k) /= AgreedAt(k)
    /\ At(b, k) /= AgreedAt(k)
Merged(k) == IF At(a, k) = AgreedAt(k) THEN At(b, k) ELSE At(a, k)
Result == {Merged(k) : k \in Keys} \ {NoRow}

OneRefTwice(S) == \E r, q \in S : r /= q /\ Anchor(r) /= 0 /\ Anchor(r) = Anchor(q)
UniqueLines(S) == \A r, q \in S : r.line = q.line => r = q
UniqueRefs(S) == \A r, q \in S : r.ref /= NoRef /\ r.ref = q.ref => r = q

Conflict ==
    \/ OneRef = "Conflict" /\ (OneRefTwice(a) \/ OneRefTwice(b))
    \/ \E k \in Keys :
        BothChanged(k) /\ (BothAdded = "Conflict" \/ AgreedAt(k) /= NoRow)
    \/ SameLine = "Conflict" /\ ~UniqueLines(Result)

\* Rows both sides still hold, and rows a side added or changed. No row is
\* lost, and none comes back.
RowsKept == ~Conflict => Result = (a \cap b) \cup (a \ agreed) \cup (b \ agreed)

\* The next sync can tell the rows apart.
OneRowPerLine == ~Conflict => UniqueLines(Result)

\* A change on one side alone is no conflict when its refs are its own.
OneSideMerges ==
    /\ a = agreed /\ (UniqueRefs(b) \/ ~UniqueRefs(agreed)) => ~Conflict
    /\ b = agreed /\ (UniqueRefs(a) \/ ~UniqueRefs(agreed)) => ~Conflict
===============================================================================
