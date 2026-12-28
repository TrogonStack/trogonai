---------------------------- MODULE Conflict ----------------------------
\* Two engines commit to one origin on a replicated stream. Each saves its
\* request, publishes, then clears its own outbox entry.
EXTENDS Naturals

CONSTANT Fault
VARIABLES head, inflight, op, view, tries, lost, waited
vars == <<head, inflight, op, view, tries, lost, waited>>

Engines == {1, 2}
Budget == 2
None == 0
NoWrite == [engine |-> None, base |-> 0]
Unread == 99

Init ==
    /\ head = 1 /\ inflight = NoWrite /\ lost = FALSE
    /\ op = [e \in Engines |-> "save"]
    /\ view = [e \in Engines |-> Unread]
    /\ tries = [e \in Engines |-> 0]
    /\ waited = [e \in Engines |-> FALSE]

Busy(e) == op[e] \in {"save", "clear"} /\ inflight.engine # e

\* Reads return the committed head. A write still in flight is invisible, so
\* a retry can read the revision that was just refused.
Load(e) ==
    /\ Busy(e) /\ view[e] = Unread
    /\ view' = [view EXCEPT ![e] = head]
    /\ UNCHANGED <<head, inflight, op, tries, lost, waited>>

\* The leader proposes one write per subject at a time.
Propose(e) ==
    /\ Busy(e) /\ view[e] # Unread /\ inflight = NoWrite
    /\ view[e] = head \/ (Fault = "Unconditional" /\ waited[e])
    /\ inflight' = [engine |-> e, base |-> view[e]]
    /\ UNCHANGED <<head, op, view, tries, lost, waited>>

\* 10164: another write to the subject is in flight. 10071: the revision is
\* no longer the committed head.
Codes(e) ==
    (IF inflight # NoWrite THEN {10164} ELSE {})
        \cup (IF view[e] # head THEN {10071} ELSE {})
Recognized(code) == code = 10071 \/ (code = 10164 /\ Fault # "UnknownCode")

GiveUp(e) == IF op[e] = "save" THEN "failed" ELSE "stranded"

Refuse(e, code) ==
    /\ Busy(e) /\ view[e] # Unread /\ code \in Codes(e)
    /\ IF Recognized(code) /\ tries[e] < Budget
       THEN /\ tries' = [tries EXCEPT ![e] = @ + 1]
            /\ UNCHANGED op
       ELSE /\ op' = [op EXCEPT ![e] = GiveUp(e)]
            /\ UNCHANGED tries
    /\ waited' = [waited EXCEPT ![e] = @ \/ code = 10164]
    /\ view' = [view EXCEPT ![e] =
                    IF Fault = "Unconditional" THEN @ ELSE Unread]
    /\ UNCHANGED <<head, inflight, lost>>

Commit ==
    /\ inflight # NoWrite
    /\ LET e == inflight.engine IN
       /\ op' = [op EXCEPT ![e] = IF @ = "save" THEN "clear" ELSE "done"]
       /\ view' = [view EXCEPT ![e] = Unread]
       /\ tries' = [tries EXCEPT ![e] = 0]
    /\ lost' = (lost \/ inflight.base # head)
    /\ head' = head + 1 /\ inflight' = NoWrite
    /\ UNCHANGED waited

Next ==
    \/ \E e \in Engines:
        Load(e) \/ Propose(e) \/ (\E code \in Codes(e): Refuse(e, code))
    \/ Commit
Spec == Init /\ [][Next]_vars

\* A stale revision is retried until the budget runs out, under either code.
ConflictNeverFailsRequest == \A e \in Engines: op[e] = "failed" => tries[e] = Budget
\* A stranded entry waits for the outbox lease, so it has the same bound.
ConflictNeverStrandsOutbox == \A e \in Engines: op[e] = "stranded" => tries[e] = Budget
\* Recognizing the code must not weaken the condition on the write.
EveryCommitExtendsHead == ~lost

\* Reachability check: a request refused with 10164 still completes.
NoInFlightRecovery == ~(\E e \in Engines: waited[e] /\ op[e] = "done")
=============================================================================
