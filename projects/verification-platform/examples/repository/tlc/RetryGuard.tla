----------------------------- MODULE RetryGuard -----------------------------
EXTENDS Naturals

CONSTANTS MaxRetries, RefreshGuard
ASSUME MaxRetries \in Nat /\ MaxRetries > 0 /\ RefreshGuard \in BOOLEAN

\* One command targets an empty journal. The original can arrive at any
\* time. The caller receives no acknowledgements and retries the same bytes.
\* No other writer or broker deduplication can change the append count.
VARIABLES head, pending, remaining, phase, guard
vars == <<head, pending, remaining, phase, guard>>

Init ==
    /\ head = 0
    /\ pending = TRUE
    /\ remaining \in 0..MaxRetries
    /\ phase = "prepare"
    /\ guard = 0

DeliverOriginal ==
    /\ pending
    /\ head' = IF head = 0 THEN 1 ELSE head
    /\ pending' = FALSE
    /\ UNCHANGED <<remaining, phase, guard>>

\* The mutation replaces the original revision with a fresh one. Delivery
\* of the original may also race between preparing and sending the retry.
PrepareRetry ==
    /\ phase = "prepare"
    /\ remaining > 0
    /\ guard' = IF RefreshGuard THEN head ELSE 0
    /\ phase' = "send"
    /\ UNCHANGED <<head, pending, remaining>>

SendRetry ==
    /\ phase = "send"
    /\ head' = IF head = guard THEN head + 1 ELSE head
    /\ remaining' = remaining - 1
    /\ phase' = "prepare"
    /\ UNCHANGED <<pending, guard>>

Next == DeliverOriginal \/ PrepareRetry \/ SendRetry

\* Weak fairness rules out stalling forever while a step remains enabled.
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

Bounded ==
    /\ head \in 0..(MaxRetries + 1)
    /\ pending \in BOOLEAN
    /\ remaining \in 0..MaxRetries
    /\ phase \in {"prepare", "send"}
    /\ guard \in 0..head
AtMostOnce == head <= 1
Settles == <>(~pending /\ remaining = 0 /\ head > 0)
=============================================================================
