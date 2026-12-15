---------------------------- MODULE Outbox ----------------------------
EXTENDS Naturals

CONSTANT Fault
VARIABLES settlements, wake, reply, intent, sends, recovered
vars == <<settlements, wake, reply, intent, sends, recovered>>

Init ==
    /\ settlements = 0 /\ wake = 0 /\ reply = "none"
    /\ intent = "empty" /\ sends = 0 /\ recovered = FALSE

\* A due wake and its duplicate refer to the same retained promise.
Wake ==
    /\ wake < 2 /\ wake' = wake + 1
    /\ IF settlements = 0 \/ Fault = "Resettle"
       THEN /\ settlements' = settlements + 1
            /\ intent' = "ready" /\ reply' = "saving"
       ELSE UNCHANGED <<settlements, intent, reply>>
    /\ UNCHANGED <<sends, recovered>>

SaveAck ==
    /\ reply = "saving" /\ reply' \in {"accepted", "ackLost"}
    /\ UNCHANGED <<settlements, wake, intent, sends, recovered>>

Reply ==
    /\ reply = "accepted" /\ reply' \in {"delivered", "dropped"}
    /\ UNCHANGED <<settlements, wake, intent, sends, recovered>>

\* A successful publish can precede a failed conditional clear. Count
\* sends up to 2, preserving the distinction between one and many.
Send ==
    /\ intent = "ready" \/ (Fault = "Premature" /\ settlements = 0)
    /\ sends' = IF sends = 2 THEN 2 ELSE sends + 1
    /\ intent' = "sent"
    /\ UNCHANGED <<settlements, wake, reply, recovered>>

Clear ==
    /\ intent = "sent" \/ (Fault = "Forget" /\ intent = "ready")
    /\ intent' = "empty"
    /\ UNCHANGED <<settlements, wake, reply, sends, recovered>>

FailedClear ==
    /\ ~recovered /\ intent = "sent"
    /\ intent' = IF Fault = "Strand" THEN "stranded" ELSE "ready"
    /\ UNCHANGED <<settlements, wake, reply, sends, recovered>>

Recover ==
    /\ ~recovered /\ recovered' = TRUE
    /\ UNCHANGED <<settlements, wake, reply, intent, sends>>

Next == Wake \/ SaveAck \/ Reply \/ Send \/ Clear \/ FailedClear \/ Recover
Spec == Init /\ [][Next]_vars
        /\ WF_vars(Recover) /\ WF_vars(Send) /\ WF_vars(Clear)

CommittedEffects == sends > 0 => settlements > 0
SettleOnce == settlements <= 1
NoLostIntent == settlements > 0 /\ intent = "empty" => sends > 0
Drains == (intent # "empty") ~> (intent = "empty")

\* Reachability check for an allowed duplicate following a lost reply.
NoDuplicateAfterLoss == ~(reply = "dropped" /\ sends = 2 /\ intent = "empty")
NoRecoveryAfterAckLoss ==
    ~(reply = "ackLost" /\ wake = 2 /\ settlements = 1 /\ sends > 0 /\ intent = "empty")
=============================================================================
