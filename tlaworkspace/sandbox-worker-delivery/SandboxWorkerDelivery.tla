----------------------- MODULE SandboxWorkerDelivery -----------------------
\* One lease, initially running. Broker A may send a pause, broker B may take
\* over that pause, and a resume can start once the current pause is acknowledged.
\* Tokens are ordered by (operation position on this lease, claim generation).
\* Positions and worker fences are candidate protocol features. The Rust
\* SandboxFreezeRequest currently carries a lease ID and the subject names the verb.
EXTENDS Naturals

CONSTANTS Fence, CanRestart
ASSUME Fence \in {"SendOnly", "OnReceipt", "OnApplyVolatile", "OnApplyDurable"}
ASSUME CanRestart \in BOOLEAN

Initial == <<0, 0>>
ResumeToken == <<2, 1>>
Tokens == {<<1, 1>>, <<1, 2>>, ResumeToken}
AtLeast(t, w) == t[1] > w[1] \/ (t[1] = w[1] /\ t[2] >= w[2])

VARIABLES completed, pauseGen, sent, wire, ready, replies, running, watermark, restarted
vars == <<completed, pauseGen, sent, wire, ready, replies, running, watermark, restarted>>

Init ==
    /\ completed = 0 /\ pauseGen = 1
    /\ sent = {} /\ wire = {} /\ ready = {} /\ replies = {}
    /\ running = TRUE /\ watermark = Initial /\ restarted = FALSE

Current == CASE completed = 0 -> <<1, pauseGen>>
             [] completed = 1 -> ResumeToken
             [] OTHER -> Initial

\* Every variant checks the current claim at send. Each attempt sends once.
Send(t) ==
    /\ t = Current /\ t \notin sent
    /\ sent' = sent \cup {t} /\ wire' = wire \cup {t}
    /\ UNCHANGED <<completed, pauseGen, ready, replies, running, watermark, restarted>>

TakeOver ==
    /\ completed = 0 /\ pauseGen = 1 /\ pauseGen' = 2
    /\ UNCHANGED <<completed, sent, wire, ready, replies, running, watermark, restarted>>

\* A request can wait in the transport, then again in the worker's queue.
Receive(t) ==
    /\ t \in wire /\ wire' = wire \ {t}
    /\ LET accept == Fence # "OnReceipt" \/ AtLeast(t, watermark)
       IN /\ ready' = IF accept THEN ready \cup {t} ELSE ready
          /\ watermark' = IF accept /\ Fence = "OnReceipt" THEN t ELSE watermark
    /\ UNCHANGED <<completed, pauseGen, sent, replies, running, restarted>>

Apply(t) ==
    /\ t \in ready /\ ready' = ready \ {t}
    /\ LET checkHere == Fence \in {"OnApplyVolatile", "OnApplyDurable"}
           accept == ~checkHere \/ AtLeast(t, watermark)
       IN /\ running' = IF accept THEN t = ResumeToken ELSE running
          /\ replies' = IF accept THEN replies \cup {t} ELSE replies
          /\ watermark' = IF accept /\ checkHere THEN t ELSE watermark
    /\ UNCHANGED <<completed, pauseGen, sent, wire, restarted>>

\* Only the current attempt can finish the operation in the broker's journal.
Ack(t) ==
    /\ t \in replies /\ replies' = replies \ {t}
    /\ completed' = IF t = Current THEN completed + 1 ELSE completed
    /\ UNCHANGED <<pauseGen, sent, wire, ready, running, watermark, restarted>>

\* The sandbox survives the worker process. Unapplied requests are redelivered.
Restart ==
    /\ CanRestart /\ ~restarted /\ restarted' = TRUE
    /\ wire' = wire \cup ready /\ ready' = {}
    /\ watermark' = IF Fence = "OnApplyVolatile" THEN Initial ELSE watermark
    /\ UNCHANGED <<completed, pauseGen, sent, replies, running>>

Next == TakeOver \/ Restart \/ \E t \in Tokens : Send(t) \/ Receive(t) \/ Apply(t) \/ Ack(t)
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ \A t \in Tokens :
    WF_vars(Send(t)) /\ WF_vars(Receive(t)) /\ WF_vars(Apply(t)) /\ WF_vars(Ack(t))

TypeOK ==
    /\ completed \in 0..2 /\ pauseGen \in 1..2
    /\ sent \subseteq Tokens /\ wire \subseteq sent /\ ready \subseteq sent /\ replies \subseteq sent
    /\ running \in BOOLEAN /\ watermark \in Tokens \cup {Initial} /\ restarted \in BOOLEAN

\* From the instant the worker resumes the sandbox, an older pause may never undo it.
ResumePreserved == (ResumeToken \in replies \/ completed = 2) => running
BothFinish == <>(completed = 2)
=============================================================================
