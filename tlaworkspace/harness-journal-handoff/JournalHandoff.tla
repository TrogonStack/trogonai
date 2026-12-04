--------------------------- MODULE JournalHandoff ---------------------------
(***************************************************************************)
(* Worker claims over one opaque session journal: the HandoffStore and     *)
(* claimed JournalStore contract in trogonai-harness-host (handoff.rs,     *)
(* journal.rs), as DurableJournalStore and MemoryJournalStore implement    *)
(* it.                                                                     *)
(*                                                                         *)
(* The store is one atomic transaction per operation, as both backends     *)
(* hold one lock per journal. Workers are adversarial within the contract: *)
(* any worker may call any operation at any time with what it knows. The   *)
(* only duties put on a worker are the ones the contract states: reuse its *)
(* request and bytes when it retries, and reopen (Reload) or retry the     *)
(* exact append after an uncertain one. Each worker identity claims at     *)
(* most once, because a claim names one worker invocation.                 *)
(*                                                                         *)
(* Event bytes are abstracted to [w, k]: worker w's k-th distinct event.   *)
(* JournalHandoffCheckpoints extends this logical history with snapshots;  *)
(* scope generations and repair targets are out of scope too.             *)
(***************************************************************************)
EXTENDS Integers, Sequences, FiniteSets, TLC

CONSTANTS
    Workers,      \* worker invocation identities
    Lease,        \* claim deadline, as ticks after the request is made
    MaxTime,      \* bound on the host clock
    MaxEvents,    \* bound on journal length
    Limit,        \* recovery limit every claim request asks for
    MaxTerminal,  \* MAX_TERMINAL_REPAIRS
    AckLoss,      \* subset of {"before", "after"}: where an acknowledgement may be lost
    Admissions,   \* whether workers prepare admissions (hand-offs)
    None          \* a model value: absent, comparable with anything

Resolved == {"Completed", "Failed"}
Outcomes == {"Completed", "Failed", "Cutoff", "EngineStopped"}
SettleOp == [Completed |-> "settle-completed", Failed |-> "settle-failed",
             Cutoff |-> "settle-cutoff", EngineStopped |-> "settle-engine-stopped"]
Min(a, b) == IF a < b THEN a ELSE b
\* A cursor the worker does not know; an uncertain event of 0 is none.
Unknown == -1

VARIABLES
    now,     \* host authority clock
    \* Store.
    epoch,   \* journal writer epoch
    log,     \* durable events: [w, k, e |-> writer epoch, t |-> write time]
    last,    \* retry identity of the most recent append, or None
    claims,  \* claim receipts, oldest first
    recov,   \* successor claims spent on the unresolved turn
    rlimit,  \* recovery limit in force for the unresolved turn
    trep,    \* consecutive terminal repair claims
    halted,  \* recovery and repair exhausted; the session takes no new claim
    adm,     \* prepared admission per destination worker, or None
    \* Workers.
    req,     \* the worker's immutable claim request, or None
    pc,      \* "idle" | "claiming" | "admitting" | "holding" | "running" | "done"
    cur,     \* the sequence the worker believes is durable, or None
    pend,    \* event whose append is uncertain, or None
    nk,      \* the worker's next event number
    \* Observation.
    acked,   \* acknowledged appends: [s, w, k]
    op       \* the last operation and its response, for trace validation

store == <<epoch, log, last, claims, recov, rlimit, trep, halted, adm>>
worker == <<req, pc, cur, pend, nk>>
vars == <<now, store, worker, acked, op>>

HasClaim == claims # <<>>
LastClaim == claims[Len(claims)]
LastEpoch == IF HasClaim THEN LastClaim.e ELSE 0
HasReceipt(w) == \E i \in 1..Len(claims) : claims[i].w = w
ReceiptIdx(w) == CHOOSE i \in 1..Len(claims) : claims[i].w = w
Receipt(w) == claims[ReceiptIdx(w)]

\* DurableJournalStore::owns, without the clock.
OwnsErr(w) ==
    IF halted THEN "RecoveryExhausted"
    ELSE IF ~HasClaim \/ LastClaim.w # w \/ LastClaim.out # None
            \/ epoch # LastClaim.e THEN "Fenced"
    ELSE "ok"

\* DurableJournalStore::authority: ownership, then the claim deadline.
AuthErr(w) ==
    IF OwnsErr(w) # "ok" THEN OwnsErr(w)
    ELSE IF now >= LastClaim.dl THEN "Deadline"
    ELSE "ok"

HoldsClaim(w) == pc[w] \in {"holding", "running"}

\* What the caller observes: an exact retry is indistinguishable from success.
Respond(a, w, r) == op' = [a |-> a, w |-> w, r |-> IF r = "retry" THEN "ok" ELSE r]

\* Storage may fail before the transaction ("before", answering Unavailable
\* whatever the answer would have been) or lose a success after writing it.
Delivery(r) == IF r = "ok" THEN {"ok"} \cup AckLoss ELSE {"ok"} \cup (AckLoss \cap {"before"})

Unresolved == HasClaim /\ LastClaim.out \notin Resolved
Recoveries == IF Unresolved THEN recov + 1 ELSE 0
RecoveryLimit == IF Unresolved THEN Min(rlimit, Limit) ELSE Limit

\* claim_in: what the store answers to w's request q.
ClaimOutcome(w, q, admission) ==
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
    ELSE IF q.term /\ trep >= MaxTerminal THEN "halt"
    ELSE "ok"

\* The store side of a claim answered r. Leaves adm to the caller.
ApplyClaim(w, q, r) ==
    CASE r = "ok" ->
            /\ epoch' = epoch + 1
            /\ claims' = Append(claims,
                    [w |-> w, e |-> epoch + 1, pred |-> q.pred, dl |-> q.dl, term |-> q.term,
                     started |-> FALSE, out |-> None, at |-> 0])
            /\ recov' = Min(Recoveries, RecoveryLimit)
            /\ rlimit' = RecoveryLimit
            /\ trep' = IF q.term THEN trep + 1 ELSE 0
            /\ last' = None
            /\ UNCHANGED <<log, halted>>
      [] r = "halt" ->
            /\ epoch' = epoch + 1
            /\ halted' = TRUE
            /\ last' = None
            /\ UNCHANGED <<log, claims, recov, rlimit, trep>>
      [] OTHER -> UNCHANGED <<epoch, log, last, claims, recov, rlimit, trep, halted>>

\* State::append: w appends its event k at its cursor under claim c.
AppendOutcome(w, c, k) ==
    IF AuthErr(w) # "ok" THEN "Fenced"
    ELSE IF c.e # epoch THEN "Fenced"
    ELSE IF last # None /\ last.e = c.e /\ last.s = cur[w]
         THEN IF last.w = w /\ last.k = k THEN "retry" ELSE "ConflictingAppend"
    ELSE IF cur[w] # Len(log) THEN "Fenced"
    ELSE "ok"

\* The admission's bound prefix is still the journal: same epoch and length.
\* The fingerprint check reduces to this, as only appends change the prefix.
PrefixHolds(p) == epoch = p.e /\ Len(log) = p.exp

ClaimResponse(r) == IF r = "halt" THEN "RecoveryExhausted" ELSE r

-----------------------------------------------------------------------------

Init ==
    /\ now = 0
    /\ epoch = 1
    /\ log = <<>>
    /\ last = None
    /\ claims = <<>>
    /\ recov = 0
    /\ rlimit = 0
    /\ trep = 0
    /\ halted = FALSE
    /\ adm = [d \in Workers |-> None]
    /\ req = [w \in Workers |-> None]
    /\ pc = [w \in Workers |-> "idle"]
    /\ cur = [w \in Workers |-> Unknown]
    /\ pend = [w \in Workers |-> 0]
    /\ nk = [w \in Workers |-> 1]
    /\ acked = {}
    /\ op = [a |-> "init", w |-> None, r |-> None]

Tick ==
    /\ now < MaxTime
    /\ now' = now + 1
    /\ op' = [a |-> "tick", w |-> None, r |-> None]
    /\ UNCHANGED <<store, worker, acked>>

\* A worker reads the latest claim and fixes its request. It may ask for
\* terminal repair; the store refuses a request that does not fit.
Request(w) ==
    /\ pc[w] = "idle"
    /\ req[w] = None
    /\ \E term \in BOOLEAN :
        /\ req' = [req EXCEPT ![w] = [pred |-> LastEpoch, dl |-> now + Lease, term |-> term]]
        /\ op' = [a |-> "request", w |-> w, r |-> IF term THEN "terminal" ELSE "execution"]
    /\ pc' = [pc EXCEPT ![w] = "claiming"]
    /\ UNCHANGED <<now, store, cur, pend, nk, acked>>

\* A claim returns no cursor: the worker loads under it before writing.
Claim(w) ==
    /\ pc[w] = "claiming"
    /\ LET q == req[w]
           r == ClaimOutcome(w, q, FALSE)
       IN \E d \in Delivery(r) :
            /\ IF d = "before" THEN UNCHANGED <<epoch, log, last, claims, recov, rlimit, trep, halted>>
               ELSE ApplyClaim(w, q, r)
            /\ UNCHANGED adm
            /\ pc' = [pc EXCEPT ![w] =
                    IF d # "ok" THEN "claiming"
                    ELSE IF r \in {"ok", "retry"} THEN "holding" ELSE "done"]
            /\ Respond("claim", w, IF d # "ok" THEN "Unavailable" ELSE ClaimResponse(r))
    /\ UNCHANGED <<now, req, cur, pend, nk, acked>>

\* start: execution admission once per invocation. A worker whose start was
\* uncertain retries it, and AlreadyRunning tells it not to run again.
Start(w) ==
    /\ HoldsClaim(w)
    /\ LET r == IF AuthErr(w) # "ok" THEN AuthErr(w)
                ELSE IF LastClaim.term THEN "RecoveryExhausted"
                ELSE IF LastClaim.started THEN "AlreadyRunning"
                ELSE "ok"
       IN \E d \in Delivery(r) :
            /\ claims' = IF r = "ok" /\ d # "before"
                         THEN [claims EXCEPT ![Len(claims)].started = TRUE]
                         ELSE claims
            /\ pc' = [pc EXCEPT ![w] = IF d = "ok" /\ r = "ok" THEN "running" ELSE pc[w]]
            /\ Respond("start", w, IF d # "ok" THEN "Unavailable" ELSE r)
    /\ UNCHANGED <<now, epoch, log, last, recov, rlimit, trep, halted, adm,
                   req, cur, pend, nk, acked>>

\* append_claimed at the worker's cursor. An uncertain append keeps its
\* bytes in pend, so the worker can only retry them or reopen.
AppendEvent(w) ==
    /\ HoldsClaim(w)
    /\ cur[w] # Unknown
    /\ Len(log) < MaxEvents
    /\ LET c == Receipt(w)
           k == IF pend[w] # 0 THEN pend[w] ELSE nk[w]
           r == AppendOutcome(w, c, k)
       IN \E d \in Delivery(r) :
            /\ IF r = "ok" /\ d # "before"
               THEN /\ log' = Append(log, [w |-> w, k |-> k, e |-> c.e, t |-> now])
                    /\ last' = [e |-> c.e, s |-> cur[w], w |-> w, k |-> k]
               ELSE UNCHANGED <<log, last>>
            /\ IF d = "ok" /\ r \in {"ok", "retry"}
               THEN /\ cur' = [cur EXCEPT ![w] = cur[w] + 1]
                    /\ pend' = [pend EXCEPT ![w] = 0]
                    /\ nk' = [nk EXCEPT ![w] = k + 1]
                    /\ acked' = acked \cup {[s |-> cur[w] + 1, w |-> w, k |-> k]}
                    /\ UNCHANGED pc
               ELSE IF d # "ok"
               THEN /\ pend' = [pend EXCEPT ![w] = k]
                    /\ UNCHANGED <<cur, nk, acked, pc>>
               ELSE /\ pc' = [pc EXCEPT ![w] = "done"]
                    /\ UNCHANGED <<cur, pend, nk, acked>>
            /\ Respond("append", w, IF d # "ok" THEN "Unavailable" ELSE r)
    /\ UNCHANGED <<now, epoch, claims, recov, rlimit, trep, halted, adm, req>>

\* load_claimed under journal access: the worker reopens and learns whether
\* its uncertain event became durable.
Reload(w) ==
    /\ HoldsClaim(w)
    /\ LET r == AuthErr(w)
           k == pend[w]
           at == {i \in 1..Len(log) : log[i].w = w /\ log[i].k = k}
       IN IF r = "ok"
          THEN /\ cur' = [cur EXCEPT ![w] = Len(log)]
               /\ pend' = [pend EXCEPT ![w] = 0]
               /\ IF at # {}
                  THEN /\ acked' = acked \cup {[s |-> i, w |-> w, k |-> k] : i \in at}
                       /\ nk' = [nk EXCEPT ![w] = k + 1]
                  ELSE UNCHANGED <<acked, nk>>
               /\ UNCHANGED pc
               /\ Respond("load", w, "ok")
          ELSE /\ pc' = [pc EXCEPT ![w] = "done"]
               /\ UNCHANGED <<cur, pend, nk, acked>>
               /\ Respond("load", w, r)
    /\ UNCHANGED <<now, store, req>>

\* settle: idempotent for the same outcome. Cutoff and EngineStopped may be
\* recorded after the deadline while the claim is still current.
Settle(w, o) ==
    /\ HoldsClaim(w)
    /\ LET c == Receipt(w)
           i == ReceiptIdx(w)
           r == IF c.term /\ o # "Failed" THEN "Invalid"
                ELSE IF c.out # None THEN IF c.out = o THEN "retry" ELSE "Invalid"
                ELSE IF AuthErr(w) = "ok" THEN "ok"
                ELSE IF AuthErr(w) = "Deadline" /\ o \in {"Cutoff", "EngineStopped"} THEN "ok"
                ELSE AuthErr(w)
       IN \E d \in Delivery(r) :
            /\ claims' = IF r = "ok" /\ d # "before"
                         THEN [claims EXCEPT ![i].out = o, ![i].at = Len(log)]
                         ELSE claims
            /\ pc' = [pc EXCEPT ![w] = IF d = "ok" THEN "done" ELSE pc[w]]
            /\ Respond(SettleOp[o], w, IF d # "ok" THEN "Unavailable" ELSE r)
    /\ UNCHANGED <<now, epoch, log, last, recov, rlimit, trep, halted, adm,
                   req, cur, pend, nk, acked>>

\* settlement: reads the invocation's durable outcome, which stays readable
\* after expiry or takeover. A worker whose settlement was uncertain uses it to
\* learn whether the outcome it sent was recorded.
ReadSettlement(w) ==
    /\ HoldsClaim(w)
    /\ Respond("settlement", w, Receipt(w).out)
    /\ UNCHANGED <<now, store, worker, acked>>

\* prepare_worker_admission: s binds its exact prefix to destination d.
Prepare(s, d) ==
    /\ Admissions
    /\ HoldsClaim(s)
    /\ cur[s] # Unknown
    /\ s # d
    /\ pc[d] = "idle"
    /\ req[d] = None
    /\ adm[d] = None
    /\ LET c == Receipt(s)
           q == [pred |-> c.e, dl |-> now + Lease, term |-> FALSE]
           r == IF OwnsErr(s) # "ok" THEN OwnsErr(s)
                ELSE IF c.term THEN "RecoveryExhausted"
                ELSE IF cur[s] # Len(log) \/ c.e # epoch THEN "Fenced"
                ELSE IF HasReceipt(d) THEN "AdmissionConflict"
                ELSE IF now >= c.dl \/ now >= q.dl THEN "Deadline"
                ELSE "ok"
       IN IF r = "ok"
          THEN /\ adm' = [adm EXCEPT ![d] = [s |-> s, e |-> c.e, exp |-> cur[s], admitted |-> 0]]
               /\ req' = [req EXCEPT ![d] = q]
               /\ pc' = [pc EXCEPT ![d] = "admitting"]
               /\ op' = [a |-> "prepare", w |-> s, r |-> "ok", d |-> d]
          ELSE /\ UNCHANGED <<adm, req, pc>>
               /\ op' = [a |-> "prepare", w |-> s, r |-> r, d |-> d]
    /\ UNCHANGED <<now, epoch, log, last, claims, recov, rlimit, trep, halted,
                   cur, pend, nk, acked>>

\* admit_worker_admission: the destination takes the bound claim.
Admit(d) ==
    /\ pc[d] = "admitting"
    /\ LET p == adm[d]
           q == req[d]
           src == Receipt(p.s)
           pre == IF p.admitted # 0 THEN "retry"
                  ELSE IF OwnsErr(p.s) # "ok" THEN OwnsErr(p.s)
                  ELSE IF ~PrefixHolds(p) THEN "AdmissionConflict"
                  ELSE IF HasReceipt(d) THEN "AdmissionConflict"
                  ELSE IF now >= src.dl \/ now >= q.dl THEN "Deadline"
                  ELSE "claim"
           r == IF pre = "claim" THEN ClaimOutcome(d, q, TRUE) ELSE pre
       IN \E dv \in Delivery(r) :
            /\ IF dv = "before" THEN UNCHANGED <<epoch, log, last, claims, recov, rlimit, trep, halted, adm>>
               ELSE /\ ApplyClaim(d, q, r)
                    /\ adm' = IF r = "ok"
                              THEN [adm EXCEPT ![d].admitted = epoch + 1]
                              ELSE adm
            /\ pc' = [pc EXCEPT ![d] =
                    IF dv # "ok" THEN "admitting"
                    ELSE IF r \in {"ok", "retry"} THEN "holding" ELSE "done"]
            /\ Respond("admit", d, IF dv # "ok" THEN "Unavailable" ELSE ClaimResponse(r))
    /\ UNCHANGED <<now, req, cur, pend, nk, acked>>

\* After an uncertain append a worker drops those bytes and writes a different
\* event at the same cursor. The contract tells callers to reopen instead; the
\* store must still refuse to acknowledge one event as the other.
Rewrite(w) ==
    /\ HoldsClaim(w)
    /\ pend[w] # 0
    \* Event numbers stay within the model's bound, or a worker could fail
    \* and rewrite forever without the journal growing.
    /\ pend[w] < MaxEvents
    /\ pend' = [pend EXCEPT ![w] = 0]
    /\ nk' = [nk EXCEPT ![w] = pend[w] + 1]
    /\ op' = [a |-> "rewrite", w |-> w, r |-> None]
    /\ UNCHANGED <<now, store, req, pc, cur, acked>>

\* A worker process dies; its claim stays until a successor supersedes it.
Crash(w) ==
    /\ pc[w] # "done"
    /\ pc' = [pc EXCEPT ![w] = "done"]
    /\ op' = [a |-> "crash", w |-> w, r |-> None]
    /\ UNCHANGED <<now, store, req, cur, pend, nk, acked>>

Next ==
    \/ Tick
    \/ \E w \in Workers :
        \/ Request(w) \/ Claim(w) \/ Start(w) \/ AppendEvent(w) \/ Reload(w) \/ Rewrite(w)
        \/ Admit(w) \/ Crash(w) \/ ReadSettlement(w)
        \/ \E o \in Outcomes : Settle(w, o)
        \/ \E d \in Workers : Prepare(w, d)

Spec == Init /\ [][Next]_vars

\* Workers are interchangeable, so a model may check them up to renaming.
Symmetry == Permutations(Workers)

\* op only records the last step for trace validation; states that differ in
\* it alone are the same state of the protocol.
View == <<now, store, worker, acked>>

-----------------------------------------------------------------------------
(* Properties *)

\* Every acknowledged append is in the journal at the position acknowledged.
AckedAppendsDurable ==
    \A a \in acked : a.s <= Len(log) /\ log[a.s].w = a.w /\ log[a.s].k = a.k

\* Every durable event was written by the worker whose claim held its epoch,
\* before that claim's deadline and before it settled.
WritesByCurrentClaim ==
    \A i \in 1..Len(log) :
        \E j \in 1..Len(claims) :
            /\ claims[j].e = log[i].e
            /\ claims[j].w = log[i].w
            /\ log[i].t < claims[j].dl
            /\ claims[j].out # None => i <= claims[j].at

\* Each claim supersedes exactly the claim its request named, as
\* State::validate requires of stored receipts.
ClaimChain ==
    \A i \in 1..Len(claims) :
        claims[i].pred = IF i = 1 THEN 0 ELSE claims[i - 1].e

\* Writer epochs never go backwards along the journal.
EpochsOrdered ==
    \A i, j \in 1..Len(log) : i < j => log[i].e <= log[j].e

\* Claims after the last resolved turn: Limit + 1 execution claims, then at
\* most MaxTerminal terminal repairs.
Unsettled == LET resolved == {i \in 1..Len(claims) : claims[i].out \in Resolved}
            from == IF resolved = {} THEN 1
                    ELSE (CHOOSE i \in resolved : \A j \in resolved : j <= i) + 1
        IN SubSeq(claims, from, Len(claims))
Count(s, P(_)) == Cardinality({i \in 1..Len(s) : P(s[i])})
RecoveryBounded ==
    /\ Count(Unsettled, LAMBDA c : ~c.term) <= Limit + 1
    /\ Count(Unsettled, LAMBDA c : c.term) <= MaxTerminal

\* The session is never wedged: while it has not halted, a fresh worker, one
\* with no claim and no admission bound to it, can take it over, by an
\* execution claim or by terminal repair, which at worst halts it. This is
\* progress as a state property, so it needs no fairness assumption.
NeverWedged ==
    \A w \in Workers :
        (~halted /\ pc[w] = "idle" /\ req[w] = None /\ adm[w] = None) =>
            \E term \in BOOLEAN :
                ClaimOutcome(w, [pred |-> LastEpoch, dl |-> now + Lease, term |-> term], FALSE)
                    \in {"ok", "halt"}

\* At most one invocation per claim was started, and only an execution claim.
StartedOnlyExecution ==
    \A i \in 1..Len(claims) : claims[i].started => ~claims[i].term

\* A destination holds a claim only through its admission, and nothing from
\* an older epoch lands after the prefix it was admitted at.
AdmissionBound ==
    \A d \in Workers : adm[d] # None =>
        /\ HasReceipt(d) => adm[d].admitted = Receipt(d).e
        /\ adm[d].admitted # 0 =>
            \A i \in 1..Len(log) : i > adm[d].exp => log[i].e >= adm[d].admitted

\* A halted session takes no claim and no write.
HaltIsFinal == [][halted => UNCHANGED <<log, claims>>]_vars

\* Receipts are immutable apart from start and settlement.
ReceiptsStable ==
    [][\A i \in 1..Len(claims) :
        /\ i <= Len(claims')
        /\ claims'[i].w = claims[i].w
        /\ claims'[i].e = claims[i].e
        /\ claims'[i].dl = claims[i].dl
        /\ claims'[i].term = claims[i].term
        /\ claims[i].out # None => claims'[i].out = claims[i].out]_vars

=============================================================================
