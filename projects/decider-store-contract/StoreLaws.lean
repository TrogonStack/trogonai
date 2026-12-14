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

end Conditional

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

end DeciderStore
