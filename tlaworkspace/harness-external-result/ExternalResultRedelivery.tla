---------------------- MODULE ExternalResultRedelivery ----------------------
EXTENDS ExternalResult

\* Follow the same receipt through two lost replies. The first owner dies
\* after acceptance. The successor retries application after its reply is lost.
VARIABLE step
WitnessInit == Init /\ step = 0
WitnessNext ==
    /\ step < 7
    /\ CASE step = 0 -> Deliver("A") /\ acknowledged' = {}
         [] step = 1 -> Crash
         [] step = 2 -> Deliver("A") /\ acknowledged' = {"A"}
         [] step = 3 -> Recover
         [] step = 4 -> ReadReceipt
         [] step = 5 -> Apply /\ hasReceipt'
         [] step = 6 -> Apply /\ ~hasReceipt'
    /\ step' = step + 1
WitnessSpec == WitnessInit /\ [][WitnessNext]_<<vars, step>>
RedeliveryUnrecovered ==
    ~(step = 7 /\ applications = <<[worker |-> "successor", value |-> "A"]>>)

=============================================================================
