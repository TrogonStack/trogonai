------------------------- MODULE SandboxOperations -------------------------
(***************************************************************************)
(* How broker replicas drive durable sandbox operations (pause, resume,    *)
(* suspend, wake, delete, rollback, create) through claims on their KV     *)
(* records (trogon-sandbox-broker, `operations::ledger` and                *)
(* `core::operation_driver`).                                              *)
(*                                                                         *)
(* Operations on one lease run one after another: the lease marker lets a  *)
(* new one begin only once the previous one is terminal. A driver takes an *)
(* operation with a compare-and-swap that bumps the claim generation and   *)
(* stamps `(owner, generation, renewed_at)`, runs its effect on the lease, *)
(* and finishes it with a compare-and-swap that only lands while it still  *)
(* holds that generation. The owner is a fresh id per broker process.      *)
(*                                                                         *)
(* A running operation is taken over by another driver when its claim is   *)
(* stale, or, during a broker's startup recovery, depending on `Startup`.  *)
(*                                                                         *)
(* `Renew` says whether a driver refreshes `renewed_at` while it works. In *)
(* the code nothing does: `renewed_at` is written only by `claim`, so a    *)
(* claim reads as stale `STALE_CLAIM_AFTER` (60s) after it was taken, while *)
(* a dispatch may run for `provider_dispatch_timeout` (600s by default).   *)
(* With `Renew`, a claim goes stale only while its driver has stopped:     *)
(* crashed, or stalled (a pause, a partition, a slow store).               *)
(*                                                                         *)
(* `Startup` picks which claims a starting broker takes over at once:      *)
(*   "All"   every claim another owner holds (the code: the previous       *)
(*           process is assumed gone, but owner ids are per process, so    *)
(*           that also covers live peers).                                 *)
(*   "Own"   claims an earlier process of the same replica held, which     *)
(*           needs an owner id that names the replica.                     *)
(*   "None"  none; it waits for claims to go stale like any sweep.         *)
(*                                                                         *)
(* `Fenced` says whether the lease refuses an effect from a claim that has *)
(* been superseded: an older operation, or an older generation of the same *)
(* one. In the code, `save_dispatch` checks the generation before a create *)
(* reaches a worker, but `execute_verb` runs the lifecycle verbs with no   *)
(* claim token at all.                                                     *)
(*                                                                         *)
(* Effects are abstract: one write to the lease per attempt. Requeues,     *)
(* cancellation and quota are left out; a requeue is a claim that ends and *)
(* a later one that starts.                                                *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS
    Brokers,        \* broker replicas sharing the operations bucket
    N,              \* operations on the lease, in order
    MaxRestarts,    \* broker restarts over the run
    MaxStalls,      \* driver stalls over the run
    Renew,          \* a driver refreshes its claim while it works
    Startup,        \* see above
    Fenced,         \* the lease refuses effects from superseded claims
    MaxGen          \* claims per operation explored (a state constraint)

ASSUME Startup \in {"All", "Own", "None"}

Ops == 1..N
None == <<>>

VARIABLES
    begun,          \* operations recorded so far
    state,          \* per operation: "Queued", "Running" or "Done"
    gen,            \* claim generation
    owner,          \* claim owner: <<broker, incarnation>>, or None
    fresh,          \* renewed within STALE_CLAIM_AFTER
    inc,            \* a broker's process incarnation
    booting,        \* startup recovery has not finished
    stalled,        \* the broker's driver makes no progress
    stopped,        \* the broker's driver stalled since it claimed
    drv,            \* a broker's driver: [op, gen, pc]
    applied,        \* the lease's last accepted effect: <<op, gen>>
    restarts,
    stalls,
    lateEffect,     \* an effect landed after its operation was superseded
    liveTakeover    \* a claim was taken from a driver that had not stopped

vars == <<begun, state, gen, owner, fresh, inc, booting, stalled, stopped, drv, applied,
          restarts, stalls, lateEffect, liveTakeover>>

Idle == [op |-> 0, gen |-> 0, pc |-> "idle"]

Me(b) == <<b, inc[b]>>

TypeOK ==
    /\ begun \in 0..N
    /\ state \in [Ops -> {"None", "Queued", "Running", "Done"}]
    /\ gen \in [Ops -> Nat]
    /\ fresh \in [Ops -> BOOLEAN]
    /\ inc \in [Brokers -> Nat]
    /\ booting \in [Brokers -> BOOLEAN]
    /\ stalled \in [Brokers -> BOOLEAN]
    /\ stopped \in [Brokers -> BOOLEAN]
    /\ \A b \in Brokers : drv[b].pc \in {"idle", "claimed", "applied"}
    /\ lateEffect \in BOOLEAN
    /\ liveTakeover \in BOOLEAN

Init ==
    /\ begun = 0
    /\ state = [k \in Ops |-> "None"]
    /\ gen = [k \in Ops |-> 0]
    /\ owner = [k \in Ops |-> None]
    /\ fresh = [k \in Ops |-> FALSE]
    /\ inc = [b \in Brokers |-> 0]
    /\ booting = [b \in Brokers |-> FALSE]
    /\ stalled = [b \in Brokers |-> FALSE]
    /\ stopped = [b \in Brokers |-> FALSE]
    /\ drv = [b \in Brokers |-> Idle]
    /\ applied = <<0, 0>>
    /\ restarts = 0
    /\ stalls = 0
    /\ lateEffect = FALSE
    /\ liveTakeover = FALSE

\* The lease marker: the next operation begins once the previous one is done.
Begin ==
    /\ begun < N
    /\ IF begun = 0 THEN TRUE ELSE state[begun] = "Done"
    /\ begun' = begun + 1
    /\ state' = [state EXCEPT ![begun + 1] = "Queued"]
    /\ UNCHANGED <<gen, owner, fresh, inc, booting, stalled, stopped, drv, applied,
                   restarts, stalls, lateEffect, liveTakeover>>

\* `is_reclaimable`: queued, unclaimed, or a stale claim of another owner;
\* during startup recovery, also the claims `Startup` names.
Reclaimable(b, k) ==
    \/ state[k] = "Queued"
    \/ /\ state[k] = "Running"
       /\ owner[k] # Me(b)
       /\ \/ owner[k] = None
          \/ ~fresh[k]
          \/ booting[b] /\ Startup = "All"
          \/ booting[b] /\ Startup = "Own" /\ owner[k][1] = b

\* The driver of another broker that holds operation k right now.
Driving(c, k) ==
    /\ drv[c].op = k
    /\ drv[c].pc # "idle"
    /\ owner[k] = Me(c)
    /\ drv[c].gen = gen[k]

Claim(b, k) ==
    /\ ~stalled[b]
    /\ drv[b].pc = "idle"
    /\ k <= begun
    /\ Reclaimable(b, k)
    /\ state' = [state EXCEPT ![k] = "Running"]
    /\ gen' = [gen EXCEPT ![k] = @ + 1]
    /\ owner' = [owner EXCEPT ![k] = Me(b)]
    /\ fresh' = [fresh EXCEPT ![k] = TRUE]
    /\ drv' = [drv EXCEPT ![b] = [op |-> k, gen |-> gen[k] + 1, pc |-> "claimed"]]
    /\ stopped' = [stopped EXCEPT ![b] = FALSE]
    /\ liveTakeover' = (liveTakeover \/ \E c \in Brokers \ {b} : Driving(c, k) /\ ~stopped[c])
    /\ UNCHANGED <<begun, inc, booting, stalled, stopped, applied, restarts, stalls, lateEffect>>

\* Startup recovery ends after its sweep; later sweeps take only stale claims.
FinishBoot(b) ==
    /\ booting[b]
    /\ booting' = [booting EXCEPT ![b] = FALSE]
    /\ UNCHANGED <<begun, state, gen, owner, fresh, inc, stalled, stopped, drv, applied,
                   restarts, stalls, lateEffect, liveTakeover>>

Superseded(k, g) == applied[1] > k \/ (applied[1] = k /\ applied[2] > g)

\* The attempt's effect on the lease (a worker send, a lease record write).
Apply(b) ==
    /\ ~stalled[b]
    /\ drv[b].pc = "claimed"
    /\ LET k == drv[b].op
           g == drv[b].gen
           refused == Fenced /\ Superseded(k, g)
       IN /\ applied' = IF refused THEN applied ELSE <<k, g>>
          /\ lateEffect' = (lateEffect \/ (~refused /\ (state[k] = "Done" \/ Superseded(k, g))))
    /\ drv' = [drv EXCEPT ![b].pc = "applied"]
    /\ UNCHANGED <<begun, state, gen, owner, fresh, inc, booting, stalled, stopped,
                   restarts, stalls, liveTakeover>>

\* `finish`: lands only while the claim is still this driver's; else the
\* result is dropped ("operation claim was taken over").
Finish(b) ==
    /\ ~stalled[b]
    /\ drv[b].pc = "applied"
    /\ LET k == drv[b].op
           holds == state[k] = "Running" /\ owner[k] = Me(b) /\ gen[k] = drv[b].gen
       IN /\ state' = IF holds THEN [state EXCEPT ![k] = "Done"] ELSE state
          /\ owner' = IF holds THEN [owner EXCEPT ![k] = None] ELSE owner
    /\ drv' = [drv EXCEPT ![b] = Idle]
    /\ UNCHANGED <<begun, gen, fresh, inc, booting, stalled, stopped, applied, restarts, stalls,
                   lateEffect, liveTakeover>>

RenewClaim(b) ==
    /\ Renew
    /\ ~stalled[b]
    /\ drv[b].pc # "idle"
    /\ LET k == drv[b].op
       IN /\ owner[k] = Me(b) /\ gen[k] = drv[b].gen /\ ~fresh[k]
          /\ fresh' = [fresh EXCEPT ![k] = TRUE]
    /\ UNCHANGED <<begun, state, gen, owner, inc, booting, stalled, stopped, drv, applied,
                   restarts, stalls, lateEffect, liveTakeover>>

\* STALE_CLAIM_AFTER passes since the last renewal. Without renewal that is
\* any claim held long enough; with it, only one whose driver has stopped.
Age(k) ==
    /\ state[k] = "Running"
    /\ fresh[k]
    /\ Renew => ~\E c \in Brokers : Driving(c, k) /\ ~stalled[c]
    /\ fresh' = [fresh EXCEPT ![k] = FALSE]
    /\ UNCHANGED <<begun, state, gen, owner, inc, booting, stalled, stopped, drv, applied,
                   restarts, stalls, lateEffect, liveTakeover>>

\* A broker process ends and a new one starts with a new owner id.
Restart(b) ==
    /\ restarts < MaxRestarts
    /\ restarts' = restarts + 1
    /\ inc' = [inc EXCEPT ![b] = @ + 1]
    /\ booting' = [booting EXCEPT ![b] = TRUE]
    /\ stalled' = [stalled EXCEPT ![b] = FALSE]
    /\ drv' = [drv EXCEPT ![b] = Idle]
    /\ UNCHANGED <<stopped, begun, state, gen, owner, fresh, applied, stalls, lateEffect, liveTakeover>>

Stall(b) ==
    /\ stalls < MaxStalls
    /\ ~stalled[b]
    /\ drv[b].pc # "idle"
    /\ stalls' = stalls + 1
    /\ stalled' = [stalled EXCEPT ![b] = TRUE]
    /\ stopped' = [stopped EXCEPT ![b] = TRUE]
    /\ UNCHANGED <<begun, state, gen, owner, fresh, inc, booting, drv, applied,
                   restarts, lateEffect, liveTakeover>>

Resume(b) ==
    /\ stalled[b]
    /\ stalled' = [stalled EXCEPT ![b] = FALSE]
    /\ UNCHANGED <<stopped, begun, state, gen, owner, fresh, inc, booting, drv, applied,
                   restarts, stalls, lateEffect, liveTakeover>>

Next ==
    \/ Begin
    \/ \E b \in Brokers :
        \/ \E k \in Ops : Claim(b, k)
        \/ FinishBoot(b) \/ Apply(b) \/ Finish(b) \/ RenewClaim(b)
        \/ Restart(b) \/ Stall(b) \/ Resume(b)
    \/ \E k \in Ops : Age(k)

Fairness ==
    /\ WF_vars(Begin)
    /\ \A b \in Brokers :
        /\ WF_vars(FinishBoot(b)) /\ WF_vars(Apply(b)) /\ WF_vars(Finish(b))
        /\ WF_vars(RenewClaim(b)) /\ WF_vars(Resume(b))
        /\ \A k \in Ops : WF_vars(Claim(b, k))
    /\ \A k \in Ops : WF_vars(Age(k))

Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ Fairness

(***************************************************************************)
(* Properties.                                                             *)
(***************************************************************************)

\* `drive_pending_operations` "takes over only claims that stopped renewing":
\* a claim is never taken from a driver that has not stopped since it
\* claimed. One that stalled past STALE_CLAIM_AFTER can lose its claim even
\* after it resumes, before it renews; no renewal scheme avoids that, which
\* is what `NoLateEffect` and fencing are for.
NoLiveTakeover == ~liveTakeover

\* No effect lands on the lease once its operation is done or a newer claim
\* has acted: a pause from an attempt that was taken over does not undo the
\* resume that followed it.
NoLateEffect == ~lateEffect

\* Every operation finishes.
AllDone == <>(\A k \in Ops : state[k] = "Done")

\* Without renewal claims can change hands forever; bound how many we explore.
GenBound == \A k \in Ops : gen[k] <= MaxGen

Symmetry == Permutations(Brokers)
=============================================================================
