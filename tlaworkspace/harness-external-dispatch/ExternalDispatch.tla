-------------------------- MODULE ExternalDispatch --------------------------
EXTENDS Naturals

\* One registered operation with an immutable identity. The first worker
\* makes the initial attempt. Its execution claim can transfer to a
\* successor at any subsequent boundary, discarding the first worker's
\* volatile transport state and preserving the journal and remote service.
VARIABLES owner, evidence, phase, sends, effects, sendsSinceAbsent
vars == <<owner, evidence, phase, sends, effects, sendsSinceAbsent>>

Init ==
    /\ owner = "original"
    /\ evidence = "Prepared"
    /\ phase = "idle"
    /\ sends = 0
    /\ effects = 0
    /\ sendsSinceAbsent = 0

\* ExternalInbox::dispatch durably records Attempted before polling the
\* transport. Only this invocation may send on the strength of that write.
BeginAttempt ==
    /\ phase = "idle"
    /\ evidence \in {"Prepared", "ReconciledAbsent"}
    /\ owner = "successor" \/ evidence = "Prepared"
    /\ sends < 2
    /\ evidence' = "Attempted"
    /\ phase' = "readyToSend"
    /\ UNCHANGED <<owner, sends, effects, sendsSinceAbsent>>

\* A non-idempotent peer performs an effect each time it accepts a POST.
\* Silence is possible both before acceptance and after the effect exists.
Send ==
    /\ phase = "readyToSend"
    /\ \E accepted \in BOOLEAN :
        /\ effects' = IF accepted THEN effects + 1 ELSE effects
        /\ phase' \in IF accepted THEN {"reply", "timeout"} ELSE {"timeout"}
    /\ sends' = sends + 1
    /\ sendsSinceAbsent' = sendsSinceAbsent + 1
    /\ UNCHANGED <<owner, evidence>>

TimeoutEvidence == "Indeterminate"
\* Planted defect: record a transport timeout as proof of absence.
TimeoutAsAbsent == "ReconciledAbsent"

RecordOutcome ==
    /\ phase \in {"reply", "timeout"}
    /\ evidence' = IF phase = "reply" THEN "Accepted" ELSE TimeoutEvidence
    /\ phase' = "idle"
    /\ UNCHANGED <<owner, sends, effects, sendsSinceAbsent>>

Takeover ==
    /\ owner = "original"
    /\ evidence # "Prepared"
    /\ owner' = "successor"
    /\ phase' = "idle"
    /\ UNCHANGED <<evidence, sends, effects, sendsSinceAbsent>>

\* ExternalInbox::reconcile looks up this identity without sending.
\* Only an authoritative Absent observation resets the safety monitor.
\* An inconclusive lookup is possible regardless of the remote state.
Lookup ==
    /\ owner = "successor"
    /\ phase = "idle"
    /\ evidence \in {"Attempted", "Indeterminate"}
    /\ \E result \in {"Unknown", IF effects = 0 THEN "Absent" ELSE "Accepted"} :
        /\ evidence' = CASE result = "Absent" -> "ReconciledAbsent"
                         [] result = "Accepted" -> "Accepted"
                         [] OTHER -> "Indeterminate"
        /\ sendsSinceAbsent' = IF result = "Absent" THEN 0 ELSE sendsSinceAbsent
    /\ UNCHANGED <<owner, phase, sends, effects>>

Next == BeginAttempt \/ Send \/ RecordOutcome \/ Takeover \/ Lookup
Spec == Init /\ [][Next]_vars

NoUnconfirmedResend == sendsSinceAbsent <= 1
AtMostOneRemoteEffect == effects <= 1

\* Reachability control: the checker must find the legal retry that
\* produces an effect after an earlier send failed to reach the peer.
NoSuccessfulRetryAfterAbsence ==
    ~(sends = 2 /\ sendsSinceAbsent = 1 /\ evidence = "Accepted" /\ effects = 1)

=============================================================================
