----------------------- MODULE JournalHandoffCheckpoints ---------------------
EXTENDS JournalHandoff

VARIABLE snapshot
checkpointVars == <<vars, snapshot>>
CheckpointInit == Init /\ snapshot = None

\* A snapshot represents the prefix through 'at'. The inherited log is the
\* logical history; only its suffix after 'at' is still stored as events.
CheckpointAuthority(w, expectedEpoch) ==
    AuthErr(w) = "ok" /\ Receipt(w).e = expectedEpoch

Checkpoint(w, currentCursor) ==
    /\ HoldsClaim(w)
    /\ cur[w] # Unknown
    /\ LET e == IF currentCursor THEN epoch ELSE Receipt(w).e
           s == IF currentCursor THEN Len(log) ELSE cur[w]
           ok == CheckpointAuthority(w, e) /\ e = epoch /\ s = Len(log)
       IN /\ snapshot' = IF ok THEN [writer |-> w, at |-> s] ELSE snapshot
          /\ Respond(IF currentCursor THEN "checkpoint-current" ELSE "checkpoint",
                     w, IF ok THEN "ok" ELSE "Fenced")
    /\ UNCHANGED <<now, store, worker, acked>>

ReadSnapshot ==
    /\ Respond("read-snapshot", None, IF snapshot = None THEN "empty" ELSE snapshot.writer)
    /\ UNCHANGED <<now, store, worker, acked, snapshot>>

CheckpointNext ==
    \/ Next /\ UNCHANGED snapshot
    \/ ReadSnapshot
    \/ \E w \in Workers, currentCursor \in BOOLEAN : Checkpoint(w, currentCursor)

CheckpointSpec == CheckpointInit /\ [][CheckpointNext]_checkpointVars
CheckpointView == <<View, snapshot>>

\* Evaluate authority at the write. A later successor may legitimately load
\* a snapshot written by its predecessor.
CheckpointsByCurrentClaim ==
    [][snapshot' # snapshot =>
        /\ snapshot'.writer = LastClaim.w
        /\ epoch = LastClaim.e
        /\ ~halted /\ LastClaim.out = None /\ now < LastClaim.dl
        /\ snapshot'.at = Len(log)]_checkpointVars

\* A cursor-only implementation still verifies the current epoch and sequence,
\* but a former owner can obtain that cursor from an unclaimed load.
CursorOnly(w, expectedEpoch) == TRUE

=============================================================================
