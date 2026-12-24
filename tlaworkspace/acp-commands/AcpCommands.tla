---------------------------- MODULE AcpCommands ----------------------------
(***************************************************************************)
(* How agent hosts consume the ACP COMMANDS stream through one shared      *)
(* JetStream durable, and where a host recreates that durable after it is  *)
(* lost (acp-nats-agent, `serve_js` and `CommandsResume`).                 *)
(*                                                                         *)
(* Commands are published to a Limits stream (a WorkQueue one for the      *)
(* "WorkQueue" design). Every host pulls from the                          *)
(* same durable. A command stays pending on the durable until a host acks  *)
(* it, and an ack names the durable generation it was delivered on: once   *)
(* that durable is gone, the ack settles nothing. A pending command can be *)
(* redelivered at any time, to any host, which covers `ack_wait` running   *)
(* out after a crash or while acks are lost in a partition.                *)
(*                                                                         *)
(* `Design` picks where a recreated durable starts:                        *)
(*   "LastSeen"      after the highest sequence the recreating host saw.   *)
(*   "OldestRunning" at the oldest command the recreating host is running, *)
(*                   else after the highest it saw.                        *)
(*   "AckFloor"      after the durable's ack floor as the recreating host  *)
(*                   last observed it, or earlier if it is running an      *)
(*                   older command.                                        *)
(*   "SharedFloor"   after the highest ack floor any host recorded in a    *)
(*                   shared store (a KV key) before pruning by it; a host  *)
(*                   starting while the durable is gone starts there too.  *)
(*   "WorkQueue"     COMMANDS uses WorkQueue retention: an ack that lands  *)
(*                   deletes the command, so every durable starts at the   *)
(*                   beginning (DeliverAll, which WorkQueue requires). A   *)
(*                   host tracks a settled command until its ack is        *)
(*                   confirmed (a double ack); an ack sent to a lost       *)
(*                   durable may or may not delete the command.            *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS
    Hosts,          \* agent hosts sharing the durable
    N,              \* commands published over the run
    MaxGen,         \* durable generations: MaxGen - 1 losses
    MaxCrashes,     \* host crashes over the run
    Design,         \* see above
    CanRestart,     \* a crashed host starts again
    CreateOnRestart, \* a host starting while the durable is gone creates it at new commands
    TrustDoubleAck  \* WorkQueue: a host takes a successful double ack as proof of deletion

ASSUME Design \in {"LastSeen", "OldestRunning", "AckFloor", "SharedFloor", "WorkQueue"}

Seqs == 1..N

VARIABLES
    published,        \* highest stream sequence
    alive,            \* the durable exists
    gen,              \* its generation
    next,             \* next sequence it delivers for the first time
    pending,          \* delivered and not acked on this generation
    removed,          \* deleted from a WorkQueue stream by an ack
    up,               \* host is running
    running,          \* commands a host is running
    deliveredOn,      \* generation a running command was dispatched from
    heldOn,           \* generation of a redelivery held to ack with the original (0: none)
    settled,          \* commands a host settled and still tracks
    lastSeen,         \* highest sequence a host received
    replayingThrough, \* last sequence a recreated durable replays to this host (0: none)
    knownFloor,       \* ack floor the host last observed
    sharedFloor,      \* highest ack floor recorded in the shared store
    subscribedAt,     \* first sequence after the host subscribed
    dispatched,       \* commands this host incarnation has dispatched
    doubleRun,        \* a host incarnation dispatched one command twice
    done,             \* commands that ran to completion somewhere
    crashes

vars == <<published, alive, gen, next, pending, removed, up, running, deliveredOn, heldOn,
          settled, lastSeen, replayingThrough, knownFloor, sharedFloor, subscribedAt,
          dispatched, doubleRun, done, crashes>>

hostState == <<running, deliveredOn, heldOn, settled, lastSeen, replayingThrough,
               knownFloor, subscribedAt, dispatched>>

Max(a, b) == IF a > b THEN a ELSE b
Min(S) == CHOOSE x \in S : \A y \in S : x <= y

\* Everything below it is acked on the live durable.
AckFloor == Min(pending \cup {next}) - 1

\* The settled commands a host keeps tracking: the ones a recreate may still
\* replay. While a replay is under way it keeps them all.
Kept(h, s, run) ==
    CASE Design = "OldestRunning" -> {x \in s : \E r \in run : r < x}
      [] Design \in {"AckFloor", "SharedFloor"} -> {x \in s : x > knownFloor[h]}
      \* Until its ack is confirmed, every durable may deliver it again.
      [] Design = "WorkQueue"     -> s
      [] OTHER                    -> {}

Pruned(h, s, run) == IF replayingThrough[h] # 0 THEN s ELSE Kept(h, s, run)

Init ==
    /\ published = 0
    /\ alive = TRUE
    /\ gen = 1
    /\ next = 1
    /\ pending = {}
    /\ removed = {}
    /\ up = [h \in Hosts |-> TRUE]
    /\ running = [h \in Hosts |-> {}]
    /\ deliveredOn = [h \in Hosts |-> [s \in Seqs |-> 0]]
    /\ heldOn = [h \in Hosts |-> [s \in Seqs |-> 0]]
    /\ settled = [h \in Hosts |-> {}]
    /\ lastSeen = [h \in Hosts |-> 0]
    /\ replayingThrough = [h \in Hosts |-> 0]
    /\ knownFloor = [h \in Hosts |-> 0]
    /\ sharedFloor = 0
    /\ subscribedAt = [h \in Hosts |-> 1]
    /\ dispatched = [h \in Hosts |-> {}]
    /\ doubleRun = FALSE
    /\ done = {}
    /\ crashes = 0

Publish ==
    /\ published < N
    /\ published' = published + 1
    /\ UNCHANGED <<alive, gen, next, pending, removed, up, hostState, sharedFloor, doubleRun, done, crashes>>

\* Host h runs s: it is tracked as running until it finishes.
Dispatch(h, s, p) ==
    /\ running' = [running EXCEPT ![h] = @ \cup {s}]
    /\ deliveredOn' = [deliveredOn EXCEPT ![h][s] = gen]
    /\ dispatched' = [dispatched EXCEPT ![h] = @ \cup {s}]
    /\ doubleRun' = (doubleRun \/ s \in dispatched[h])
    /\ pending' = p

\* What host h does with a delivery of s; p is `pending` with s delivered.
Receive(h, s, p) ==
    /\ lastSeen' = [lastSeen EXCEPT ![h] = Max(@, s)]
    /\ IF Design = "LastSeen"
       THEN \* Before #1493 a host also tracked no settled commands, and a
            \* redelivery of a running command only restarted its ack_wait, so
            \* the LastSeen results cover that receive behaviour too.
            /\ UNCHANGED <<replayingThrough, heldOn, settled, removed>>
            /\ IF s \in running[h]
               THEN /\ pending' = p
                    /\ UNCHANGED <<running, deliveredOn, dispatched, doubleRun>>
               ELSE Dispatch(h, s, p)
       ELSE LET replayEnds == replayingThrough[h] # 0 /\ s >= replayingThrough[h]
            IN /\ replayingThrough' = [replayingThrough EXCEPT ![h] = IF replayEnds THEN 0 ELSE @]
               /\ CASE s \in running[h] ->
                         \* Held, and acked with the original.
                         /\ heldOn' = [heldOn EXCEPT ![h][s] = gen]
                         /\ pending' = p
                         /\ UNCHANGED <<running, deliveredOn, dispatched, doubleRun>>
                    [] s \in settled[h] ->
                         \* Already settled here: acked without running.
                         /\ pending' = p \ {s}
                         /\ UNCHANGED <<running, deliveredOn, heldOn, dispatched, doubleRun>>
                    [] OTHER -> Dispatch(h, s, p) /\ heldOn' = heldOn
               \* On a WorkQueue stream the ack of a settled command lands on the
               \* live durable and deletes it, and the host learns so.
               /\ LET confirmed == Design = "WorkQueue" /\ s \in settled[h] /\ s \notin running[h]
                  IN /\ removed' = IF confirmed THEN removed \cup {s} ELSE removed
                     \* The replay is over: settled commands it could reach may go.
                     /\ settled' = [settled EXCEPT ![h] =
                           (IF replayEnds THEN Kept(h, @, running'[h]) ELSE @) \ (IF confirmed THEN {s} ELSE {})]

\* The durable delivers s to h: the next new command, or a pending one again.
Deliver(h, s) ==
    /\ alive
    /\ up[h]
    /\ \/ /\ s = next
          /\ next <= published
          /\ s \notin removed
          /\ next' = next + 1
          /\ Receive(h, s, pending \cup {s})
       \/ /\ s \in pending
          /\ next' = next
          /\ Receive(h, s, pending)
    /\ UNCHANGED <<published, alive, gen, up, knownFloor, sharedFloor, subscribedAt, done, crashes>>

\* Host h finishes s and acks it, and a held redelivery of it, on the
\* generations they came from.
Finish(h, s) ==
    /\ up[h]
    /\ s \in running[h]
    /\ LET run == running[h] \ {s}
           gens == {deliveredOn[h][s], heldOn[h][s]}
           landed == alive /\ gen \in gens
       IN /\ running' = [running EXCEPT ![h] = run]
          /\ pending' = IF landed THEN pending \ {s} ELSE pending
          /\ deliveredOn' = [deliveredOn EXCEPT ![h][s] = 0]
          /\ heldOn' = [heldOn EXCEPT ![h][s] = 0]
          /\ IF Design = "WorkQueue"
             THEN \* An ack that lands deletes it, so nothing delivers it again.
                  \* An ack sent to a lost durable may still delete it, but the
                  \* host cannot tell, so it keeps tracking the command until it
                  \* sees it gone. A double ack is no such proof: while no durable
                  \* exists, NATS 2.14 answers it without deleting the command.
                  /\ \E deleted \in BOOLEAN :
                        removed' = IF landed \/ (alive /\ deleted) THEN removed \cup {s} ELSE removed
                  /\ \E answered \in BOOLEAN :
                        settled' = [settled EXCEPT ![h] =
                            IF landed \/ (TrustDoubleAck /\ ~alive /\ answered) THEN @ ELSE @ \cup {s}]
             ELSE /\ removed' = removed
                  /\ settled' = [settled EXCEPT ![h] = Pruned(h, @ \cup {s}, run)]
    /\ done' = done \cup {s}
    /\ UNCHANGED <<published, alive, gen, next, up, lastSeen,
                   replayingThrough, knownFloor, sharedFloor, subscribedAt, dispatched, doubleRun, crashes>>

\* Host h reads the durable's ack floor (consumer info) and, with a shared
\* store, records it there before pruning by it.
ObserveFloor(h) ==
    /\ alive
    /\ up[h]
    /\ Design \in {"AckFloor", "SharedFloor"}
    /\ knownFloor' = [knownFloor EXCEPT ![h] = Max(@, AckFloor)]
    /\ sharedFloor' = IF Design = "SharedFloor" THEN Max(sharedFloor, AckFloor) ELSE sharedFloor
    /\ settled' = [settled EXCEPT ![h] = Pruned(h, @, running[h])]
    /\ UNCHANGED <<published, alive, gen, next, pending, removed, up, running, deliveredOn, heldOn,
                   lastSeen, replayingThrough, subscribedAt, dispatched, doubleRun, done, crashes>>

LoseDurable ==
    /\ alive
    /\ gen < MaxGen
    /\ alive' = FALSE
    /\ pending' = {}
    /\ UNCHANGED <<published, gen, next, removed, up, hostState, sharedFloor, doubleRun, done, crashes>>

\* Where host h starts a recreated durable.
RecreateStart(h) ==
    LET afterSeen == IF lastSeen[h] > 0 THEN lastSeen[h] + 1 ELSE subscribedAt[h]
    IN CASE Design = "LastSeen" -> afterSeen
         [] Design = "OldestRunning" ->
              IF running[h] # {} THEN Min(running[h]) ELSE afterSeen
         [] Design = "AckFloor" -> Min({knownFloor[h] + 1} \cup running[h])
         \* Everything at or below the floor is acked, even one still running
         \* after a redelivery, so the floor alone is enough.
         [] Design = "SharedFloor" -> sharedFloor + 1
         [] Design = "WorkQueue" -> 1

\* The first host to notice the loss recreates the durable; the others bind to it.
Recreate(h) ==
    /\ ~alive
    /\ up[h]
    /\ LET start == RecreateStart(h)
       IN /\ next' = start
          /\ replayingThrough' = [replayingThrough EXCEPT ![h] =
                IF start <= lastSeen[h] THEN lastSeen[h] ELSE @]
    /\ alive' = TRUE
    /\ gen' = gen + 1
    /\ pending' = {}
    /\ UNCHANGED <<published, removed, up, running, deliveredOn, heldOn, settled, lastSeen,
                   knownFloor, sharedFloor, subscribedAt, dispatched, doubleRun, done, crashes>>

\* A crash loses everything the host held; its running commands stay unsettled.
Crash(h) ==
    /\ up[h]
    /\ crashes < MaxCrashes
    /\ up' = [up EXCEPT ![h] = FALSE]
    /\ running' = [running EXCEPT ![h] = {}]
    /\ deliveredOn' = [deliveredOn EXCEPT ![h] = [s \in Seqs |-> 0]]
    /\ heldOn' = [heldOn EXCEPT ![h] = [s \in Seqs |-> 0]]
    /\ settled' = [settled EXCEPT ![h] = {}]
    /\ lastSeen' = [lastSeen EXCEPT ![h] = 0]
    /\ replayingThrough' = [replayingThrough EXCEPT ![h] = 0]
    /\ dispatched' = [dispatched EXCEPT ![h] = {}]
    /\ crashes' = crashes + 1
    /\ UNCHANGED <<published, alive, gen, next, pending, removed, knownFloor, sharedFloor, subscribedAt,
                   doubleRun, done>>

\* A host starts again and binds to the durable, reading its ack floor.
Restart(h) ==
    /\ CanRestart
    /\ ~up[h]
    /\ alive
    /\ up' = [up EXCEPT ![h] = TRUE]
    /\ subscribedAt' = [subscribedAt EXCEPT ![h] = published + 1]
    /\ knownFloor' = [knownFloor EXCEPT ![h] = Max(@, AckFloor)]
    /\ UNCHANGED <<published, alive, gen, next, pending, removed, running, deliveredOn, heldOn, settled,
                   lastSeen, replayingThrough, sharedFloor, dispatched, doubleRun, done, crashes>>

\* A host starting while the durable is gone creates it: at new commands
\* (`agent_commands_consumer`, DeliverPolicy::New), or after the shared floor.
RestartCreating(h) ==
    /\ CanRestart
    /\ CreateOnRestart
    /\ ~up[h]
    /\ ~alive
    /\ up' = [up EXCEPT ![h] = TRUE]
    /\ subscribedAt' = [subscribedAt EXCEPT ![h] = published + 1]
    /\ LET start == CASE Design = "SharedFloor" -> sharedFloor + 1
                       [] Design = "WorkQueue" -> 1
                       [] OTHER -> published + 1
       IN /\ next' = start
          /\ knownFloor' = [knownFloor EXCEPT ![h] = start - 1]
    /\ alive' = TRUE
    /\ gen' = gen + 1
    /\ pending' = {}
    /\ UNCHANGED <<published, removed, running, deliveredOn, heldOn, settled, lastSeen,
                   replayingThrough, sharedFloor, dispatched, doubleRun, done, crashes>>

\* The durable moves past a command an ack deleted from a WorkQueue stream.
SkipRemoved ==
    /\ alive
    /\ next <= published
    /\ next \in removed
    /\ next' = next + 1
    /\ UNCHANGED <<published, alive, gen, pending, removed, up, hostState, sharedFloor, doubleRun, done,
                   crashes>>

Next ==
    \/ Publish
    \/ LoseDurable
    \/ SkipRemoved
    \/ \E h \in Hosts :
          \/ Recreate(h)
          \/ ObserveFloor(h)
          \/ Crash(h)
          \/ Restart(h)
          \/ RestartCreating(h)
          \/ \E s \in Seqs : Deliver(h, s) \/ Finish(h, s)

Spec == Init /\ [][Next]_vars

\* Hosts are interchangeable, so TLC checks one ordering of them.
Symmetry == Permutations(Hosts)

----------------------------------------------------------------------------
(* Properties *)

TypeOK ==
    /\ published \in 0..N
    /\ next \in 1..(N + 1)
    /\ pending \subseteq Seqs
    /\ removed \subseteq done
    /\ done \subseteq Seqs
    /\ \A h \in Hosts : running[h] \subseteq Seqs /\ settled[h] \subseteq Seqs

\* Every published command has run, is running on a live host, or is still
\* coming from the durable. Otherwise no host will ever receive it.
NoStrandedCommand ==
    alive =>
        \A s \in 1..published :
            \/ s \in done
            \/ s \in pending
            \/ s >= next
            \/ \E h \in Hosts : up[h] /\ s \in running[h]

\* One host incarnation never runs the same command twice. Another host may,
\* as it would after this host's ack_wait.
NoDoubleRunOnAHost == ~doubleRun

=============================================================================
