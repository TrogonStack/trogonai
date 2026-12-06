------------------------ MODULE JournalHandoffMutants ------------------------
(***************************************************************************)
(* Deliberate defects, each swapped in by one config with `<-`. Every one  *)
(* must be caught, which shows the properties are not vacuous.            *)
(***************************************************************************)
EXTENDS JournalHandoff

\* Claimed writes skip the claim deadline.
AuthErrNoDeadline(w) == OwnsErr(w)

\* A claim supersedes whatever claim is current, not the one it named.
ClaimOutcomeNoPredecessor(w, q, admission) ==
    IF HasReceipt(w) THEN
        IF Receipt(w).term # q.term
        THEN IF q.term THEN "Invalid" ELSE "RecoveryExhausted"
        ELSE "retry"
    ELSE IF ~admission /\ adm[w] # None /\ adm[w].admitted = 0
        THEN "AdmissionRequired"
    ELSE IF now >= q.dl THEN "Invalid"
    ELSE IF halted THEN "RecoveryExhausted"
    ELSE IF q.term /\ Recoveries <= RecoveryLimit THEN "Invalid"
    ELSE IF ~q.term /\ Recoveries > RecoveryLimit THEN "RecoveryExhausted"
    ELSE IF q.term /\ trep >= MaxTerminal THEN "halt"
    ELSE "ok"

\* Every claim starts a fresh recovery budget, as if queued input reset it.
RecoveriesAlwaysFresh == 0

\* Admission trusts the prepared receipt instead of the journal it names.
PrefixAlwaysHolds(p) == TRUE

\* An exact retry is recognised by position alone, not by its bytes.
AppendOutcomeRetryByPosition(w, c, k) ==
    IF AuthErr(w) # "ok" THEN "Fenced"
    ELSE IF c.e # epoch THEN "Fenced"
    ELSE IF last # None /\ last.e = c.e /\ last.s = cur[w] THEN "retry"
    ELSE IF cur[w] # Len(log) THEN "Fenced"
    ELSE "ok"

\* Exhausted terminal repair is refused without halting the session.
ClaimOutcomeNoHalt(w, q, admission) ==
    IF HasReceipt(w) THEN
        IF Receipt(w).term # q.term
        THEN IF q.term THEN "Invalid" ELSE "RecoveryExhausted"
        ELSE "retry"
    ELSE IF ~admission /\ adm[w] # None /\ adm[w].admitted = 0
        THEN "AdmissionRequired"
    ELSE IF now >= q.dl THEN "Invalid"
    ELSE IF halted THEN "RecoveryExhausted"
    ELSE IF LastEpoch # q.pred \/ (HasClaim /\ LastClaim.e # epoch) THEN "Fenced"
    ELSE IF q.term /\ Recoveries <= RecoveryLimit THEN "Invalid"
    ELSE IF ~q.term /\ Recoveries > RecoveryLimit THEN "RecoveryExhausted"
    ELSE IF q.term /\ trep >= MaxTerminal THEN "RecoveryExhausted"
    ELSE "ok"

=============================================================================
