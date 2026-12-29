---------------------------- MODULE ElementMerge ----------------------------
(***************************************************************************)
(* Merge one matched element field by field: an ancestor element and the   *)
(* two sides' elements. Every combination in which both sides changed the  *)
(* element, in different ways, is an initial state.                        *)
(*                                                                         *)
(* A side may hold only a part of an element: a field it does not hold is  *)
(* Absent. A side changed a field when it holds a value other than the     *)
(* ancestor's.                                                             *)
(*                                                                         *)
(*   Merge = "ThreeWay"       per field: one changed side wins; the winner *)
(*                            wins when both changed it; else the          *)
(*                            ancestor's value stays                       *)
(*   Merge = "AbsentRemoves"  as ThreeWay, but Absent is a value like any  *)
(*                            other, so a side that does not hold a field  *)
(*                            removed it                                   *)
(*   Merge = "Layered"        start from the ancestor, lay the loser's     *)
(*                            fields over it, then the winner's fields     *)
(***************************************************************************)
CONSTANTS Merge, Winners, Absent
Fields == {"p", "q"}
Values == {1, 2, Absent}
Elements == [Fields -> Values]
VARIABLES
    anc, a, b,  \* the ancestor element and the two sides' elements
    winner      \* "A" | "B": the side that wins a clash
vars == <<anc, a, b, winner>>

Init ==
    /\ anc \in Elements /\ a \in Elements /\ b \in Elements
    /\ a /= anc /\ b /= anc /\ a /= b
    /\ winner \in Winners

Next == UNCHANGED vars
Spec == Init /\ [][Next]_vars

Win(f) == IF winner = "A" THEN a[f] ELSE b[f]
Lose(f) == IF winner = "A" THEN b[f] ELSE a[f]
Over(base, top) == IF top = Absent THEN base ELSE top

Changed(side, f) == side[f] /= Absent /\ side[f] /= anc[f]

ThreeWayField(f) ==
    IF Changed(a, f) /\ Changed(b, f) THEN Win(f)
    ELSE IF Changed(a, f) THEN a[f]
    ELSE IF Changed(b, f) THEN b[f]
    ELSE anc[f]

AbsentRemovesField(f) ==
    IF a[f] = b[f] THEN a[f]
    ELSE IF a[f] = anc[f] THEN b[f]
    ELSE IF b[f] = anc[f] THEN a[f]
    ELSE Win(f)

LayeredField(f) == Over(Over(anc[f], Lose(f)), Win(f))

Result ==
    [f \in Fields |->
        CASE Merge = "ThreeWay" -> ThreeWayField(f)
          [] Merge = "AbsentRemoves" -> AbsentRemovesField(f)
          [] Merge = "Layered" -> LayeredField(f)]

\* A field changed by exactly one side ends with that side's value.
NoLostEdit ==
    \A f \in Fields :
        /\ Changed(a, f) /\ ~Changed(b, f) => Result[f] = a[f]
        /\ Changed(b, f) /\ ~Changed(a, f) => Result[f] = b[f]

\* A field both sides changed ends with the winner's value.
WinnerOnClash ==
    \A f \in Fields : Changed(a, f) /\ Changed(b, f) => Result[f] = Win(f)

\* A field no side changed stays, also when a side does not hold it.
UntouchedStays ==
    \A f \in Fields : ~Changed(a, f) /\ ~Changed(b, f) => Result[f] = anc[f]
===============================================================================
