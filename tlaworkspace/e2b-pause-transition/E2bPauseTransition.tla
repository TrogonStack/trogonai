----------------------- MODULE E2bPauseTransition -----------------------
EXTENDS TLC

CONSTANT Fence
ASSUME Fence \in BOOLEAN

VARIABLES native, original, disconnected, pending, replacement
vars == <<native, original, disconnected, pending, replacement>>

\* The original worker journaled its pause before sending the HTTP request.
\* A provider may first admit it after the worker disconnects.
Init ==
    /\ native = "Running" /\ original = "Waiting" /\ pending = TRUE
    /\ disconnected = FALSE /\ replacement = "BeforePause"

Commit ==
    /\ original = "Waiting" /\ original' = "Committed"
    /\ UNCHANGED <<native, disconnected, pending, replacement>>

Finish ==
    /\ original = "Committed" /\ original' = "Applied"
    /\ native' = IF native = "Absent" THEN "Absent" ELSE "Paused"
    /\ UNCHANGED <<disconnected, pending, replacement>>

\* A read of native state never clears the marker. Only the issuing worker
\* recording its own terminal reply at the claimed revision can clear it.
RecordReply ==
    /\ original = "Applied" /\ ~disconnected /\ pending /\ pending' = FALSE
    /\ UNCHANGED <<native, original, disconnected, replacement>>

Disconnect ==
    /\ ~disconnected /\ disconnected' = TRUE
    /\ UNCHANGED <<native, original, pending, replacement>>

ReplacementPause ==
    /\ disconnected /\ replacement = "BeforePause" /\ original # "Committed"
    /\ (~Fence \/ ~pending)
    /\ replacement' = "Paused" /\ native' = "Paused"
    /\ UNCHANGED <<original, disconnected, pending>>

ReplacementResume ==
    /\ replacement = "Paused" /\ original # "Committed"
    /\ replacement' = "Resumed" /\ native' = "Running"
    /\ UNCHANGED <<original, disconnected, pending>>

\* Exact cleanup can retire this native identity without issuing a resume.
Release ==
    /\ Fence /\ disconnected /\ pending /\ replacement = "BeforePause"
    /\ replacement' = "Released" /\ native' = "Absent"
    /\ UNCHANGED <<original, disconnected, pending>>

Next == Commit \/ Finish \/ RecordReply \/ Disconnect \/ ReplacementPause \/ ReplacementResume \/ Release
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(Commit) /\ WF_vars(Finish) /\ WF_vars(Disconnect)
                 /\ WF_vars(ReplacementPause) /\ WF_vars(ReplacementResume) /\ WF_vars(Release)

TypeOK ==
    /\ native \in {"Running", "Paused", "Absent"}
    /\ original \in {"Waiting", "Committed", "Applied"}
    /\ replacement \in {"BeforePause", "Paused", "Resumed", "Released"}
    /\ disconnected \in BOOLEAN /\ pending \in BOOLEAN

ResumePreserved == replacement = "Resumed" => native = "Running"
ReleasePreserved == replacement = "Released" => native = "Absent"
RecoveryFinishes == <>(replacement \in {"Resumed", "Released"})
=========================================================================
