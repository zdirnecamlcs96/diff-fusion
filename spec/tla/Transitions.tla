----------------------------- MODULE Transitions -----------------------------
(***************************************************************************)
(* Accept an enum state change of which the merge sees only the endpoints. *)
(* A side starts at the agreed state and makes up to three allowed moves   *)
(* between syncs. The merge accepts an end state that equals the start or  *)
(* forms a declared pair with it.                                          *)
(*                                                                         *)
(*   Declared = "EveryPair"    every start/end pair that allowed moves can *)
(*                             produce between two syncs is declared       *)
(*   Declared = "SingleMoves"  only the single moves are declared          *)
(***************************************************************************)
CONSTANT Declared
States == {"draft", "confirmed", "completed", "void"}
\* "void" leads to "draft" but nothing leads to it.
Allowed == {<<"draft", "confirmed">>, <<"confirmed", "completed">>,
            <<"void", "draft">>}
VARIABLES
    start,      \* the agreed state
    end,        \* the state after the side's allowed moves
    candidate   \* any end state, legal or not
vars == <<start, end, candidate>>

One(S) == S \cup {t \in States : \E s \in S : <<s, t>> \in Allowed}
\* End states of zero to three allowed moves from s.
Moves(s) == One(One(One({s})))

Pairs ==
    IF Declared = "SingleMoves" THEN Allowed
    ELSE {p \in States \X States : p[2] \in Moves(p[1]) \ {p[1]}}

Accepts(s, t) == t = s \/ <<s, t>> \in Pairs

Init ==
    /\ start \in States
    /\ end \in Moves(start)
    /\ candidate \in States

Next == UNCHANGED vars
Spec == Init /\ [][Next]_vars

LegalHistoryAccepted == Accepts(start, end)
UnreachableRejected == candidate \notin Moves(start) => ~Accepts(start, candidate)
===============================================================================
