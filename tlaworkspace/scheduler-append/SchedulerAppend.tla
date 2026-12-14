-------------------------- MODULE SchedulerAppend --------------------------
EXTENDS Naturals, Sequences

CONSTANTS CheckPosition, ReplaySuffix
VARIABLES history, phase, seen, view, conflicts

vars == <<history, phase, seen, view, conflicts>>
Writers == {"remove", "resume"}

\* The retained prefix ends at a valid paused snapshot. Suffix lengths name
\* distinct subject positions in order, without doing arithmetic on NATS IDs.
Position == Len(history)
Deleted(h) == \E i \in 1..Len(h) : h[i].op = "remove"
Lifecycle == IF Deleted(history) THEN "deleted"
             ELSE IF Position = 0 THEN "paused" ELSE "enabled"

Init ==
    /\ history = <<>>
    /\ phase = [w \in Writers |-> "read"]
    /\ seen = [w \in Writers |-> 0]
    /\ view = [w \in Writers |-> "paused"]
    /\ conflicts = {}

Read(w) ==
    /\ phase[w] = "read"
    /\ seen' = [seen EXCEPT ![w] = Position]
    /\ view' = [view EXCEPT ![w] = Lifecycle]
    /\ phase' = [phase EXCEPT ![w] = "decide"]
    /\ UNCHANGED <<history, conflicts>>

Decide(w) ==
    /\ phase[w] = "decide"
    /\ LET allowed == view[w] = "paused" \/ (w = "remove" /\ view[w] = "enabled")
       IN phase' = [phase EXCEPT ![w] = IF allowed THEN "append" ELSE "rejected"]
    /\ UNCHANGED <<history, seen, view, conflicts>>

\* The comparison and the write are one atomic broker operation.
TryAppend(w) ==
    /\ phase[w] = "append"
    /\ IF CheckPosition /\ seen[w] # Position
          THEN /\ phase' = [phase EXCEPT ![w] = "conflict"]
               /\ conflicts' = conflicts \cup {w}
               /\ UNCHANGED history
          ELSE /\ history' = Append(history, [op |-> w, expected |-> seen[w]])
               /\ phase' = [phase EXCEPT ![w] = "committed"]
               /\ UNCHANGED conflicts
    /\ UNCHANGED <<seen, view>>

\* An explicit caller retry takes a new decision. The broken variant pairs
\* the paused snapshot with the latest position but skips the winning event.
Reopen(w) ==
    /\ phase[w] = "conflict"
    /\ seen' = [seen EXCEPT ![w] = Position]
    /\ view' = [view EXCEPT ![w] = IF ReplaySuffix THEN Lifecycle ELSE "paused"]
    /\ phase' = [phase EXCEPT ![w] = "decide"]
    /\ UNCHANGED <<history, conflicts>>

Step == \E w \in Writers : Read(w) \/ Decide(w) \/ TryAppend(w) \/ Reopen(w)
Spec == Init /\ [][Step]_vars /\ WF_vars(Step)

Settled == \A w \in Writers : phase[w] \in {"committed", "rejected"}
BothSettle == <>Settled
CurrentPosition == \A i \in 1..Position : history[i].expected = i - 1
NoResumeAfterRemoval ==
    \A i \in 1..Position : history[i].op = "resume" => ~Deleted(SubSeq(history, 1, i - 1))
FinalOutcome ==
    Settled => /\ phase["remove"] = "committed"
               /\ Lifecycle = "deleted"
               /\ IF phase["resume"] = "committed"
                     THEN Position = 2 /\ history[1].op = "resume" /\ history[2].op = "remove"
                     ELSE Position = 1 /\ history[1].op = "remove"

\* Reachability probes. Each negation must fail on a completed conflict path.
NoRemovalWin == ~(Settled /\ conflicts = {"resume"} /\ phase["resume"] = "rejected")
NoResumeWin == ~(Settled /\ conflicts = {"remove"} /\ Position = 2)
=============================================================================
