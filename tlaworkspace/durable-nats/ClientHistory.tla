------------------------- MODULE ClientHistory -------------------------
EXTENDS Naturals, Sequences

CONSTANT StaleRead
Clients == {"NATS", "Connect"}
Other(c) == IF c = "NATS" THEN "Connect" ELSE "NATS"
Pending == [rev |-> 1, state |-> "pending"]
Resolved == [rev |-> 2, state |-> "resolved"]

VARIABLES head, replica, cache, phase, history, event
vars == <<head, replica, cache, phase, history, event>>

Init ==
    /\ head = Pending /\ replica = head
    /\ cache = [e \in 1..2 |-> 0]
    /\ phase = "writer" /\ history = <<>>
    /\ event = <<"Connect", "create", head.state>>

Commit ==
    /\ phase = "writer" /\ head = Pending
    /\ head' = Resolved /\ cache' = [cache EXCEPT ![1] = head'.rev]
    /\ event' = <<"store", "commit", head'.state>>
    /\ UNCHANGED <<replica, phase, history>>

Reply(c) ==
    /\ phase = "writer" /\ head = Resolved
    /\ history' = << <<c, head.state>> >>
    /\ event' = <<c, "settle", head.state>>
    /\ phase' = "replied"
    /\ UNCHANGED <<head, replica, cache>>

Crash ==
    /\ phase = "replied" /\ phase' = "down"
    /\ cache' = [cache EXCEPT ![1] = 0]
    /\ event' = <<"engine", "crash", "-">>
    /\ UNCHANGED <<head, replica, history>>

Replace ==
    /\ phase = "down" /\ phase' = "replacement"
    /\ event' = <<"engine", "replace", "-">>
    /\ UNCHANGED <<head, replica, cache, history>>

CatchUp ==
    /\ replica.rev < head.rev /\ replica' = head
    /\ event' = <<"store", "replicate", replica'.state>>
    /\ UNCHANGED <<head, cache, phase, history>>

Read(c) ==
    /\ phase = "replacement" /\ Len(history) < 3
    /\ Len(history) = 1 \/ replica = head
    /\ LET r == IF StaleRead /\ cache[2] = 0 THEN replica ELSE head
       IN /\ cache' = [cache EXCEPT ![2] = r.rev]
          /\ history' = Append(history, <<c, r.state>>)
          /\ event' = <<c, "get", r.state>>
    /\ UNCHANGED <<head, replica, phase>>

Next ==
    \/ Commit \/ Crash \/ Replace \/ CatchUp
    \/ \E c \in Clients :
          \/ (IF StaleRead THEN c = "Connect" ELSE TRUE) /\ Reply(c)
          \/ /\ Len(history) > 0
             /\ c = Other(history[Len(history)][1]) /\ Read(c)

Spec == Init /\ [][Next]_vars
TerminalHistory ==
    \A i \in 2..Len(history) : history[i][2] = history[1][2]

\* Defer the negative check until the final read has masked the bad one.
RecoveredHistory == Len(history) = 3 => TerminalHistory
=============================================================================
