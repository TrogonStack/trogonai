namespace DeciderStore

variable {Event State Position : Type}

theorem snapshotReplay (step : State → Event → State) (initial snapshot : State)
    (history prefixEvents suffix : List Event)
    (valid : snapshot = prefixEvents.foldl step initial)
    (complete : history = prefixEvents ++ suffix) :
    suffix.foldl step snapshot = history.foldl step initial := by
  subst snapshot
  subst history
  induction prefixEvents generalizing initial with
  | nil => rfl
  | cons event rest ih => exact ih (step initial event)

structure History (Position Event : Type) where
  position : Option Position
  events : List Event

structure Batch (Event : Type) where
  first : Event
  rest : List Event

inductive Reply where
  | committed
  | conflict

def commit (s : History Position Event) (next : Position) (batch : Batch Event) :
    History Position Event :=
  ⟨some next, s.events ++ (batch.first :: batch.rest)⟩

section Conditional
variable [DecidableEq Position]

/-- One atomic operation. An absent expected position requires an empty stream. -/
def appendIf (s : History Position Event) (expected : Option Position)
    (next : Position) (batch : Batch Event) : Reply × History Position Event :=
  if s.position = expected then (.committed, commit s next batch) else (.conflict, s)

theorem currentAppendsWholeBatch (s : History Position Event) (next : Position) (batch : Batch Event) :
    appendIf s s.position next batch =
      (.committed, ⟨some next, s.events ++ (batch.first :: batch.rest)⟩) := by
  unfold appendIf
  exact ite_eq_left rfl

theorem staleWritesNothing (s : History Position Event) (expected : Option Position)
    (next : Position) (batch : Batch Event) (stale : s.position ≠ expected) :
    appendIf s expected next batch = (.conflict, s) := by
  unfold appendIf
  exact ite_eq_right stale

theorem secondWriterConflicts (s : History Position Event) (next other : Position)
    (winner loser : Batch Event) (changed : some next ≠ s.position) :
    appendIf (appendIf s s.position next winner).2 s.position other loser =
      (.conflict, commit s next winner) := by
  rw [currentAppendsWholeBatch]
  exact staleWritesNothing (commit s next winner) s.position other loser changed

theorem replayAfterContention (step : State → Event → State) (initial snapshot : State)
    (s : History Position Event) (prefixEvents suffix : List Event)
    (valid : snapshot = prefixEvents.foldl step initial)
    (complete : s.events = prefixEvents ++ suffix)
    (next other : Position) (winner loser : Batch Event) (changed : some next ≠ s.position) :
    let won := (appendIf s s.position next winner).2
    let final := (appendIf won s.position other loser).2
    (suffix ++ (winner.first :: winner.rest)).foldl step snapshot = final.events.foldl step initial := by
  dsimp only
  rw [secondWriterConflicts s next other winner loser changed]
  apply snapshotReplay step initial snapshot _ prefixEvents _ valid
  change s.events ++ (winner.first :: winner.rest) = _
  rw [complete]
  clear complete valid
  induction prefixEvents with
  | nil => rfl
  | cons event _ ih => exact congrArg (List.cons event) ih

/-- A delivery of the original request, or an unrelated committed batch.
    No committed position can restore the original guard. -/
structure RecoveryStep (Position Event : Type) (guard : Option Position) where
  next : Position
  fresh : some next ≠ guard
  other : Option (Batch Event)

def Reply.addCommit : Reply → Nat → Nat
  | .conflict, n => n
  | .committed, n => n.succ

def accepted (s : History Position Event) (guard : Option Position) (batch : Batch Event) :
    List (RecoveryStep Position Event guard) → Nat
  | [] => 0
  | ⟨next, _, some b⟩ :: rest => accepted (commit s next b) guard batch rest
  | ⟨next, _, none⟩ :: rest =>
    let r := appendIf s guard next batch
    r.1.addCommit (accepted r.2 guard batch rest)

theorem noMoreCommits (s : History Position Event) (guard : Option Position) (batch : Batch Event)
    (steps : List (RecoveryStep Position Event guard)) (stale : s.position ≠ guard) :
    accepted s guard batch steps = 0 := by
  induction steps generalizing s with
  | nil => rfl
  | cons step rest ih =>
    obtain ⟨next, fresh, other⟩ := step
    cases other with
    | some b => exact ih (commit s next b) fresh
    | none =>
      change (appendIf s guard next batch).1.addCommit
        (accepted (appendIf s guard next batch).2 guard batch rest) = 0
      rw [staleWritesNothing s guard next batch stale]
      exact ih s stale

theorem immutableGuardAtMostOnce (s : History Position Event) (batch : Batch Event)
    (steps : List (RecoveryStep Position Event s.position)) :
    accepted s s.position batch steps ≤ 1 := by
  cases steps with
  | nil => exact Nat.zero_le _
  | cons step rest =>
    obtain ⟨next, fresh, other⟩ := step
    cases other with
    | some b =>
      change accepted (commit s next b) s.position batch rest ≤ 1
      rw [noMoreCommits (commit s next b) s.position batch rest fresh]
      exact Nat.zero_le _
    | none =>
      change (appendIf s s.position next batch).1.addCommit
        (accepted (appendIf s s.position next batch).2 s.position batch rest) ≤ 1
      rw [currentAppendsWholeBatch s next batch]
      change (accepted (commit s next batch) s.position batch rest).succ ≤ 1
      rw [noMoreCommits (commit s next batch) s.position batch rest fresh]
      exact Nat.le_refl _

end Conditional

private theorem dropPriorEvents (prior payload later : List Event) :
    ((prior ++ payload) ++ later).drop prior.length = payload ++ later := by
  induction prior with
  | nil => rfl
  | cons _ _ ih => exact ih

private theorem takeOriginalEvents (payload later : List Event) :
    (payload ++ later).take payload.length = payload := by
  induction payload with
  | nil => rfl
  | cons e _ ih => exact congrArg (List.cons e) ih

theorem exactBatchAfterLaterAppends (s : History Position Event) (next : Position)
    (batch : Batch Event) (later : List Event) :
    let payload := batch.first :: batch.rest
    (((commit s next batch).events ++ later).drop s.events.length).take payload.length = payload := by
  change (((s.events ++ (batch.first :: batch.rest)) ++ later).drop s.events.length).take
    (batch.first :: batch.rest).length = batch.first :: batch.rest
  rw [dropPriorEvents]
  exact takeOriginalEvents _ _

inductive Loss where
  | beforeCommit
  | afterCommit

def timeout (whereLost : Loss) (s : History Position Event) (next : Position) (batch : Batch Event) :
    Option Reply × History Position Event :=
  match whereLost with
  | .beforeCommit => (none, s)
  | .afterCommit => (none, commit s next batch)

theorem timeoutIsAmbiguous (s : History Position Event) (next : Position) (batch : Batch Event)
    (changed : some next ≠ s.position) :
    (timeout .beforeCommit s next batch).1 = (timeout .afterCommit s next batch).1 ∧
    (timeout .afterCommit s next batch).2 ≠ (timeout .beforeCommit s next batch).2 := by
  constructor
  · rfl
  · intro same
    exact changed (congrArg History.position same)

#print axioms snapshotReplay
#print axioms currentAppendsWholeBatch
#print axioms staleWritesNothing
#print axioms secondWriterConflicts
#print axioms replayAfterContention
#print axioms timeoutIsAmbiguous
#print axioms noMoreCommits
#print axioms immutableGuardAtMostOnce
#print axioms exactBatchAfterLaterAppends

end DeciderStore
