--------------------------- MODULE AppendRecovery ---------------------------
EXTENDS Naturals, Sequences

CONSTANT Fault
VARIABLES history, pending, phase, competitor, sent, recovered

vars == <<history, pending, phase, competitor, sent, recovered>>
\* History starts strictly after the immutable original guard. There is no
\* broker deduplication in this model. A message can arrive after a timeout.
Batch == <<1, 2>>
Other == <<3>>
Collision == <<1, 9>>
Exact == Len(history) >= Len(Batch) /\ SubSeq(history, 1, Len(Batch)) = Batch

Init ==
    /\ history \in {<<>>, Batch, Other, Collision}
    /\ pending \in BOOLEAN
    /\ pending => history = <<>>
    /\ phase = "inspect"
    /\ competitor = FALSE
    /\ sent = FALSE
    /\ recovered = 0

LateOriginal ==
    /\ pending
    /\ history' = IF history = <<>> THEN Batch ELSE history
    /\ pending' = FALSE
    /\ UNCHANGED <<phase, competitor, sent, recovered>>

Compete ==
    /\ ~competitor
    /\ history' = history \o Other
    /\ competitor' = TRUE
    /\ UNCHANGED <<phase, pending, sent, recovered>>

Inspect ==
    /\ phase \in {"inspect", "recheck"}
    /\ LET found == Exact \/ (Fault = "firstOnly" /\ history # <<>> /\ history[1] = 1)
       IN /\ phase' = IF found THEN "confirmed"
                      ELSE IF history = <<>> THEN IF sent THEN "unknown" ELSE "resend"
                      ELSE IF history[1] = 1 THEN "inconsistent" ELSE "superseded"
          /\ recovered' = IF found THEN Len(Batch) ELSE 0
    /\ UNCHANGED <<history, pending, competitor, sent>>

Resend ==
    /\ phase = "resend"
    /\ sent' = TRUE
    /\ \E delivery \in {"before", "after", "ack"} :
          LET writes == delivery # "before" /\ (history = <<>> \/ Fault = "refresh")
              success == writes /\ delivery = "ack"
          IN /\ history' = IF writes THEN history \o Batch ELSE history
             /\ phase' = IF success THEN "confirmed"
                         ELSE IF Fault = "rejectTimeout" THEN "superseded" ELSE "recheck"
             /\ recovered' = IF success THEN Len(history') ELSE 0
    /\ UNCHANGED <<pending, competitor>>

Step == LateOriginal \/ Compete \/ Inspect \/ Resend
Spec == Init /\ [][Step]_vars /\ WF_vars(Step)

AtMostOnce == ~(\E i, j \in 1..Len(history) :
    i < j /\ j < Len(history) /\ SubSeq(history, i, i+1) = Batch /\ SubSeq(history, j, j+1) = Batch)
ConfirmedExact == phase = "confirmed" => Exact /\ recovered = Len(Batch)
SupersededOnlyByOther == phase = "superseded" => history # <<>> /\ history[1] = 3
Terminates == <>(phase \in {"confirmed", "inconsistent", "unknown", "superseded"})

\* A missed reply on the resend can still be resolved by read-back.
NoRecoveredResend == ~(sent /\ phase = "recheck" /\ Exact)
=============================================================================
