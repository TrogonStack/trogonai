--------------------------- MODULE ExternalResult ---------------------------
EXTENDS Sequences, Naturals

\* One open, registered operation and one delivery identity. The two values
\* distinguish an exact redelivery from changed bytes under that identity.
Values == {"A", "B"}
None == "none"

VARIABLES owner, accepted, acknowledged, hasReceipt, applied, applications
vars == <<owner, accepted, acknowledged, hasReceipt, applied, applications>>

Init ==
    /\ owner = "original"
    /\ accepted = None
    /\ acknowledged = {}
    /\ hasReceipt = FALSE
    /\ applied = FALSE
    /\ applications = <<>>

\* Callback intake needs no live worker. The first append fixes the payload
\* and receipt. An exact retry returns that receipt even after application.
\* Conflicting deliveries and failures before commit leave state unchanged.
Deliver(value) ==
    /\ accepted \in {None, value}
    /\ accepted' = value
    /\ acknowledged' \in {acknowledged, acknowledged \cup {value}}
    /\ UNCHANGED <<owner, hasReceipt, applied, applications>>

\* A worker can recover the receipt through pending(), including after loss
\* of the callback reply, or be handed the receipt of an exact redelivery.
ReadReceipt ==
    /\ owner # "down" /\ ~hasReceipt /\ accepted # None
    /\ ~applied \/ accepted \in acknowledged
    /\ hasReceipt' = TRUE
    /\ UNCHANGED <<owner, accepted, acknowledged, applied, applications>>

\* The claimed journal commit records the tool result and consumes its
\* receipt atomically. Losing the apply reply leaves the worker free to retry.
Apply ==
    /\ owner # "down" /\ hasReceipt
    /\ applications' = IF applied THEN applications
                       ELSE Append(applications, [worker |-> owner, value |-> accepted])
    /\ applied' = TRUE
    /\ hasReceipt' \in BOOLEAN
    /\ UNCHANGED <<owner, accepted, acknowledged>>

Crash ==
    /\ owner = "original" /\ accepted # None
    /\ owner' = "down" /\ hasReceipt' = FALSE
    /\ UNCHANGED <<accepted, acknowledged, applied, applications>>

ReplayedApplied == applications # <<>>
ForgetApplied == FALSE

Recover ==
    /\ owner = "down"
    /\ owner' = "successor"
    /\ applied' = ReplayedApplied
    /\ UNCHANGED <<accepted, acknowledged, hasReceipt, applications>>

Next == (\E v \in Values : Deliver(v)) \/ ReadReceipt \/ Apply \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars
        /\ WF_vars(Recover) /\ WF_vars(ReadReceipt) /\ WF_vars(Apply)

StableAcknowledgements == acknowledged \subseteq {accepted}
AppliedAcceptedValue ==
    \A i \in 1..Len(applications) :
        accepted # None /\ applications[i].value = accepted
AtMostOneApplication == Len(applications) <= 1
EventuallyApplied == (accepted # None) ~> (applications # <<>>)

=============================================================================
