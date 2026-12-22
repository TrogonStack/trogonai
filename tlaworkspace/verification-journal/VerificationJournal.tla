------------------------ MODULE VerificationJournal ------------------------
EXTENDS Naturals, Sequences

CONSTANT Fault
VARIABLES journal, phase, head, proposal, lost, reply
vars == <<journal, phase, head, proposal, lost, reply>>

\* Assume a complete retained project prefix and atomic compare-and-append
\* across the matching subjects. Each command has fixed identity and payload.
\* Start with an eligible release. Allow one lost acknowledgement after commit,
\* no broker deduplication and a fair retry. Intent execution is outside the model.
Approved == [command |-> "approve", event |-> "ReleaseApproved",
             result |-> "accepted", intent |-> "evaluate rollout"]
Refused == [command |-> "approve", event |-> "none",
            result |-> "withdrawn", intent |-> "none"]
Withdrawn == [command |-> "withdraw", event |-> "EvidenceWithdrawn",
              result |-> "accepted", intent |-> "review impact"]

Init ==
    /\ journal = <<>>
    /\ phase = "read"
    /\ head = 0
    /\ proposal = Refused
    /\ lost = FALSE
    /\ reply = 0

WithdrawalPresent == \E i \in DOMAIN journal : journal[i] = Withdrawn
Results == {i \in DOMAIN journal : journal[i].command = "approve"}

\* The independent Project writer reads the latest prefix and commits in
\* one step. Its withdrawal can precede or follow any Release writer step.
Withdraw ==
    /\ ~WithdrawalPresent
    /\ journal' = Append(journal, Withdrawn)
    /\ UNCHANGED <<phase, head, proposal, lost, reply>>

Replay ==
    /\ phase = "read"
    /\ head' = Len(journal)
    /\ IF Results # {} /\ Fault # "refreshAfterLoss"
          THEN /\ reply' = CHOOSE i \in Results : TRUE
               /\ phase' = "done"
               /\ UNCHANGED proposal
          ELSE /\ proposal' = IF lost /\ Fault = "refreshAfterLoss" THEN proposal
                              ELSE IF WithdrawalPresent THEN Refused ELSE Approved
               /\ phase' = "publish"
               /\ UNCHANGED reply
    /\ UNCHANGED <<journal, lost>>

\* Prefix lengths abstract equality of the last matching JetStream sequence.
\* A guard on the Release subject alone ignores intervening Project events.
Matches ==
    IF Fault = "targetOnly"
    THEN \A i \in (head + 1)..Len(journal) : journal[i].event # "ReleaseApproved"
    ELSE head = Len(journal)

Publish ==
    /\ phase = "publish"
    /\ Matches
    /\ journal' = Append(journal, IF Fault = "splitIntent" /\ proposal = Approved
                                  THEN [proposal EXCEPT !.intent = "none"] ELSE proposal)
    /\ \/ /\ phase' = "done"
          /\ reply' = Len(journal')
          /\ UNCHANGED lost
       \/ /\ ~lost
          /\ lost' = TRUE
          /\ phase' = "read"
          /\ UNCHANGED reply
    /\ UNCHANGED <<head, proposal>>

Conflict ==
    /\ phase = "publish"
    /\ ~Matches
    /\ phase' = "read"
    /\ UNCHANGED <<journal, head, proposal, lost, reply>>

Step == Withdraw \/ Replay \/ Publish \/ Conflict
Spec == Init /\ [][Step]_vars /\ WF_vars(Step)

NoStaleApproval ==
    \A i, j \in DOMAIN journal :
        (i < j /\ journal[i] = Withdrawn) => journal[j].event # "ReleaseApproved"
OneResultPerCommand ==
    \A i, j \in DOMAIN journal : journal[i].command = journal[j].command => i = j
ReceiptMatchesHistory ==
    phase = "done" => /\ reply \in Results
                      /\ journal[reply] = proposal
                      /\ (journal[reply] = Refused <=>
                             \E j \in 1..(reply - 1) : journal[j] = Withdrawn)
IntentMatchesDecision ==
    \A i \in DOMAIN journal : journal[i] \in {Approved, Refused, Withdrawn}
Terminates == <>(phase = "done")

\* A retry can recover its original approval even after evidence withdrawal.
NoRecoveredApproval ==
    ~(lost /\ phase = "done" /\ reply = 1 /\ head = 2 /\ journal = <<Approved, Withdrawn>>)
=============================================================================
