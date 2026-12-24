----------------------------- MODULE DeciderStore -----------------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANT Fault
VARIABLES history, reply, applied, readDone, suffix, observed
vars == <<history, reply, applied, readDone, suffix, observed>>

\* Both requests were prepared at the same valid snapshot, before either
\* request reached the store. Offsets here name prefixes, not broker sequences.
Writers == 1..2
Seed == <<0>>
Batch(w) == IF w = 1 THEN <<1, 2>> ELSE <<3, 4>>
Pending == "pending"

Init ==
    /\ history = Seed
    /\ reply = <<Pending, Pending>>
    /\ applied = {}
    /\ readDone = FALSE
    /\ suffix = <<>>
    /\ observed = 0

\* An acknowledgement can be lost on either side of the atomic change.
\* applied is the store's ground truth, unavailable to the caller.
Attempt(w, loss) ==
    /\ reply[w] = Pending
    /\ LET matches == history = Seed \/ Fault = "unguarded"
           writes == matches /\ loss # "before"
           result == IF loss # "none" THEN "unknown"
                     ELSE IF matches THEN "committed" ELSE "conflict"
       IN /\ reply' = [reply EXCEPT ![w] = IF Fault = "falseConflict" /\ loss = "after" /\ writes
                                             THEN "conflict" ELSE result]
          /\ applied' = IF writes THEN applied \cup {w} ELSE applied
          /\ history' = IF writes
                        THEN history \o (IF Fault = "partial" THEN <<Batch(w)[1]>> ELSE Batch(w))
                        ELSE history
    /\ UNCHANGED <<readDone, suffix, observed>>

\* One full read strictly after the snapshot can happen before, between or
\* after appends. Subsequent writes must not change the earlier observation.
Read ==
    /\ ~readDone
    /\ readDone' = TRUE
    /\ observed' = Len(history)
    /\ suffix' = IF Fault = "snapshotOnly" THEN <<>> ELSE SubSeq(history, 2, Len(history))
    /\ UNCHANGED <<history, reply, applied>>

Step == Read \/ \E w \in Writers, loss \in {"none", "before", "after"} : Attempt(w, loss)
Spec == Init /\ [][Step]_vars

OneWinner == Cardinality(applied) <= 1
WholeBatch == IF applied = {} THEN history = Seed
              ELSE \E w \in applied : history = Seed \o Batch(w)
HonestReplies ==
    \A w \in Writers :
        /\ (reply[w] = "committed" => w \in applied)
        /\ (reply[w] = "conflict" => w \notin applied /\ applied # {})
CompleteRead == readDone => Seed \o suffix = SubSeq(history, 1, observed)

\* Each negation must fail. Identical replies can hide different histories.
BothUnknown == reply = <<"unknown", "unknown">>
NoLostCommit == ~(BothUnknown /\ applied # {})
NoLostRequest == ~(BothUnknown /\ applied = {})
=============================================================================
