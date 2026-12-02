-------------------------- MODULE TargetedDispatch --------------------------
(***************************************************************************)
(* How broker replicas hand one lease to one worker by targeted dispatch, *)
(* and take it back (trogon-sandbox-broker `core::dispatch_transaction`;   *)
(* trogon-sandbox-protocol `AttemptLedger`, `serve_targeted` and          *)
(* `AuthorityGuard`).                                                      *)
(*                                                                         *)
(* Broker. The lease's attempt journal (NATS KV) is the record: every     *)
(* change is a compare-and-swap on its revision. A broker admits the lease *)
(* as Pending, journals the payload and sends it, even when that journal  *)
(* write lost to a concurrent cancel. A grant commits Pending -> Running   *)
(* only against the revision the sender journaled. A refusal cancels. A   *)
(* timeout leaves the lease Pending, and any replica may redrive the same *)
(* attempt by moving `sent_at` forward. Cancelling (a client release, a   *)
(* refusal, or the deadline) journals Cancelling, sends a cleanup and,    *)
(* once the worker confirms it, journals Released. Every replica's        *)
(* reconciler retries a Cancelling lease. The active-lease index is a     *)
(* copy written with blind puts, so it can go back to an older status.    *)
(*                                                                         *)
(* Worker. One SQLite row per attempt, never deleted. A dispatch takes the *)
(* lease's gate, records Starting, allocates, and records Ready (or keeps *)
(* CleanupRequested if a cleanup arrived meanwhile and refuses). A        *)
(* repeat of a Ready attempt returns its receipt; any other repeat is     *)
(* refused. A cleanup marks CleanupRequested without the gate, then takes *)
(* it, tears the sandbox down and records Cleaned. A cleanup for an       *)
(* attempt the worker never saw records it Cleaned with no teardown, so a *)
(* later dispatch is refused.                                              *)
(*                                                                         *)
(* Authority guard. The worker reports leases it holds a receipt for; the  *)
(* broker answers from the index, confirming a lease that is not Released *)
(* with the epoch it recorded. A lease unconfirmed twice is purged when   *)
(* the guard enforces.                                                     *)
(*                                                                         *)
(* Lost leases. A worker that destroys what it owns at startup (docker,   *)
(* firecracker, proxmox, fly, space) records the row's backend gone; such *)
(* a row is not held, and its cleanup confirms with no teardown. With     *)
(* reports on, the guard also sends every started CleanupRequested row as *)
(* lost, on its own `sandbox.worker.authority.<worker_id>` subject, which *)
(* every broker replica subscribes to. A broker checks the report against *)
(* the journal, never the index: a Pending or Running attempt with the    *)
(* reported epoch is compare-and-swapped to Cancelling, which the          *)
(* reconcilers then clean up; anything else is left alone.                *)
(* Running stands for Paused and Suspended too: the code ends all three,   *)
(* since a wake goes to the worker that no longer holds the sandbox.       *)
(*                                                                         *)
(* Switches:                                                               *)
(*   EpochRace   the dispatch carries an epoch only when a second registry *)
(*               query still lists the worker (the code), while the record *)
(*               always stores epoch 1. FALSE: the dispatch always does.   *)
(*   Locate      how a teardown finds the sandbox:                         *)
(*                 "Receipt"       by the receipt, recorded once the       *)
(*                                 backend has named the sandbox (Daytona, *)
(*                                 Vercel, E2B)                            *)
(*                 "ReceiptFirst"  by a receipt for an id the worker       *)
(*                                 chose, recorded before the backend call *)
(*                                 (ACA)                                   *)
(*                 "ReceiptFirstAck" the same, and a started attempt with  *)
(*                                 no receipt is confirmed with no         *)
(*                                 teardown, since nothing was created     *)
(*                 "Lease"         by the lease id, receipt or not.        *)
(*               The receipt kinds refuse a cleanup they cannot locate.    *)
(*   Reopen      what a restart does to a Ready row: "Open" requests its   *)
(*               cleanup, "Adopt" keeps it unseen, "AdoptChecked" keeps it *)
(*               only once the backend shows its sandbox, and otherwise    *)
(*               requests its cleanup, recording the backend gone when the *)
(*               backend says so (e2b, daytona, vercel).                   *)
(*   Vanish      the backend may lose a sandbox while the worker is down.  *)
(*   LoseLedger  the worker may lose its ledger file once.                 *)
(*   Enforce     the guard purges, rather than only warns (the default).   *)
(*   Report      the worker reports the leases it lost (TRUE), or the      *)
(*               broker never learns (FALSE, the code today).              *)
(*   Sweep       a restarted worker destroys the sandbox of a row it       *)
(*               reopened for cleanup, and records its backend gone.       *)
(*                                                                         *)
(* One lease, one attempt, one worker. Time is abstract: a request may    *)
(* time out at any moment, and the deadline passes once, fairly, except   *)
(* under ReportSpec, which checks that a lost lease ends without it.      *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS
    Brokers,        \* broker replicas
    MaxReq,         \* requests per broker that may time out early
    MaxRestarts,    \* worker restarts
    EpochRace,      \* see above
    Locate,
    Reopen,
    LoseLedger,
    Enforce,
    Report,
    Sweep,
    Vanish

ASSUME EpochRace \in BOOLEAN /\ LoseLedger \in BOOLEAN /\ Enforce \in BOOLEAN
ASSUME Report \in BOOLEAN /\ Sweep \in BOOLEAN /\ Vanish \in BOOLEAN
ASSUME Locate \in {"Receipt", "ReceiptFirst", "ReceiptFirstAck", "Lease"}
ASSUME Reopen \in {"Open", "Adopt", "AdoptChecked"}

Statuses == {"None", "Pending", "Running", "Cancelling", "Released"}
Phases == {"Absent", "Starting", "Ready", "CleanupRequested", "Cleaned"}
Owned == {"Pending", "Running", "Cancelling"}
NoReq == [b |-> "none", req |-> 0]
ReceiptFirst == Locate \in {"ReceiptFirst", "ReceiptFirstAck"}

VARIABLES
    jstatus, jsent, jrev,       \* the attempt journal
    hist,                       \* statuses the journal has held
    index,                      \* the active-lease index's copy of the status
    bpc,                        \* per broker: [pc, req, rev]
    net,                        \* requests on their way to the worker
    rep,                        \* replies on their way to brokers
    lnet,                       \* lost reports on their way to brokers
    wphase, wstarted, wreceipt, wepoch,     \* the worker's ledger row
    wgone,                      \* the row records its backend gone
    wbusy,                      \* the allocation holding the gate, or NoReq
    wclean,                     \* cleanups marked, waiting for the gate
    sandbox,                    \* the backend holds the lease's sandbox
    strikes,                    \* the guard's unconfirmed checks
    livePurge,                  \* the guard purged a lease the broker still owns
    expired, released, restarts, lost

vars == <<jstatus, jsent, jrev, hist, index, bpc, net, rep, lnet, wphase, wstarted, wreceipt,
          wepoch, wgone, wbusy, wclean, sandbox, strikes, livePurge, expired, released, restarts,
          lost>>

broker == <<jstatus, jsent, jrev, hist, index, bpc>>
worker == <<wphase, wstarted, wreceipt, wepoch, wgone, wbusy, wclean, sandbox>>

TypeOK ==
    /\ jstatus \in Statuses /\ jsent \in BOOLEAN /\ jrev \in Nat
    /\ index \in Statuses /\ hist \subseteq Statuses
    /\ wphase \in Phases /\ wepoch \in {0, 1} /\ wgone \in BOOLEAN /\ strikes \in 0..2
    /\ lnet \subseteq [b : Brokers, epoch : {0, 1}]
    /\ sandbox \in BOOLEAN /\ livePurge \in BOOLEAN

Init ==
    /\ jstatus = "None" /\ jsent = FALSE /\ jrev = 0 /\ hist = {"None"} /\ index = "None"
    /\ bpc = [b \in Brokers |-> [pc |-> "idle", req |-> 0, rev |-> 0]]
    /\ net = {} /\ rep = {} /\ lnet = {}
    /\ wphase = "Absent" /\ wstarted = FALSE /\ wreceipt = FALSE /\ wepoch = 0 /\ wgone = FALSE
    /\ wbusy = NoReq /\ wclean = {} /\ sandbox = FALSE
    /\ strikes = 0 /\ livePurge = FALSE
    /\ expired = FALSE /\ released = FALSE /\ restarts = 0 /\ lost = FALSE

\* A journal write: the status, the index's blind put of it, and its history.
Journal(s, sent) ==
    /\ jstatus' = s /\ jsent' = sent /\ jrev' = jrev + 1
    /\ index' = s /\ hist' = hist \cup {s}

Me(b) == [b |-> b, req |-> bpc[b].req]
\* A reply to a request its broker stopped waiting on goes nowhere.
Waiting(to) == to.req = bpc[to.b].req /\ bpc[to.b].pc \in {"wait", "cleaning"}
Reply(to, kind) ==
    rep' = IF Waiting(to) THEN rep \cup {[b |-> to.b, req |-> to.req, kind |-> kind]} ELSE rep

\* b sends a request under a new request id and waits for its reply. Ids stop
\* at MaxReq + 1: from MaxReq on, b gives up only on a request nothing can
\* answer, so requests sharing that id never overlap.
NextReq(b) == IF bpc[b].req > MaxReq THEN bpc[b].req ELSE bpc[b].req + 1

Send(b, kind, epoch, pc, rev) ==
    /\ net' = net \cup {[kind |-> kind, b |-> b, req |-> NextReq(b), epoch |-> epoch]}
    /\ bpc' = [bpc EXCEPT ![b] = [pc |-> pc, req |-> NextReq(b), rev |-> rev]]

DispatchEpochs == IF EpochRace THEN {0, 1} ELSE {1}

----------------------------------------------------------------------------
(* Broker *)

Admit(b) ==
    /\ jstatus = "None" /\ bpc[b].pc = "idle"
    /\ Journal("Pending", FALSE)
    /\ bpc' = [bpc EXCEPT ![b].pc = "admitted"]
    /\ UNCHANGED <<lnet, net, rep, worker, strikes, livePurge, expired, released, restarts, lost>>

\* `admit` then `journal_pending_dispatch`: the send goes out even when the
\* journal write lost, and then carries the revision admitted.
JournalAndSend(b) ==
    /\ bpc[b].pc = "admitted"
    /\ \E e \in DispatchEpochs :
        IF jstatus = "Pending"
        THEN /\ Journal("Pending", TRUE)
             /\ Send(b, "dispatch", e, "wait", jrev + 1)
        ELSE /\ UNCHANGED <<jstatus, jsent, jrev, hist, index>>
             /\ Send(b, "dispatch", e, "wait", 1)
    /\ UNCHANGED <<lnet, rep, worker, strikes, livePurge, expired, released, restarts, lost>>

\* `claim_redrive`: past the timeout, move `sent_at` and resend the attempt.
Redrive(b) ==
    /\ bpc[b].pc = "idle" /\ jstatus = "Pending" /\ jsent /\ bpc[b].req < MaxReq
    /\ Journal("Pending", TRUE)
    /\ \E e \in DispatchEpochs : Send(b, "dispatch", e, "wait", jrev + 1)
    /\ UNCHANGED <<lnet, rep, worker, strikes, livePurge, expired, released, restarts, lost>>

\* A client release, decided from the index.
ClientRelease(b) ==
    /\ ~released /\ bpc[b].pc = "idle" /\ index \in {"Pending", "Running"}
    /\ released' = TRUE
    /\ bpc' = [bpc EXCEPT ![b].pc = "cancel"]
    /\ UNCHANGED <<lnet, jstatus, jsent, jrev, hist, index, net, rep, worker, strikes, livePurge,
                   expired, restarts, lost>>

\* The reconciler: cancel a lease past its deadline, retry a Cancelling one.
Reconcile(b) ==
    /\ bpc[b].pc = "idle"
    /\ \/ expired /\ jstatus \in {"Pending", "Running"}
       \/ jstatus = "Cancelling"
    /\ bpc' = [bpc EXCEPT ![b].pc = "cancel"]
    /\ UNCHANGED <<lnet, jstatus, jsent, jrev, hist, index, net, rep, worker, strikes, livePurge,
                   expired, released, restarts, lost>>

\* `cancel_targeted`: journal Cancelling, then ask the worker to clean up.
Cancel(b) ==
    /\ bpc[b].pc = "cancel"
    /\ IF jstatus = "Released"
       THEN /\ bpc' = [bpc EXCEPT ![b].pc = "idle"]
            /\ UNCHANGED <<jstatus, jsent, jrev, hist, index, net>>
       ELSE /\ IF jstatus = "Cancelling" THEN UNCHANGED <<jstatus, jsent, jrev, hist, index>>
                                         ELSE Journal("Cancelling", FALSE)
            /\ Send(b, "cleanup", 0, "cleaning", 0)
    /\ UNCHANGED <<lnet, rep, worker, strikes, livePurge, expired, released, restarts, lost>>

HandleReply(b) ==
    \E r \in rep :
        /\ r.b = b /\ r.req = bpc[b].req /\ bpc[b].pc \in {"wait", "cleaning"}
        /\ rep' = rep \ {r}
        /\ CASE r.kind = "Granted" ->
                    /\ IF jstatus = "Pending" /\ jrev = bpc[b].rev
                       THEN Journal("Running", FALSE)
                       ELSE UNCHANGED <<jstatus, jsent, jrev, hist, index>>
                    /\ bpc' = [bpc EXCEPT ![b].pc = "idle"]
             [] r.kind = "LaunchFailed" ->
                    /\ bpc' = [bpc EXCEPT ![b].pc = "cancel"]
                    /\ UNCHANGED <<jstatus, jsent, jrev, hist, index>>
             [] r.kind = "Cleaned" ->
                    /\ IF jstatus = "Cancelling" THEN Journal("Released", FALSE)
                                                ELSE UNCHANGED <<jstatus, jsent, jrev, hist, index>>
                    /\ bpc' = [bpc EXCEPT ![b].pc = "idle"]
             [] OTHER ->    \* Unavailable, cleanup Failed
                    /\ bpc' = [bpc EXCEPT ![b].pc = "idle"]
                    /\ UNCHANGED <<jstatus, jsent, jrev, hist, index>>
        /\ UNCHANGED <<lnet, net, worker, strikes, livePurge, expired, released, restarts, lost>>

\* Nothing can answer b's request any more.
Unanswerable(b) ==
    LET me == Me(b) IN
    /\ ~\E m \in net : m.b = b /\ m.req = me.req
    /\ wbusy # me /\ me \notin wclean
    /\ ~\E r \in rep : r.b = b /\ r.req = me.req

\* The request times out: early while b has requests to spare, or once it is lost.
GiveUp(b) ==
    /\ bpc[b].pc \in {"wait", "cleaning"}
    /\ bpc[b].req < MaxReq \/ Unanswerable(b)
    /\ bpc' = [bpc EXCEPT ![b].pc = "idle"]
    /\ rep' = {r \in rep : r.b # b}
    /\ UNCHANGED <<lnet, jstatus, jsent, jrev, hist, index, net, worker, strikes, livePurge,
                   expired, released, restarts, lost>>

\* A blind index put of a status read earlier. A put never removes the key.
StaleIndex ==
    /\ \E s \in hist \ {"None"} : index' = s
    /\ UNCHANGED <<lnet, jstatus, jsent, jrev, hist, bpc, net, rep, worker, strikes, livePurge,
                   expired, released, restarts, lost>>

Expire ==
    /\ ~expired /\ jstatus # "None"
    /\ expired' = TRUE
    /\ UNCHANGED <<lnet, broker, net, rep, worker, strikes, livePurge, released, restarts, lost>>

----------------------------------------------------------------------------
(* Worker *)

WDispatch ==
    \E m \in net :
        /\ m.kind = "dispatch" /\ wbusy = NoReq
        /\ net' = net \ {m}
        /\ CASE wphase = "Absent" ->
                    /\ wphase' = "Starting" /\ wstarted' = TRUE /\ wreceipt' = FALSE
                    /\ wepoch' = m.epoch /\ wbusy' = [b |-> m.b, req |-> m.req]
                    /\ UNCHANGED rep
             [] wphase = "Ready" ->
                    /\ Reply(m, "Granted")
                    /\ UNCHANGED <<wphase, wstarted, wreceipt, wepoch, wbusy>>
             [] OTHER ->    \* AlreadyStarted, Cancelled
                    /\ Reply(m, "LaunchFailed")
                    /\ UNCHANGED <<wphase, wstarted, wreceipt, wepoch, wbusy>>
        /\ UNCHANGED <<lnet, wgone, broker, wclean, sandbox, strikes, livePurge, expired, released,
                       restarts, lost>>

\* The allocation in flight has recorded its receipt (a new row has none).
Recorded == wbusy # NoReq /\ wreceipt

\* The allocation may already have created the sandbox: a worker that records
\* its receipt first makes the backend call only after that.
MayCreate == wbusy # NoReq /\ (Recorded \/ ~ReceiptFirst)

\* `record_backend_receipt` before the backend call.
WRecord ==
    /\ ReceiptFirst /\ wbusy # NoReq /\ ~Recorded
    /\ wreceipt' = TRUE
    /\ UNCHANGED <<lnet, wgone, broker, net, rep, wphase, wstarted, wepoch, wbusy, wclean, sandbox,
                   strikes, livePurge, expired, released, restarts, lost>>

\* The allocation completes; a cleanup that arrived meanwhile wins.
WAllocate ==
    /\ MayCreate
    /\ sandbox' = TRUE /\ wreceipt' = TRUE /\ wbusy' = NoReq
    /\ IF wphase = "CleanupRequested"
       THEN Reply(wbusy, "LaunchFailed") /\ UNCHANGED wphase
       ELSE Reply(wbusy, "Granted") /\ wphase' = "Ready"
    /\ UNCHANGED <<lnet, wgone, broker, net, wstarted, wepoch, wclean, strikes, livePurge, expired,
                   released, restarts, lost>>

\* The allocation fails and the row stays Starting. A failure after the
\* backend call may leave the sandbox behind: Daytona's `launch` deletes a
\* sandbox it created but could not start, and a failed delete is ignored.
WAllocFail ==
    /\ wbusy # NoReq
    /\ Reply(wbusy, "LaunchFailed") /\ wbusy' = NoReq
    /\ sandbox' \in {sandbox, sandbox \/ MayCreate}
    /\ UNCHANGED <<lnet, wgone, broker, net, wphase, wstarted, wreceipt, wepoch, wclean, strikes,
                   livePurge, expired, released, restarts, lost>>

\* `cleanup`, first transaction, without the gate.
WCleanupMark ==
    \E m \in net :
        /\ m.kind = "cleanup"
        /\ net' = net \ {m}
        /\ IF wphase = "Cleaned"
           THEN Reply(m, "Cleaned") /\ UNCHANGED <<wphase, wstarted, wclean>>
           ELSE /\ wphase' = "CleanupRequested"
                /\ wstarted' = (wphase # "Absent" /\ wstarted)
                /\ wclean' = wclean \cup {[b |-> m.b, req |-> m.req]}
                /\ UNCHANGED rep
        /\ UNCHANGED <<lnet, wgone, broker, wreceipt, wepoch, wbusy, sandbox, strikes, livePurge,
                       expired, released, restarts, lost>>

\* `cleanup`, under the gate: tear down, then record Cleaned. A row whose
\* backend is recorded gone has nothing left to tear down.
WCleanupRun ==
    \E c \in wclean :
        /\ wbusy = NoReq
        /\ wclean' = wclean \ {c}
        /\ CASE wphase = "Cleaned" ->
                    Reply(c, "Cleaned") /\ UNCHANGED <<wphase, wreceipt, sandbox>>
             [] wgone ->
                    Reply(c, "Cleaned") /\ wphase' = "Cleaned" /\ UNCHANGED <<wreceipt, sandbox>>
             [] wstarted /\ ~wreceipt /\ Locate \in {"Receipt", "ReceiptFirst"} ->
                    Reply(c, "Failed") /\ UNCHANGED <<wphase, wreceipt, sandbox>>
             [] wstarted /\ ~wreceipt /\ Locate = "ReceiptFirstAck" ->
                    Reply(c, "Cleaned") /\ wphase' = "Cleaned" /\ UNCHANGED <<wreceipt, sandbox>>
             [] OTHER ->
                    /\ Reply(c, "Cleaned")
                    /\ wphase' = "Cleaned" /\ wreceipt' = FALSE
                    /\ sandbox' = (sandbox /\ ~wstarted)
        /\ UNCHANGED <<lnet, wgone, broker, net, wstarted, wepoch, wbusy, strikes, livePurge,
                       expired, released, restarts, lost>>

\* A restart loses the work in flight. An allocation interrupted after its
\* backend call may have created the sandbox; one that records its receipt
\* first makes that call only once the receipt is recorded.
\* With Vanish, the backend may lose the sandbox of a Ready row meanwhile. A
\* checked adoption looks the sandbox up: one it finds is kept, unless it
\* cannot vouch for it (`unknown`); one it does not find is recorded gone.
\* A lookup that fails stops the restart, which is a restart not taken.
WRestart ==
    /\ restarts < MaxRestarts
    /\ restarts' = restarts + 1
    /\ \E created \in {sandbox, sandbox \/ MayCreate} :
        sandbox' \in IF Vanish /\ wphase = "Ready" THEN {created, FALSE} ELSE {created}
    /\ \E unknown \in IF Reopen = "AdoptChecked" /\ wphase = "Ready" THEN BOOLEAN ELSE {FALSE} :
        LET checked == Reopen = "AdoptChecked" /\ wphase = "Ready"
            reopened == wphase = "Starting"
                        \/ (wphase = "Ready" /\ Reopen = "Open")
                        \/ (checked /\ (unknown \/ ~sandbox'))
        IN /\ wphase' = IF reopened THEN "CleanupRequested" ELSE wphase
           /\ wgone' = (wgone \/ (checked /\ ~unknown /\ ~sandbox'))
    /\ wbusy' = NoReq /\ wclean' = {}
    /\ UNCHANGED <<lnet, broker, net, rep, wstarted, wreceipt, wepoch, strikes, livePurge,
                   expired, released, lost>>

\* The startup sweep (docker, firecracker, proxmox, fly, space): destroy what
\* the worker owns and record the reopened row's backend gone.
WSweep ==
    /\ Sweep /\ restarts > 0 /\ wphase = "CleanupRequested" /\ wbusy = NoReq /\ ~wgone
    /\ sandbox' = FALSE /\ wgone' = TRUE
    /\ UNCHANGED <<lnet, broker, net, rep, wphase, wstarted, wreceipt, wepoch, wbusy, wclean,
                   strikes, livePurge, expired, released, restarts, lost>>

WLoseLedger ==
    /\ LoseLedger /\ ~lost /\ wbusy = NoReq /\ wclean = {}
    /\ lost' = TRUE
    /\ wphase' = "Absent" /\ wstarted' = FALSE /\ wreceipt' = FALSE /\ wepoch' = 0 /\ wgone' = FALSE
    /\ UNCHANGED <<lnet, broker, net, rep, wbusy, wclean, sandbox, strikes, livePurge,
                   expired, released, restarts>>

----------------------------------------------------------------------------
(* Authority guard *)

Held == wphase \in {"Starting", "Ready", "CleanupRequested"} /\ wreceipt /\ ~wgone
Confirmed == index \in Owned /\ wepoch = 1

GuardCheck ==
    /\ Held
    /\ IF Confirmed THEN strikes > 0 /\ strikes' = 0 ELSE strikes < 2 /\ strikes' = strikes + 1
    /\ UNCHANGED <<broker, net, rep, lnet, worker, livePurge, expired, released, restarts, lost>>

GuardPurge ==
    /\ Enforce /\ Held /\ ~Confirmed /\ strikes = 2 /\ wbusy = NoReq
    /\ sandbox' = FALSE /\ wphase' = "Cleaned" /\ wreceipt' = FALSE /\ strikes' = 0
    /\ livePurge' = (livePurge \/ jstatus \in {"Pending", "Running"})
    /\ UNCHANGED <<broker, net, rep, lnet, wstarted, wepoch, wgone, wbusy, wclean, expired,
                   released, restarts, lost>>

\* Every tick, the guard reports each started row reopened for cleanup as
\* lost. The request goes to every broker replica and waits on no broker
\* request, so it carries no request id and no timeout drops it.
WReportLost ==
    /\ Report /\ wphase = "CleanupRequested" /\ wstarted
    /\ lnet' = lnet \cup {[b |-> b, epoch |-> wepoch] : b \in Brokers}
    /\ UNCHANGED <<broker, net, rep, worker, strikes, livePurge, expired, released, restarts, lost>>

\* `report_lost_lease`, under the attempt lock and against the journal: a
\* Pending or Running attempt with the reported epoch goes to Cancelling, by
\* compare-and-swap, and the reconcilers clean it up. Anything else (an
\* epoch mismatch, a lease already Cancelling or Released) is left alone.
BLost(b) ==
    \E m \in lnet :
        /\ m.b = b
        /\ lnet' = lnet \ {m}
        /\ IF jstatus \in {"Pending", "Running"} /\ m.epoch = 1
           THEN Journal("Cancelling", FALSE)
           ELSE UNCHANGED <<jstatus, jsent, jrev, hist, index>>
        /\ UNCHANGED <<bpc, net, rep, worker, strikes, livePurge, expired, released, restarts, lost>>

----------------------------------------------------------------------------

Progress ==
    \/ \E b \in Brokers : Admit(b) \/ JournalAndSend(b) \/ Redrive(b) \/ Reconcile(b)
                         \/ Cancel(b) \/ HandleReply(b) \/ GiveUp(b) \/ BLost(b)
    \/ WDispatch \/ WRecord \/ WAllocate \/ WCleanupMark \/ WCleanupRun \/ GuardCheck \/ GuardPurge
    \/ WSweep \/ WReportLost \/ Expire

Next ==
    \/ Progress
    \/ \E b \in Brokers : ClientRelease(b)
    \/ StaleIndex \/ WAllocFail \/ WRestart \/ WLoseLedger

Spec == Init /\ [][Next]_vars

\* Brokers, the worker and the guard keep working, and requests that cannot
\* be answered time out. Faults are not forced.
Working ==
    /\ \A b \in Brokers : WF_vars(Admit(b)) /\ WF_vars(JournalAndSend(b)) /\ WF_vars(Reconcile(b))
                         /\ WF_vars(Cancel(b)) /\ WF_vars(HandleReply(b))
                         /\ WF_vars(Unanswerable(b) /\ GiveUp(b))
    /\ WF_vars(WDispatch) /\ WF_vars(WRecord) /\ WF_vars(WAllocate) /\ WF_vars(WCleanupMark) /\ WF_vars(WCleanupRun)
    /\ WF_vars(GuardCheck) /\ WF_vars(GuardPurge)

\* ... and the deadline passes.
FairSpec == Spec /\ Working /\ WF_vars(Expire)

\* ... and, with no deadline to fall back on, the worker sweeps and reports
\* and every broker handles the reports it receives.
ReportSpec ==
    /\ Spec /\ Working
    /\ WF_vars(WSweep) /\ WF_vars(WReportLost) /\ \A b \in Brokers : WF_vars(BLost(b))

----------------------------------------------------------------------------
(* Properties *)

\* The guard never purges a sandbox the broker still treats as the lease's.
NoLivePurge == ~livePurge

\* Once the broker records the lease Released, its sandbox is gone.
ReleasedMeansGone == jstatus = "Released" => ~sandbox

\* A lease still running before its deadline is held by a Ready row, so the
\* worker serves it.
RunningIsServed == (jstatus = "Running" /\ ~expired /\ ~released) => wphase = "Ready"

\* A row the worker serves has its sandbox.
ReadyHasSandbox == wphase = "Ready" => sandbox

\* Every lease ends Released with nothing left on the backend.
EventuallyGone == <>[](jstatus = "Released" /\ ~sandbox)

\* A running lease the worker no longer serves ends Released, deadline or not.
UnservedEndsReleased == (jstatus = "Running" /\ wphase # "Ready") ~> jstatus = "Released"

\* Nothing reopens a Released lease, a lost report included.
ReleasedIsFinal == [][jstatus = "Released" => jstatus' = "Released"]_vars

\* Brokers are interchangeable; for safety-only configs.
Symmetry == Permutations(Brokers)
=============================================================================
