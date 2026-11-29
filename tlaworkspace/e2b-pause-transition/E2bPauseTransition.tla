----------------------- MODULE E2bPauseTransition -----------------------
EXTENDS TLC

CONSTANTS SerializeCommitted, PendingMaySurvive
ASSUME SerializeCommitted \in BOOLEAN /\ PendingMaySurvive \in BOOLEAN

VARIABLES original, disconnected, replacement, running
vars == <<original, disconnected, replacement, running>>

Init ==
    /\ original = "Waiting" /\ disconnected = FALSE
    /\ replacement = "BeforePause" /\ running = TRUE

\* Only the provider can commit the original request to a native transition.
Commit ==
    /\ original = "Waiting" /\ original' = "Committed"
    /\ UNCHANGED <<disconnected, replacement, running>>

Finish ==
    /\ original = "Committed" /\ original' = "Applied" /\ running' = FALSE
    /\ UNCHANGED <<disconnected, replacement>>

\* A committed transition survives caller cancellation. A waiting request can
\* be canceled, or (in one configuration) arrive after the disconnect.
Disconnect ==
    /\ ~disconnected /\ disconnected' = TRUE
    /\ original' \in IF original # "Waiting" THEN {original}
                      ELSE IF PendingMaySurvive THEN {"Waiting", "Canceled"} ELSE {"Canceled"}
    /\ UNCHANGED <<replacement, running>>

\* The replacement's successful calls each combine provider effect and reply.
\* When transitions serialize, its calls must wait for a committed pause.
Available == ~SerializeCommitted \/ original # "Committed"

ReplacementPause ==
    /\ disconnected /\ replacement = "BeforePause" /\ Available
    /\ replacement' = "Paused" /\ running' = FALSE
    /\ UNCHANGED <<original, disconnected>>

ReplacementResume ==
    /\ replacement = "Paused" /\ Available
    /\ replacement' = "Resumed" /\ running' = TRUE
    /\ UNCHANGED <<original, disconnected>>

Next == Commit \/ Finish \/ Disconnect \/ ReplacementPause \/ ReplacementResume
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(Commit) /\ WF_vars(Finish) /\ WF_vars(Disconnect)
                 /\ WF_vars(ReplacementPause) /\ WF_vars(ReplacementResume)

TypeOK ==
    /\ original \in {"Waiting", "Committed", "Applied", "Canceled"}
    /\ replacement \in {"BeforePause", "Paused", "Resumed"}
    /\ disconnected \in BOOLEAN /\ running \in BOOLEAN

ResumePreserved == replacement = "Resumed" => running
RecoveryFinishes == <>(replacement = "Resumed" /\ original \in {"Applied", "Canceled"})
=========================================================================
