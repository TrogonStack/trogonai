"""Each changed transition must break its named theorem and falsify its witness."""

OLD = '⟨"resolved", "v", some 1⟩'
NEW = '⟨"rejected", "w", some 2⟩'
EMPTY = '⟨0, fun _ => .pending none⟩'


def retained(seq):
    prior = f".terminal {OLD} {seq}"
    return f"(settle ⟨7, fun _ => {prior}⟩ 0 {NEW}).map (fun s => s.lookup 0) = some ({prior})"


def batch(deadline):
    return (f"(expirePair {EMPTY} ⟨{deadline}, 2, true⟩ ⟨1, 1, false⟩).map "
            "(fun s => s.lookup 1) = some (.terminal (expire ⟨1, 1, false⟩) (some 1))")


# Rule, theorem, original transition fragment, replacement, closed Lean proposition.
CONTROLS = [
    ("overwrite", "Settlement.retained",
     ".terminal _ _ => some s", ".terminal _ _ => some (write s id result s.last s.last)",
     retained("(some 7)")),
    ("backfill", "Settlement.legacy",
     ".terminal _ _ => some s", ".terminal old _ => some (write s id old s.last s.last)",
     retained("none")),
    ("renumber", "Settlement.prenumbered",
     "write s id result s.last seq", "write s id result s.last (seq + 1)",
     (f"(settle ⟨0, fun _ => .pending (some 7)⟩ 0 {NEW}).map (fun s => s.lookup 0) = "
     f"some (.terminal {NEW} (some 7))")),
    ("exhaustion", "Settlement.exhausted",
     "s.last < ceiling then", "s.last ≤ ceiling then",
     f"(settle ⟨ceiling, fun _ => .pending none⟩ 0 {NEW}).isNone = true"),
    ("reset", "Settlement.monotone",
     "write s id result s.last seq", "write s id result 0 seq",
     f"(settle ⟨8, fun _ => .pending (some 7)⟩ 0 {NEW}).map Origin.last = some 8"),
    ("reuse", "Settlement.increasing",
     "result (s.last + 1) (s.last + 1)", "result s.last s.last",
     f"((settle {EMPTY} 0 {NEW}).bind (fun s => settle s 1 {NEW})).map Origin.last = some 2"),
    ("skip", "Settlement.numbered",
     "result (s.last + 1) (s.last + 1)", "result (s.last + 1) (s.last + 2)",
     f"(settle {EMPTY} 0 {NEW}).map (fun s => s.lookup 0) = some (.terminal {NEW} (some 1))"),
    ("reverseDeadline", "Settlement.earlier",
     "if x.deadline < y.deadline", "if x.deadline > y.deadline", batch(2)),
    ("reverseId", "Settlement.ties", "∧ x.id < y.id)", "∧ x.id > y.id)", batch(1)),
    ("inputOrder", "Settlement.tieOrder", "∧ x.id < y.id)", "∧ x.id = y.id)",
     (f"(expirePair {EMPTY} ⟨1, 1, false⟩ ⟨1, 2, true⟩).map (fun s => s.lookup 1) = "
     "some (.terminal (expire ⟨1, 1, false⟩) (some 1))")),
    ("earlyWake", "Lease.early",
     "armed ≤ now then", "armed ≤ now + 1 then",
     "wake (.acquired 1 2 4) 1 4 3 = .acquired 1 2 4"),
    ("oldVersion", "Lease.obsolete",
     "current = v ∧ deadline", "current ≥ v ∧ deadline",
     "wake (.acquired 2 2 4) 1 4 4 = .acquired 2 2 4"),
    ("oldDeadline", "Lease.obsolete",
     "deadline = armed", "deadline ≥ armed",
     "wake (.acquired 1 2 5) 1 4 5 = .acquired 1 2 5"),
    ("lateWake", "Lease.wakeFirst", "armed ≤ now then", "armed < now then",
     "wake (.acquired 1 2 4) 1 4 4 = .pending 1"),
    ("pendingFulfill", "Lease.wakeFirst",
     "fulfilled current else t\n  | _ => t",
     "fulfilled current else t\n  | pending n => fulfilled n\n  | _ => t",
     "fulfill (wake (.acquired 1 2 4) 1 4 4) 1 4 9 = .pending 1"),
    ("revokeWinner", "Lease.fulfillFirst",
     "pending current else t\n  | _ => t",
     "pending current else t\n  | fulfilled n => pending n\n  | _ => t",
     "wake (fulfill (.acquired 1 2 4) 1 4 9) 1 4 4 = .fulfilled 1"),
    ("reuseVersion", "Lease.takeover",
     "acquired (current + 1) owner", "acquired current owner",
     "fulfill (acquire (wake (.acquired 1 2 4) 1 4 4) 1 3 8) 1 5 9 = .acquired 2 3 8"),
    ("staleFulfill", "Lease.staleVersion",
     "current = v ∧ now", "current ≥ v ∧ now",
     "fulfill (.acquired 2 3 8) 1 5 9 = .acquired 2 3 8"),
    ("expiredRoot", "Lease.expiredRoot", "now < root then", "now ≤ root then",
     "fulfill (.acquired 1 2 4) 1 4 4 = .acquired 1 2 4"),
    ("fractionalTick", "Clock.lowerBound", "max 0 (age - 1)", "age",
     "estimate (10000000 / 1000000) (1000000 / 1000000 - 999999 / 1000000) ≤ 10000001 / 1000000"),
    ("overflow", "Clock.overflow",
     "saturate (stamp + max 0 (age - 1))", "stamp + max 0 (age - 1)",
     "estimate 9223372036854775807 2 = 9223372036854775807"),
    ("ageLimit", "Clock.limits", "age ≤ 65000 then", "age < 65000 then",
     "reading (some ⟨0, 0, 1⟩) 65000 = some 65000"),
    ("stale", "Clock.limits", "age ≤ 65000 then", "age ≤ 65001 then",
     "reading (some ⟨0, 0, 1⟩) 65001 = none"),
    ("receiptAge", "Clock.limits", "let age := saturate (now - p.received)", "let age := saturate (now - p.sent)",
     "reading (some ⟨0, 2, 1⟩) 2 = some 1"),
    ("excess", "Clock.limits", "rtt ≤ 1000", "rtt ≤ 1001",
     "reading (some ⟨0, 1001, 1⟩) 1001 = none"),
    ("future", "Clock.limits", "∧ 0 ≤ age ∧", "∧ -1 ≤ age ∧",
     "reading (some ⟨0, 1, 1⟩) 0 = none"),
    ("rttLimit", "Clock.limits", "rtt ≤ 1000", "rtt < 1000",
     "reading (some ⟨0, 1000, 1⟩) 1000 = some 1"),
    ("negativeRtt", "Clock.limits", "0 ≤ rtt", "(-1) ≤ rtt",
     "reading (some ⟨1, 0, 1⟩) 0 = none"),
    ("losePrior", "Clock.uncertain",
     "if precise prior then old", "if precise prior then none",
     "record (some ⟨0, 0, 1⟩) ⟨0, 1001, 2⟩ = some ⟨0, 0, 1⟩"),
    ("suspend", "Clock.suspended",
     "if started = current ∧", "if started ≤ current ∧",
     "install none ⟨2, 2, 3⟩ (some 1) (some 1) 0 1 = none"),
    ("authority", "Clock.authorityLost",
     "before ≠ after ∨ after = none", "before = none ∨ after = none",
     "install none ⟨2, 2, 3⟩ (some 1) (some 2) 0 0 = none"),
    ("discardStable", "Clock.stable", "if started = current ∧", "if started ≠ current ∧",
     "install none ⟨2, 2, 3⟩ (some 1) (some 1) 0 0 = some ⟨2, 2, 3⟩"),
    ("exclusive", "Clock.boundary", "decide (deadline ≤ now)", "decide (deadline < now)",
     "due 1 (some 1) = some true"),
    ("cachedTime", "Clock.resample",
     "if conflict then reloaded", "if conflict then reloaded.map (fun _ => first)",
     "dispatch 5 4 true (some 5) = some true"),
    ("fallbackTime", "Clock.conflictAtDeadline",
     "if conflict then reloaded", "if conflict then reloaded.orElse (fun _ => some first)",
     "dispatch 5 4 true none = none"),
]
