---------------------------- MODULE Lifecycle ----------------------------
EXTENDS Integers

\* A root initially acquired by worker 1 shares an origin with an
\* external promise. Worker 2 can take over. Either engine can accept
\* either worker's requests.
CONSTANT Fault
Engines == {"east", "west"}
Deadline == 2
MaxRevision == 4
Pending == [state |-> "pending", value |-> 0, settledAt |-> 0, seq |-> 0]
Initial == [rev |-> 0, promise |-> Pending, sibling |-> Pending,
            version |-> 1, acquired |-> TRUE]
NextSeq(r) == IF r.promise = Pending /\ r.sibling = Pending THEN 1 ELSE 2

VARIABLES head, replica, cache, now, leader, lag, first, error
vars == <<head, replica, cache, now, leader, lag, first, error>>

Idle == [base |-> Initial, op |-> "idle", at |-> 0]
Owner(v) == IF v = 1 THEN "worker1" ELSE "worker2"

Init ==
    /\ head = Initial /\ replica = Initial
    /\ cache = [e \in Engines |-> Idle]
    /\ now = 0 /\ leader = 1
    /\ lag = [e \in Engines |-> -1]
    /\ first = [root |-> Pending, sibling |-> Pending] /\ error = "none"

\* -1 means no usable sample. A probe received at now carries the
\* broker timestamp now - lag. Equal clock rates preserve that offset.
Probe(e) ==
    /\ \/ lag' = [lag EXCEPT ![e] = 0]
       \/ now > 0 /\ lag' = [lag EXCEPT ![e] = 1]
    /\ UNCHANGED <<head, replica, cache, now, leader, first, error>>

LoseProbe(e) ==
    /\ lag' = [lag EXCEPT ![e] = -1]
    /\ UNCHANGED <<head, replica, cache, now, leader, first, error>>

Elect ==
    /\ leader = 1 /\ leader' = 2
    /\ lag' = [e \in Engines |-> -1]
    /\ UNCHANGED <<head, replica, cache, now, first, error>>

Tick ==
    /\ now < Deadline /\ now' = now + 1
    /\ UNCHANGED <<head, replica, cache, leader, lag, first, error>>

Replicate ==
    /\ replica' = head
    /\ UNCHANGED <<head, cache, now, leader, lag, first, error>>

Local(e) == IF e = "east" THEN now + 1 ELSE now - 1
Estimate(e) == IF Fault = "WallClock" THEN Local(e) ELSE now - lag[e]

\* The lease wake for version 1 can arrive repeatedly. Its successor's
\* lease is outside the root lifetime. A due lease alone does not fence.
Eligible(r, t) ==
    IF r.promise # Pending THEN
        IF Fault \in {"Rewrite", "Renumber"} THEN {"retry"} ELSE {}
    ELSE IF t >= Deadline THEN {"expire"}
    ELSE IF ~r.acquired THEN {"acquire"}
    ELSE (IF Fault = "StaleOwner" THEN {Owner(1), Owner(r.version)} ELSE {Owner(r.version)})
         \cup (IF (t >= 1 \/ Fault = "EarlyWake") /\ (r.version = 1 \/ Fault = "OldWake")
               THEN {"wake"} ELSE {})

Load(e, r) ==
    /\ cache[e] = Idle /\ lag[e] >= 0 /\ head.rev < MaxRevision
    /\ \E op \in Eligible(r, Estimate(e)) :
          cache' = [cache EXCEPT ![e] = [base |-> r, op |-> op, at |-> Estimate(e)]]
    /\ UNCHANGED <<head, replica, now, leader, lag, first, error>>

Apply(r, op, t) ==
    CASE op = "wake" -> [r EXCEPT !.acquired = FALSE]
      [] op = "acquire" -> [r EXCEPT !.acquired = TRUE, !.version = @ + 1]
      [] op = "retry" -> IF Fault = "Renumber" THEN [r EXCEPT !.promise.seq = @ + 1]
                         ELSE [r EXCEPT !.promise.value = 3]
      [] OTHER ->
          [r EXCEPT !.acquired = FALSE,
                    !.promise = [state |-> IF op = "expire" THEN "timeout" ELSE "resolved",
                                 value |-> IF op = "expire" THEN 0 ELSE IF op = Owner(1) THEN 1 ELSE 2,
                                 settledAt |-> IF op = "expire" THEN Deadline ELSE t,
                                 seq |-> NextSeq(r)]]

\* An independent commit to the same origin can invalidate either cache
\* even after the task has settled. No lease or timeout for this sibling.
SettleSibling ==
    /\ head.sibling = Pending /\ head.rev < MaxRevision
    /\ head' = [head EXCEPT !.rev = @ + 1,
                  !.sibling = [state |-> "resolved", value |-> 3,
                               settledAt |-> now,
                               seq |-> IF Fault = "ReuseSeq" THEN 1 ELSE NextSeq(head)]]
    /\ first' = [first EXCEPT !.sibling = head'.sibling]
    /\ UNCHANGED <<replica, cache, now, leader, lag, error>>

Save(e) ==
    /\ cache[e] # Idle
    /\ cache' = [cache EXCEPT ![e] = Idle]
    /\ UNCHANGED <<replica, now, leader, lag>>
    /\ LET c == cache[e]
           conflict == c.base.rev # head.rev
       IN IF head.rev = MaxRevision \/ (conflict /\ Fault # "BlindSave")
          THEN UNCHANGED <<head, first, error>>
          ELSE /\ head' = [Apply(c.base, c.op, c.at) EXCEPT !.rev = head.rev + 1]
               /\ first' = IF first.root = Pending THEN [first EXCEPT !.root = head'.promise]
                          ELSE first
               /\ error' = CASE conflict -> "conflict"
                             [] c.op \in {Owner(1), Owner(2)} /\ c.op # Owner(head.version) -> "owner"
                             [] c.op = "wake" /\ now < 1 -> "early"
                             [] c.op = "wake" /\ head.version # 1 -> "wake"
                             [] OTHER -> error

Next ==
    \/ Tick \/ Elect \/ Replicate \/ SettleSibling
    \/ \E e \in Engines :
         \/ Probe(e) \/ LoseProbe(e) \/ Save(e)
         \/ \E r \in {head, replica} : Load(e, r)

Spec == Init /\ [][Next]_vars

NoEarlyExpiry == head.promise.state = "timeout" => now >= Deadline
CurrentOwner == error # "owner"
CurrentWake == error # "wake"
ConditionalSave == error # "conflict"
NoEarlyWake == error # "early"
RetainedOutcome == head.promise = first.root /\ head.sibling = first.sibling
UniqueSequence ==
    LET r == head.promise
        s == head.sibling
    IN IF r # Pending /\ s # Pending THEN {r.seq, s.seq} = {1, 2}
       ELSE IF r # Pending \/ s # Pending THEN r.seq + s.seq = 1
       ELSE r.seq + s.seq = 0

\* A due lease and fulfillment can race. Each order must be reachable.
NoFulfillmentAtLease ==
    ~(head.promise.state = "resolved" /\ head.promise.settledAt = 1 /\ head.version = 1)
NoTakeoverWin == ~(head.promise.state = "resolved" /\ head.version = 2)
=============================================================================
