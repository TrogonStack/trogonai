----------------------------- MODULE Checkout -----------------------------
EXTENDS Naturals, Sequences

CONSTANTS RefreshGuard, AckEarly, FairClock, ProviderSilent
VARIABLES log, staged, view, ack
vars == <<log, staged, view, ack>>

\* One order and one provider attempt. The empty sequence means New.
TailState(s) == IF s = <<>> THEN "New" ELSE s[Len(s)]
Eligible(s) ==
    CASE TailState(s) = "New" -> {"Requested"}
      [] TailState(s) = "Requested" -> {"Authorized", "Declined", "TimedOut"}
      [] TailState(s) = "TimedOut" -> {"Authorized", "Declined"}
      [] TailState(s) = "Authorized" -> {"Captured"}
      [] OTHER -> {}
Available == IF ProviderSilent THEN Eligible(log) \ {"Authorized", "Declined"}
             ELSE Eligible(log)
Init == /\ log = <<>> /\ staged = <<>> /\ view = <<>> /\ ack = 0

\* A second writer commits directly while the first holds a stale proposal.
Commit(e) == /\ e \in Available /\ log' = Append(log,e)
             /\ UNCHANGED <<staged, view, ack>>
Stage == /\ staged = <<>>
         /\ \E e \in Available : staged' = <<Len(log), e>>
         /\ UNCHANGED <<log, view, ack>>
Finish == /\ staged # <<>>
          /\ log' = IF RefreshGuard \/ staged[1] = Len(log)
                    THEN Append(log, staged[2]) ELSE log
          /\ staged' = <<>>
          /\ UNCHANGED <<view, ack>>

\* A crash between database commit and ack permits repeated delivery.
Apply == /\ ack < Len(log)
         /\ view' = IF Len(view) = ack THEN Append(view,log[ack+1]) ELSE view
         /\ UNCHANGED <<log, staged, ack>>
Ack == /\ ack < Len(log) /\ (AckEarly \/ ack < Len(view))
       /\ ack' = ack + 1 /\ UNCHANGED <<log, staged, view>>
Next == Stage \/ Finish \/ (\E e \in Available : Commit(e)) \/ Apply \/ Ack
Spec == /\ Init /\ [][Next]_vars
        /\ WF_vars(Apply)
        /\ WF_vars(Ack)
        /\ IF FairClock THEN WF_vars(Commit("TimedOut")) ELSE TRUE

LegalStream == \A i \in 1..Len(log) : log[i] \in Eligible(SubSeq(log,1,i-1))
Consistent == /\ ack <= Len(view) /\ Len(view) <= Len(log)
              /\ view = SubSeq(log,1,Len(view))
NoFalseSuccess == ProviderSilent => TailState(log) \notin {"Authorized","Captured"}
CatchUp == [](ack < Len(log) => <>(ack = Len(log)))
Resolution == [](TailState(log) = "Requested" => <>(TailState(log) # "Requested"))
=============================================================================
