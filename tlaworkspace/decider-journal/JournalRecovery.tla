-------------------------- MODULE JournalRecovery --------------------------
EXTENDS Naturals, Sequences, FiniteSets, TLC

CONSTANTS Fault, Witness
VARIABLES journal, settled, receipt, first, history, sent, delivered, accepted,
          phase, local, attempts, crashed, prepareLost, settleLost, success,
          crashRequest, crashStage, crashReloaded, prepareReloaded, settleReloaded, settleRead

vars == <<journal, settled, receipt, first, history, sent, delivered, accepted,
          phase, local, attempts, crashed, prepareLost, settleLost, success,
          crashRequest, crashStage, crashReloaded, prepareReloaded, settleReloaded, settleRead>>
Workers == {1, 2}
Messages == Workers \X {1, 2}
Batch(request) == <<request, request + 2>>
Exact(request) == request \in Workers /\ Len(history) >= 2
                  /\ SubSeq(history, 1, 2) = Batch(request)
Terminal == {"done", "unknown"}

\* Witness-only ghost state does not alter protocol transitions. Each config
\* selects its observation to avoid multiplying unrelated historical evidence.
CrashStage(w) ==
    IF settled THEN "confirmed"
    ELSE IF Exact(journal) THEN "committed"
    ELSE IF \E message \in Messages : message[1] = w /\ sent[message] = journal
                                        /\ message \notin delivered THEN "inflight"
    ELSE IF \A message \in Messages : sent[message] = 0
         THEN "prepared" ELSE "other"
WatchCrash(w) == journal # 0 /\ local[w] = journal
                 /\ phase[w] \in {"inspect", "settle", "validate"}
                 /\ (Witness = "crash" \/ Witness = CrashStage(w))
Recovered(w, request) == request # 0 /\ phase[w] = "done"
                         /\ local[w] = request /\ journal = request
                         /\ settled /\ Exact(request) /\ receipt = 2

\* One command key, two different candidate envelopes, original guard zero.
\* Journal CAS and whole-batch conditional append are atomic specifications.
\* Retained histories cannot truncate and committed positions never return to
\* the original guard. There is no broker deduplication, TTL or journal deletion.
\* Requests can remain in flight across a worker crash. Each worker can crash
\* once and send twice: these bounds make exhaustive exploration finite.
Init ==
    /\ journal = 0 /\ settled = FALSE /\ receipt = 0 /\ first = 0
    /\ history = <<>> /\ sent = [m \in Messages |-> 0]
    /\ delivered = {} /\ accepted = 0
    /\ phase = [w \in Workers |-> "load"]
    /\ local = [w \in Workers |-> 0]
    /\ attempts = [w \in Workers |-> 0]
    /\ crashed = [w \in Workers |-> FALSE]
    /\ prepareLost = [w \in Workers |-> 0]
    /\ settleLost = [w \in Workers |-> 0] /\ success = {}
    /\ crashRequest = [w \in Workers |-> 0]
    /\ crashStage = [w \in Workers |-> "none"]
    /\ crashReloaded = {} /\ prepareReloaded = {} /\ settleReloaded = {}
    /\ settleRead = {}

Load(w) ==
    /\ phase[w] = "load"
    /\ local' = [local EXCEPT ![w] = journal]
    /\ phase' = [phase EXCEPT ![w] = IF journal = 0 THEN "prepare" ELSE "inspect"]
    /\ crashReloaded' = IF crashRequest[w] # 0 /\ crashRequest[w] = journal
                           THEN crashReloaded \cup {w} ELSE crashReloaded
    /\ prepareReloaded' = IF prepareLost[w] # 0 /\ prepareLost[w] = journal
                             THEN prepareReloaded \cup {w} ELSE prepareReloaded
    /\ settleReloaded' = IF settleLost[w] # 0 /\ settleLost[w] = journal
                            THEN settleReloaded \cup {w} ELSE settleReloaded
    /\ UNCHANGED <<journal, settled, receipt, first, history, sent, delivered, accepted,
                    attempts, crashed, prepareLost, settleLost, success, crashRequest,
                    crashStage, settleRead>>

Prepare(w) ==
    /\ phase[w] = "prepare"
    /\ \E reply \in BOOLEAN :
        /\ journal' = IF journal = 0 \/ Fault = "replacePrepared" THEN w ELSE journal
        /\ first' = IF first = 0 THEN w ELSE first
        /\ phase' = [phase EXCEPT ![w] = "load"]
        /\ prepareLost' = IF Witness = "prepareReply" /\ ~reply /\ journal = 0
                            THEN [prepareLost EXCEPT ![w] = w] ELSE prepareLost
        /\ prepareReloaded' = IF Witness = "prepareReply" /\ ~reply /\ journal = 0
                                THEN prepareReloaded \ {w} ELSE prepareReloaded
    /\ UNCHANGED <<settled, receipt, history, sent, delivered, accepted, local, attempts,
                    crashed, settleLost, success, crashRequest, crashStage,
                    crashReloaded, settleReloaded, settleRead>>

Send(w) ==
    /\ phase[w] = "inspect" /\ ~settled /\ ~Exact(journal)
    /\ attempts[w] < 2
    /\ LET request == IF Fault = "localCandidate" THEN w ELSE local[w]
           message == <<w, attempts[w] + 1>>
       IN /\ request \in Workers
          /\ sent' = [sent EXCEPT ![message] = request]
    /\ attempts' = [attempts EXCEPT ![w] = @ + 1]
    /\ phase' = [phase EXCEPT ![w] = "inspect"]
    /\ UNCHANGED <<journal, settled, receipt, first, history, delivered, accepted, local,
                    crashed, prepareLost, settleLost, success, crashRequest,
                    crashStage, crashReloaded, prepareReloaded, settleReloaded,
                    settleRead>>

SendBeforePrepare(w) ==
    /\ Fault = "beforePrepare" /\ phase[w] = "prepare" /\ attempts[w] < 2
    /\ sent' = [sent EXCEPT ![<<w, attempts[w] + 1>>] = w]
    /\ attempts' = [attempts EXCEPT ![w] = @ + 1]
    /\ UNCHANGED <<journal, settled, receipt, first, history, delivered, accepted, phase,
                    local, crashed, prepareLost, settleLost, success, crashRequest,
                    crashStage, crashReloaded, prepareReloaded, settleReloaded,
                    settleRead>>

Deliver(message) ==
    /\ sent[message] # 0 /\ message \notin delivered
    /\ LET request == sent[message]
           writes == history = <<>> \/ Fault = "refreshGuard"
       IN /\ history' = IF writes THEN history \o Batch(request) ELSE history
          /\ accepted' = IF writes THEN accepted + 1 ELSE accepted
    /\ delivered' = delivered \cup {message}
    /\ UNCHANGED <<journal, settled, receipt, first, sent, phase, local, attempts, crashed,
                    prepareLost, settleLost, success, crashRequest, crashStage,
                    crashReloaded, prepareReloaded, settleReloaded, settleRead>>

\* One unrelated append can consume the guard or follow the original batch.
Compete ==
    /\ 9 \notin {history[i] : i \in 1..Len(history)}
    /\ history' = Append(history, 9)
    /\ UNCHANGED <<journal, settled, receipt, first, sent, delivered, accepted, phase, local,
                    attempts, crashed, prepareLost, settleLost, success, crashRequest,
                    crashStage, crashReloaded, prepareReloaded, settleReloaded,
                    settleRead>>

Inspect(w) ==
    /\ phase[w] = "inspect"
    /\ ~(settled /\ Exact(journal) /\ receipt = 2)
    /\ phase' = [phase EXCEPT ![w] =
           IF Exact(journal) /\ (~settled \/ receipt = 2) THEN "settle"
           ELSE IF Fault = "forgedConfirmation" /\ journal # 0 THEN "settle"
           ELSE IF history # <<>> \/ attempts[w] = 2 \/ settled THEN "unknown"
           ELSE "inspect"]
    /\ UNCHANGED <<journal, settled, receipt, first, history, sent, delivered, accepted,
                    local, attempts, crashed, prepareLost, settleLost, success,
                    crashRequest, crashStage, crashReloaded, prepareReloaded,
                    settleReloaded, settleRead>>

Settle(w) ==
    /\ phase[w] = "settle" /\ journal # 0
    /\ (Exact(journal) \/ Fault = "forgedConfirmation")
    /\ \E reply \in BOOLEAN :
        /\ settled' = TRUE /\ receipt' = 2
        /\ phase' = [phase EXCEPT ![w] = IF reply THEN "validate" ELSE "load"]
        /\ settleLost' = IF Witness = "settleReply" /\ ~reply
                           THEN [settleLost EXCEPT ![w] = journal] ELSE settleLost
        /\ settleReloaded' = IF Witness = "settleReply" /\ ~reply
                               THEN settleReloaded \ {w} ELSE settleReloaded
        /\ settleRead' = IF Witness = "settleReply" /\ ~reply
                           THEN settleRead \ {w} ELSE settleRead
    /\ UNCHANGED <<journal, first, history, sent, delivered, accepted, local, attempts,
                    crashed, prepareLost, success, crashRequest, crashStage,
                    crashReloaded, prepareReloaded>>

Validate(w) ==
    /\ phase[w] = "validate" /\ settled
    /\ phase' = [phase EXCEPT ![w] = IF Exact(journal) /\ receipt = 2 THEN "done" ELSE "unknown"]
    /\ success' = IF Exact(journal) /\ receipt = 2 THEN success \cup {w} ELSE success
    /\ UNCHANGED <<journal, settled, receipt, first, history, sent, delivered, accepted,
                    local, attempts, crashed, prepareLost, settleLost, crashRequest,
                    crashStage, crashReloaded, prepareReloaded, settleReloaded,
                    settleRead>>

\* A lost settle reply is resolved from the retained record and exact history.
ReadConfirmed(w) ==
    /\ phase[w] = "inspect" /\ settled /\ Exact(journal) /\ receipt = 2
    /\ phase' = [phase EXCEPT ![w] = "done"]
    /\ success' = success \cup {w}
    /\ settleRead' = IF w \in settleReloaded /\ settleLost[w] = journal
                         THEN settleRead \cup {w} ELSE settleRead
    /\ UNCHANGED <<journal, settled, receipt, first, history, sent, delivered, accepted,
                    local, attempts, crashed, prepareLost, settleLost, crashRequest,
                    crashStage, crashReloaded, prepareReloaded, settleReloaded>>

Crash(w) ==
    /\ ~crashed[w]
    /\ crashed' = [crashed EXCEPT ![w] = TRUE]
    /\ local' = [local EXCEPT ![w] = 0]
    /\ phase' = [phase EXCEPT ![w] = "load"]
    /\ journal' = IF Fault = "forgetOnCrash" THEN 0 ELSE journal
    /\ settled' = IF Fault = "forgetOnCrash" THEN FALSE ELSE settled
    /\ receipt' = IF Fault = "forgetOnCrash" THEN 0 ELSE receipt
    /\ crashRequest' = [crashRequest EXCEPT ![w] = IF WatchCrash(w) THEN journal ELSE 0]
    /\ crashStage' = [crashStage EXCEPT ![w] = IF WatchCrash(w) THEN CrashStage(w) ELSE "none"]
    /\ crashReloaded' = crashReloaded \ {w}
    /\ UNCHANGED <<first, history, sent, delivered, accepted, attempts, prepareLost,
                    settleLost, success, prepareReloaded, settleReloaded, settleRead>>

Step == (\E w \in Workers : Load(w) \/ Prepare(w) \/ Send(w) \/ Inspect(w)
                           \/ Settle(w) \/ Validate(w) \/ ReadConfirmed(w)
                           \/ Crash(w) \/ SendBeforePrepare(w))
        \/ (\E message \in Messages : Deliver(message)) \/ Compete

\* Safety permits unknown. No fixed timeout is a proof of rejection.
Spec == Init /\ [][Step]_vars
\* Progress additionally assumes each enabled worker and sent request eventually
\* runs, backend operations return, and crashes are bounded as specified above.
FairSpec == Spec /\ (\A w \in Workers :
    WF_vars(Load(w)) /\ WF_vars(Prepare(w)) /\ WF_vars(Send(w))
    /\ WF_vars(Inspect(w)) /\ WF_vars(Settle(w)) /\ WF_vars(Validate(w))
    /\ WF_vars(ReadConfirmed(w)))
    /\ (\A message \in Messages : WF_vars(Deliver(message)))

JournalBeforeSend == \A message \in Messages :
    sent[message] # 0 => journal # 0 /\ sent[message] = journal
ImmutablePreparation == first # 0 => journal = first
AtMostOnce == accepted <= 1
ConfirmedExact == settled => Exact(journal) /\ receipt = 2
SuccessConfirmed == success # {} => settled /\ Exact(journal) /\ receipt = 2
Terminates == <> (\A w \in Workers : phase[w] \in Terminal)
NoRecoveredCrash == ~(\E w \in Workers : w \in crashReloaded
                           /\ Recovered(w, crashRequest[w]))
NoRecoveredPreparedCrash == ~(\E w \in Workers : crashStage[w] = "prepared"
    /\ w \in crashReloaded /\ Recovered(w, crashRequest[w]))
NoRecoveredInFlightCrash == ~(\E w \in Workers : crashStage[w] = "inflight"
    /\ w \in crashReloaded /\ Recovered(w, crashRequest[w]))
NoRecoveredCommittedCrash == ~(\E w \in Workers : crashStage[w] = "committed"
    /\ w \in crashReloaded /\ Recovered(w, crashRequest[w]))
NoRecoveredConfirmedCrash == ~(\E w \in Workers : crashStage[w] = "confirmed"
    /\ w \in crashReloaded /\ Recovered(w, crashRequest[w]))
NoRecoveredPrepareReply == ~(\E w \in Workers : w \in prepareReloaded
                               /\ Recovered(w, prepareLost[w]))
NoRecoveredSettleReply == ~(\E w \in Workers : w \in settleReloaded
    /\ w \in settleRead /\ Recovered(w, settleLost[w]))
=============================================================================
