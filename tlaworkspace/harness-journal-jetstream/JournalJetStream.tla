-------------------------- MODULE JournalJetStream --------------------------
(***************************************************************************)
(* A JournalStore on one NATS JetStream stream, below the contract that    *)
(* JournalHandoff checks: how a writer reads the journal head and fences   *)
(* older writers when the store is a replicated stream rather than one     *)
(* locked transaction.                                                     *)
(*                                                                         *)
(* Layout (the 2026-11-27 spike): a journal is the subjects                *)
(* {prefix}.{id}.ev (events) and {prefix}.{id}.ep (writer-epoch markers).  *)
(* Every record carries the head it leaves behind (epoch and sequence) in  *)
(* its headers. Every publish carries one guard,                           *)
(* Nats-Expected-Last-Subject-Sequence on {prefix}.{id}.*, so the leader   *)
(* refuses it unless the newest message on the journal is still the one   *)
(* the writer read. A takeover publishes an epoch marker one past the      *)
(* head's epoch; an append is refused when its cursor's epoch or sequence  *)
(* is not the head's.                                                      *)
(*                                                                         *)
(* The guard is checked on the leader and is linearizable (the spike found *)
(* it held under kill, pause, partition and quorum loss). Reads are direct *)
(* gets, which any replica may answer from whatever prefix it has applied. *)
(* HeadRead chooses how a writer reads the head:                           *)
(*   "single": the newest message on {prefix}.{id}.*, from one replica;    *)
(*             its stream sequence is the guard.                           *)
(*   "torn":   the guard, the newest epoch marker and the newest event     *)
(*             from three direct gets, each from any replica.              *)
(*                                                                         *)
(* A restore replaces the stream with an older backup, which also brings   *)
(* back its stream sequences: the next publish reuses a sequence the lost  *)
(* tail had. Fence chooses what follows:                                   *)
(*   "none":   nothing.                                                    *)
(*   "after":  the operator publishes a fence marker, racing the writers.  *)
(*   "before": the fence marker lands before any writer can publish.       *)
(*   "cursor": no marker; every cursor names the incarnation it was        *)
(*             granted in, and the store fences a cursor from another one. *)
(* A fence marker's epoch is at least FenceFloor, so no epoch issued       *)
(* before the restore is issued again. Stride chooses the floor: a fixed   *)
(* StrideBase, or StrideBase times the incarnation (restores so far + 1).  *)
(*                                                                         *)
(* Guard chooses what the leader checks besides the sequence:              *)
(*   "sequence": nothing (Nats-Expected-Last-Subject-Sequence alone).      *)
(*   "stream":   the incarnation too. Every publish carries                *)
(*               Nats-Expected-Stream with the name its head came from,    *)
(*               and a restore brings the journal back under a new name.   *)
(*               NATS refuses to rename a stream on restore, so the backup *)
(*               is restored with quarantined subjects, mirrored into the  *)
(*               next incarnation's stream (a mirror keeps sequences), and *)
(*               the mirror is promoted onto the journal subjects once the *)
(*               restored stream is gone. The model takes that as one step *)
(*               and leaves out the gap in which no stream holds them.     *)
(*                                                                         *)
(* Workers are adversarial within the store: any of them may read and      *)
(* publish at any time. Each takes over at most once, and an acknowledged  *)
(* write is never lost in transit; JournalHandoff covers lost              *)
(* acknowledgements and exact retry. Snapshots are guarded like events and *)
(* are left out.                                                           *)
(***************************************************************************)
EXTENDS Integers, Sequences, FiniteSets, TLC

CONSTANTS
    Workers,     \* worker identities
    Replicas,    \* stream replicas that answer direct gets
    MaxEvents,   \* bound on event publishes
    HeadRead,    \* "single" | "torn"
    Restores,    \* bound on restores from the backup
    Fence,       \* "none" | "after" | "before" | "cursor"
    Guard,       \* "sequence" | "stream"
    Stride       \* "fixed" | "incarnation": the fence marker's floor

ASSUME HeadRead \in {"single", "torn"}
ASSUME Fence \in {"none", "after", "before", "cursor"}
ASSUME Guard \in {"sequence", "stream"}
ASSUME Stride \in {"fixed", "incarnation"}
\* Only a fence marker has a floor, and only a restore needs a stream guard.
ASSUME Stride = "incarnation" => Fence \in {"after", "before"}
ASSUME Guard = "stream" => Restores > 0

Operator == "operator"
\* Larger than any epoch one incarnation issues within the bounds.
StrideBase == 10
NoBackup == -1
Max(a, b) == IF a > b THEN a ELSE b
\* An epoch as the store compares it. With "cursor" the cursor names its
\* incarnation, as the high bits of the epoch would, so it leads.
Key(i, e) == IF Fence = "cursor" THEN <<i, e>> ELSE <<0, e>>
KeyLeq(a, b) == a[1] < b[1] \/ (a[1] = b[1] /\ a[2] <= b[2])

VARIABLES
    log,       \* the journal's messages on the leader, in stream order:
               \* [k |-> "ep" | "ev", e |-> epoch, s |-> sequence, w |-> writer]
    rep,       \* per replica, the length of the prefix it has applied
    bk,        \* length of the prefix backed up, or NoBackup
    inc,       \* restores so far: the stream's incarnation
    unfenced,  \* restored, and the operator has not fenced yet
    pc,        \* per worker: "idle" | "taking" | "holding" | "appending" | "fenced"
    hd,        \* per worker, the head it read: [g |-> guard, i |-> incarnation, e, s]
    cur,       \* per worker, the cursor it holds: [i, e, s]
    published, \* event publishes so far
    \* Observation.
    granted,   \* every epoch a takeover or fence marker was granted: [w, key]
    writes     \* every event written: [w, key |-> its epoch, top |-> highest granted then]

store == <<log, rep, bk, inc, unfenced>>
worker == <<pc, hd, cur, published>>
vars == <<store, worker, granted, writes>>

\* The head the newest of the first n messages of l describes, on incarnation i.
\* The spike's store reports an empty journal at epoch 1, sequence 0.
SingleHead(l, n, i) ==
    IF n = 0 THEN [g |-> 0, i |-> i, e |-> 1, s |-> 0]
    ELSE [g |-> n, i |-> i, e |-> l[n].e, s |-> l[n].s]

\* Position of the newest message of a kind within the first n.
NewestOf(n, kind) ==
    LET is == {i \in 1..n : log[i].k = kind}
    IN IF is = {} THEN 0 ELSE CHOOSE i \in is : \A j \in is : j <= i

TornHead(n1, n2, n3) ==
    LET ep == NewestOf(n2, "ep")
        ev == NewestOf(n3, "ev")
    IN [g |-> n1, i |-> inc,
        e |-> IF ep = 0 THEN 1 ELSE log[ep].e,
        s |-> IF ev = 0 THEN 0 ELSE log[ev].s]

\* Every head a worker may read now.
Heads ==
    IF HeadRead = "single"
    THEN {SingleHead(log, rep[r], inc) : r \in Replicas}
    ELSE {TornHead(rep[a], rep[b], rep[c]) : a, b, c \in Replicas}

\* The leader accepts a publish only if the journal's newest message is the
\* guard, and with "stream" only on the stream the head was read from.
GuardHolds(h) == h.g = Len(log) /\ (Guard = "sequence" \/ h.i = inc)

TopGranted ==
    IF granted = {} THEN <<0, 0>>
    ELSE (CHOOSE x \in granted : \A y \in granted : KeyLeq(y.key, x.key)).key

Init ==
    /\ log = <<>>
    /\ rep = [r \in Replicas |-> 0]
    /\ bk = NoBackup
    /\ inc = 0
    /\ unfenced = FALSE
    /\ pc = [w \in Workers |-> "idle"]
    /\ hd = [w \in Workers |-> SingleHead(<<>>, 0, 0)]
    /\ cur = [w \in Workers |-> [i |-> 0, e |-> 0, s |-> 0]]
    /\ published = 0
    /\ granted = {}
    /\ writes = {}

-----------------------------------------------------------------------------
(* Writers *)

ReadForTakeover(w) ==
    /\ pc[w] = "idle"
    /\ \E h \in Heads :
        /\ hd' = [hd EXCEPT ![w] = h]
        /\ pc' = [pc EXCEPT ![w] = "taking"]
    /\ UNCHANGED <<store, cur, published, granted, writes>>

PublishTakeover(w) ==
    /\ pc[w] = "taking"
    /\ IF GuardHolds(hd[w])
       THEN LET e == hd[w].e + 1
            IN /\ log' = Append(log, [k |-> "ep", e |-> e, s |-> hd[w].s, w |-> w])
               /\ granted' = granted \cup {[w |-> w, key |-> Key(hd[w].i, e)]}
               /\ cur' = [cur EXCEPT ![w] = [i |-> hd[w].i, e |-> e, s |-> hd[w].s]]
               /\ pc' = [pc EXCEPT ![w] = "holding"]
       \* Guard lost: read the head again.
       ELSE /\ pc' = [pc EXCEPT ![w] = "idle"]
            /\ UNCHANGED <<log, granted, cur>>
    /\ UNCHANGED <<rep, bk, inc, unfenced, hd, published, writes>>

\* The store's decision: fence a cursor that is not the head's.
CursorStale(w, h) ==
    \/ h.e # cur[w].e
    \/ h.s # cur[w].s
    \/ (Fence = "cursor" /\ h.i # cur[w].i)

ReadForAppend(w) ==
    /\ pc[w] = "holding"
    /\ published < MaxEvents
    /\ \E h \in Heads :
        IF CursorStale(w, h)
        THEN /\ pc' = [pc EXCEPT ![w] = "fenced"]
             /\ UNCHANGED hd
        ELSE /\ hd' = [hd EXCEPT ![w] = h]
             /\ pc' = [pc EXCEPT ![w] = "appending"]
    /\ UNCHANGED <<store, cur, published, granted, writes>>

PublishAppend(w) ==
    /\ pc[w] = "appending"
    /\ IF GuardHolds(hd[w])
       THEN /\ log' = Append(log, [k |-> "ev", e |-> cur[w].e, s |-> cur[w].s + 1, w |-> w])
            /\ cur' = [cur EXCEPT ![w].s = @ + 1]
            /\ published' = published + 1
            /\ writes' = writes \cup {[w |-> w, key |-> Key(cur[w].i, cur[w].e), top |-> TopGranted]}
       \* Guard lost: decide again against a fresh head.
       ELSE UNCHANGED <<log, cur, published, writes>>
    /\ pc' = [pc EXCEPT ![w] = "holding"]
    /\ UNCHANGED <<rep, bk, inc, unfenced, hd, granted>>

-----------------------------------------------------------------------------
(* The stream *)

Replicate(r) ==
    /\ rep[r] < Len(log)
    /\ rep' = [rep EXCEPT ![r] = @ + 1]
    /\ UNCHANGED <<log, bk, inc, unfenced, worker, granted, writes>>

TakeBackup ==
    /\ Restores > 0
    /\ bk = NoBackup
    /\ bk' = Len(log)
    /\ UNCHANGED <<log, rep, inc, unfenced, worker, granted, writes>>

\* The operator's epoch marker on top of journal l, in incarnation i: at least
\* a fixed floor, or a floor above every earlier incarnation's.
FenceRecord(l, i) ==
    LET h == SingleHead(l, Len(l), i)
        floor == IF Stride = "fixed" THEN StrideBase ELSE (i + 1) * StrideBase
    IN [k |-> "ep", e |-> Max(h.e + 1, floor), s |-> h.s, w |-> Operator]

\* Events after the backup are lost: a restore cannot keep them.
Restore ==
    /\ bk # NoBackup
    /\ inc < Restores
    /\ inc' = inc + 1
    /\ rep' = [r \in Replicas |-> bk]
    /\ LET restored == SubSeq(log, 1, bk)
           f == FenceRecord(restored, inc + 1)
       IN IF Fence = "before"
          THEN /\ log' = Append(restored, f)
               /\ granted' = granted \cup {[w |-> Operator, key |-> Key(inc + 1, f.e)]}
               /\ unfenced' = FALSE
          ELSE /\ log' = restored
               /\ unfenced' = (Fence = "after")
               /\ UNCHANGED granted
    /\ UNCHANGED <<bk, worker, writes>>

\* The operator fences from the leader, retrying until its guard holds.
OperatorFence ==
    /\ unfenced
    /\ LET f == FenceRecord(log, inc)
       IN /\ log' = Append(log, f)
          /\ granted' = granted \cup {[w |-> Operator, key |-> Key(inc, f.e)]}
    /\ unfenced' = FALSE
    /\ UNCHANGED <<rep, bk, inc, worker, writes>>

Next ==
    \/ \E w \in Workers :
        \/ ReadForTakeover(w)
        \/ PublishTakeover(w)
        \/ ReadForAppend(w)
        \/ PublishAppend(w)
    \/ \E r \in Replicas : Replicate(r)
    \/ TakeBackup
    \/ Restore
    \/ OperatorFence

Spec == Init /\ [][Next]_vars

\* Workers are interchangeable, and so are the replicas a direct get may reach.
Symmetry == Permutations(Workers) \cup Permutations(Replicas)

-----------------------------------------------------------------------------
(* Properties *)

\* No epoch, as the store compares it, is granted to two writers, across restores.
EpochsIssuedOnce == \A a, b \in granted : a.key = b.key => a.w = b.w

\* Every event is written under the highest epoch granted when it is written.
NoStrayWrites == \A x \in writes : x.key = x.top

\* Event sequences along the journal are 1, 2, 3, ...
SeqsContiguous ==
    LET evs == SelectSeq(log, LAMBDA r : r.k = "ev")
    IN \A i \in 1..Len(evs) : evs[i].s = i

\* Writer epochs, of markers and events, never go backwards along the journal.
EpochsOrdered == \A i, j \in 1..Len(log) : i < j => log[i].e <= log[j].e

\* Not a property: a config expects it violated, to show writers take over
\* and append again after a restore.
NoEventAfterRestore ==
    ~(inc > 0 /\ \E i \in (bk + 1)..Len(log) : log[i].k = "ev")

=============================================================================
