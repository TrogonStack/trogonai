--------------------------- MODULE VerificationWork --------------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANT Fault
VARIABLES journal, now, proposal, projected, dispatched, retry
vars == <<journal, now, proposal, projected, dispatched, retry>>

\* One admitted revision. Two 40-minute slots compete for 60 minutes.
\* Only the funded slot goes to the work desk. Trusted time runs from 0 to 3.
\* The lease permits two attempts. An independent check and acceptance are
\* abstracted to one event. A receipt is the position of its committed event.
Slots == {"L", "H"}
Holders == {"Finch", "Wren"}
Deadline == 3
Attempts == 2
Cost == 40
Allowance == 60

Positions(h, kind) == {i \in DOMAIN h : h[i].kind = kind}
Seen(h, kind) == Positions(h, kind) # {}
Previous(h, i) == SubSeq(h, 1, i - 1)
Last(h) == IF h = <<>> THEN [kind |-> "ClaimAdmitted"] ELSE h[Len(h)]
Grants(h) == {h[i].slot : i \in Positions(h, "WorkAuthorized")}
Offers(h) == {h[i].slot : i \in Positions(h, "TaskOffered")}
Takes(h) == Cardinality(Positions(h, "TaskLeased"))
Active(e) == e.kind \in {"TaskLeased", "TaskLeaseRenewed"}

Init ==
    /\ journal = <<>>
    /\ now = 0
    /\ proposal = {}
    /\ projected = {}
    /\ dispatched = 0
    /\ retry = [digest |-> "", position |-> 0, at |-> 0, withdrawn |-> FALSE]

\* One writer can pause between deciding and appending. A second writer
\* decides and appends atomically. A failed comparison discards the decision.
Decisions ==
    CASE now < Deadline /\ (Cardinality(Grants(journal)) + 1) * Cost <= Allowance ->
            {[kind |-> "WorkAuthorized", slot |-> s] : s \in Slots \ Grants(journal)}
      [] /\ Last(journal).kind \in {"TaskOffered", "TaskLeaseExpired"}
         /\ Takes(journal) < Attempts /\ now < Deadline ->
            {[kind |-> "TaskLeased", holder |-> who, generation |-> Takes(journal) + 1,
              expires |-> now + 1] : who \in Holders}
      [] Last(journal).kind = "ClaimAccepted" -> {[kind |-> "GuaranteePublished"]}
      [] OTHER -> {}

Prepare ==
    /\ proposal = {}
    /\ \E e \in Decisions :
           proposal' = {[head |-> Len(journal), at |-> now, event |-> e]}
    /\ UNCHANGED <<journal, now, projected, dispatched, retry>>

Compare(p) ==
    \/ p.head = Len(journal)
    \/ /\ Fault = "slotOnly" /\ p.event.kind = "WorkAuthorized"
       /\ p.event.slot \notin Grants(journal)
    \/ /\ Fault = "holderOnly" /\ p.event.kind = "TaskLeased"
       /\ Last(journal).kind = "TaskLeased"
       /\ Last(journal).holder # p.event.holder
    \/ /\ Fault = "claimOnly" /\ p.event.kind = "GuaranteePublished"
       /\ Last(journal).kind = "EvidenceWithdrawn"
       /\ ~Seen(journal, "GuaranteePublished")

TryAppend ==
    /\ \E p \in proposal :
           journal' = IF p.at = now /\ Compare(p)
                      THEN Append(journal, p.event) ELSE journal
    /\ proposal' = {}
    /\ UNCHANGED <<now, projected, dispatched, retry>>

Commit(e) ==
    /\ journal' = Append(journal, e)
    /\ UNCHANGED <<now, proposal, projected, dispatched, retry>>

\* Rebuild the pending queue from a retained prefix. Only a live dispatcher
\* may create an offer. The offer and its delivery marker share one append.
Rebuild ==
    /\ projected' = Grants(journal) \ Offers(journal)
    /\ projected' # projected
    /\ dispatched' = IF Fault = "dispatchOnReplay" THEN dispatched + Cardinality(Offers(journal))
                     ELSE dispatched
    /\ UNCHANGED <<journal, now, proposal, retry>>

Offer ==
    /\ now < Deadline
    /\ \E s \in projected \ Offers(journal) :
           /\ journal' = Append(journal, [kind |-> "TaskOffered", slot |-> s])
           /\ dispatched' = dispatched + 1
    /\ UNCHANGED <<now, proposal, projected, retry>>

Tick ==
    /\ now < Deadline
    /\ now' = now + 1
    /\ UNCHANGED <<journal, proposal, projected, dispatched, retry>>

Renew ==
    LET lease == Last(journal) IN
    /\ Active(lease)
    /\ now < lease.expires /\ lease.expires < Deadline
    /\ Commit([lease EXCEPT !.kind = "TaskLeaseRenewed", !.expires = @ + 1])

Expire ==
    LET lease == Last(journal) IN
    /\ Active(lease)
    /\ \E i \in DOMAIN journal :
           LET timer == journal[i] IN
           /\ Active(timer) /\ timer.expires <= now
           /\ timer.generation = lease.generation
           /\ (Fault = "obsoleteTimer" \/ timer.expires = lease.expires)
           /\ Commit([kind |-> "TaskLeaseExpired", generation |-> timer.generation,
                      expires |-> timer.expires, at |-> now])

Submit ==
    LET lease == Last(journal) IN
    /\ Active(lease)
    /\ (now < lease.expires \/ (Fault = "inclusiveEnd" /\ now = lease.expires))
    /\ \E i \in Positions(journal, "TaskLeased") :
           LET grant == journal[i] IN
           /\ grant.holder = lease.holder
           /\ (Fault = "ignoreGeneration" \/ grant.generation = lease.generation)
           /\ Commit([kind |-> "WorkSubmitted", holder |-> grant.holder,
                      generation |-> grant.generation, at |-> now, digest |-> "A"])

\* The first reply can be lost. The caller reuses the submission ID with
\* identical or changed bytes before or after expiry. Zero means refusal.
Retry ==
    /\ retry.digest = ""
    /\ \E i \in Positions(journal, "WorkSubmitted"), digest \in {"A", "B"} :
           LET matches == Fault = "idOnly" \/ digest = journal[i].digest
               eligible == Fault # "recheckExpiry" \/ now < journal[i - 1].expires
           IN retry' = [digest |-> digest, position |-> IF matches /\ eligible THEN i ELSE 0,
                        at |-> now, withdrawn |-> Seen(journal, "EvidenceWithdrawn")]
    /\ UNCHANGED <<journal, now, proposal, projected, dispatched>>

Accept ==
    /\ Last(journal).kind = "WorkSubmitted"
    /\ Commit([kind |-> "ClaimAccepted"])

Withdraw ==
    /\ Seen(journal, "WorkSubmitted")
    /\ ~Seen(journal, "EvidenceWithdrawn")
    /\ Commit([kind |-> "EvidenceWithdrawn"])

Step == Prepare \/ TryAppend \/ (\E e \in Decisions : Commit(e))
        \/ Rebuild \/ Offer \/ Tick \/ Renew \/ Expire \/ Submit \/ Retry
        \/ Accept \/ Withdraw
Spec == Init /\ [][Step]_vars

WithinAllowance == Cardinality(Positions(journal, "WorkAuthorized")) * Cost <= Allowance
ReplayHasNoEffects == dispatched = Cardinality(Positions(journal, "TaskOffered"))
ExclusiveLease ==
    /\ Takes(journal) <= Attempts
    /\ \A i \in Positions(journal, "TaskLeased") :
           /\ journal[i - 1].kind \in {"TaskOffered", "TaskLeaseExpired"}
           /\ journal[i].generation = Takes(Previous(journal, i)) + 1
CurrentTimer ==
    \A i \in Positions(journal, "TaskLeaseExpired") :
        LET lease == journal[i - 1] IN
        /\ Active(lease)
        /\ journal[i].expires = lease.expires /\ journal[i].at >= lease.expires
        /\ journal[i].generation = lease.generation
CurrentSubmission ==
    \A i \in Positions(journal, "WorkSubmitted") :
        LET lease == journal[i - 1] IN
        /\ Active(lease) /\ journal[i].at < lease.expires
        /\ journal[i].generation = lease.generation /\ journal[i].holder = lease.holder
OriginalReceipt ==
    retry.digest # "" =>
        \E i \in Positions(journal, "WorkSubmitted") :
            retry.position = IF retry.digest = journal[i].digest THEN i ELSE 0
NoWithdrawnPublication ==
    \A i \in Positions(journal, "GuaranteePublished") :
        ~Seen(Previous(journal, i), "EvidenceWithdrawn")

\* A witness requires renewal, expiry, takeover by the other contributor,
\* successful submission, publication, withdrawal and recovery of the receipt.
NoRecoveredTakeover ==
    ~( /\ \E i \in Positions(journal, "TaskLeaseRenewed") : journal[i].generation = 1
       /\ Cardinality({journal[i].holder : i \in Positions(journal, "TaskLeased")}) = 2
       /\ Seen(journal, "GuaranteePublished") /\ retry.withdrawn
       /\ retry.position # 0 /\ retry.at >= journal[retry.position - 1].expires)
=============================================================================
