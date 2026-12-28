---------------------------- MODULE Handoff ----------------------------
\* A parent worker hands one remote child to the worker named by its target.
EXTENDS Naturals

CONSTANT Fault
VARIABLES parent, child, version, owner, offers, crashed, expired
vars == <<parent, child, version, owner, offers, crashed, expired>>

Attempts == 2

Init ==
    /\ parent = "running" /\ child = "absent" /\ version = 0
    /\ owner = "none" /\ offers = {} /\ crashed = 0 /\ expired = 0

\* promise.create commits the pending child and its offer together. A parent
\* that replays finds the child and offers nothing new.
Create ==
    /\ parent = "running" /\ parent' = "created"
    /\ IF child = "absent"
       THEN /\ child' = "pending"
            /\ offers' = IF Fault = "Unoffered" THEN {} ELSE {version}
       ELSE UNCHANGED <<child, offers>>
    /\ UNCHANGED <<version, owner, crashed, expired>>

\* The redundant task.create: the parent acquires the child it just offered.
\* Only the first acquisition matters, so later passes do not repeat it.
CallerCreate ==
    /\ Fault = "CallerLease" /\ parent = "created"
    /\ child = "pending" /\ version = 0
    /\ child' = "acquired" /\ owner' = "caller" /\ version' = version + 1
    /\ UNCHANGED <<parent, offers, crashed, expired>>

Suspend ==
    /\ parent = "created" /\ parent' = "suspended"
    /\ UNCHANGED <<child, version, owner, offers, crashed, expired>>

\* A crashed parent runs again from its journal.
ParentCrash ==
    /\ parent = "created" /\ crashed < Attempts
    /\ parent' = "running" /\ crashed' = crashed + 1
    /\ UNCHANGED <<child, version, owner, offers, expired>>

\* An offer for another version, or for an acquired child, is refused with
\* 409 and consumed.
Deliver(v) ==
    /\ v \in offers /\ offers' = offers \ {v}
    /\ IF child = "pending" /\ version = v
       THEN child' = "acquired" /\ owner' = "target" /\ version' = v + 1
       ELSE UNCHANGED <<child, owner, version>>
    /\ UNCHANGED <<parent, crashed, expired>>

Fulfill ==
    /\ child = "acquired" /\ owner = "target"
    /\ child' = "fulfilled" /\ owner' = "none"
    /\ UNCHANGED <<parent, version, offers, crashed, expired>>

\* The target worker stops renewing. Nothing else lets its lease run out.
TargetCrash ==
    /\ child = "acquired" /\ owner = "target" /\ crashed < Attempts
    /\ owner' = "dead" /\ crashed' = crashed + 1
    /\ UNCHANGED <<parent, child, version, offers, expired>>

\* A suspended caller never renews the child's lease either.
Expire ==
    /\ child = "acquired" /\ owner \in {"dead", "caller"}
    /\ child' = "pending" /\ owner' = "none" /\ expired' = expired + 1
    /\ offers' = offers \cup {version}
    /\ UNCHANGED <<parent, version, crashed>>

Next ==
    \/ Create \/ CallerCreate \/ Suspend \/ ParentCrash
    \/ (\E v \in offers: Deliver(v)) \/ Fulfill \/ TargetCrash \/ Expire
Spec == Init /\ [][Next]_vars
        /\ WF_vars(Create) /\ WF_vars(\E v \in offers: Deliver(v))
        /\ WF_vars(Fulfill) /\ WF_vars(Expire)

\* Only a worker that will run the child holds its lease.
HolderRunsChild == child = "acquired" => owner # "caller"
\* Expiry is a crash rescue, never a step of an ordinary handoff.
ExpiryNeedsCrash == expired <= crashed
Runs == (child # "absent") ~> (child = "fulfilled")

\* Reachability check: a crashed target is still rescued by expiry.
NoRescue == ~(expired > 0 /\ child = "fulfilled")
=============================================================================
