-- The driver prefixes the extracted functions and the independently authored model.
theorem decisionRefines (s : Stage) (c : Command) : decideRust s c = decideAtlas s c := by
  cases s <;> cases c <;> rfl

theorem evolutionRefines (s : Stage) (e : Event) : evolveRust s e = evolveAtlas s e := by
  cases s <;> cases e <;> rfl

theorem wireRoundTrip (e : Event) : decode (encode e) = some e := by
  cases e <;> rfl

theorem canonicalWire (xs : List Nat) (e : Event) (h : decode xs = some e) : xs = encode e := by
  unfold decode at h
  split at h <;> cases h <;> rfl

theorem validEmission (s : Stage) (c : Command) (e : Event)
    (h : decideRust s c = some e) : ∃ t, evolveRust s e = some t := by
  cases s <;> cases c <;> simp [decideRust] at h <;> subst e <;> simp [evolveRust]

theorem captureRequiresAuthorization (s : Stage) (c : Command) :
    decideRust s c = some .Captured ↔ s = .Authorized ∧ c = .Capture := by
  cases s <;> cases c <;> simp [decideRust]

theorem lateAuthorization :
    evolveRust .Pending .TimedOut = some .Uncertain ∧
    decideRust .Uncertain .Request = none ∧ decideRust .Uncertain .Capture = none ∧
    decideRust .Uncertain .Authorize = some .Authorized := by decide

def advance (s : Stage) (e : Event) := (evolveRust s e).getD s

def emit (s : Stage) : List Command → List Event
  | [] => []
  | c :: cs => match decideRust s c with
    | none => emit s cs
    | some e => e :: emit (advance s e) cs

def model (s : Stage) : List Command → Stage
  | [] => s
  | c :: cs =>
    match decideAtlas s c with
    | none => model s cs
    | some e => model ((evolveAtlas s e).getD s) cs

def replay (s : Stage) : List (List Nat) → Option Stage
  | [] => some s
  | x :: xs => do
    let e ← decode x
    let t ← evolveRust s e
    replay t xs

theorem composedReplay (cs : List Command) (s : Stage) :
    replay s ((emit s cs).map encode) = some (model s cs) := by
  induction cs generalizing s with
  | nil => rfl
  | cons c cs ih =>
    rw [emit, model, ← decisionRefines]
    cases h : decideRust s c with
    | none => exact ih s
    | some e =>
      obtain ⟨t, ht⟩ := validEmission s c e h
      simp [advance, ← evolutionRefines, ht, replay, wireRoundTrip, ih]

theorem terminal (cs : List Command) :
    emit .Captured cs = [] ∧ emit .Declined cs = [] := by
  induction cs with
  | nil => exact ⟨rfl, rfl⟩
  | cons c cs ih => cases c <;> simp [emit, decideRust, ih]

theorem atMostOneCapture (cs : List Command) (s : Stage) :
    (emit s cs).count .Captured ≤ 1 := by
  induction cs generalizing s with
  | nil => simp [emit]
  | cons c cs ih =>
    rw [emit]
    cases h : decideRust s c with
    | none => exact ih s
    | some e =>
      cases e
      case Captured =>
        have hs := ((captureRequiresAuthorization s c).mp h).1
        subst s
        simp [advance, evolveRust, terminal]
      all_goals simp [ih]

-- The retained store must apply this compare-and-append atomically.
def append (seen : Nat) (log : List (List Nat)) (e : Event) : Option (List (List Nat)) :=
  if log.length = seen then some (log ++ [encode e]) else none

theorem staleWriter (log newer : List (List Nat)) (seen : Nat) (a b : Event)
    (ok : append seen log a = some newer) : append seen newer b = none := by
  simp only [append] at *
  split at ok
  · cases ok
    simp_all
  · contradiction

-- Each durable transaction compares the input index with its checkpoint.
abbrev View := Nat × Stage
def applyDelivery (v : View) (i : Nat) (bytes : List Nat) : Option View :=
  if i < v.1 then some v
  else if i = v.1 then (replay v.2 [bytes]).map (fun s => (i+1, s))
  else none

theorem redelivery (v w : View) (i : Nat) (bytes : List Nat)
    (ok : applyDelivery v i bytes = some w) : applyDelivery w i bytes = some w := by
  unfold applyDelivery at *
  split at ok
  · cases ok
    simp_all
  · split at ok
    · cases h : replay v.2 [bytes] <;> simp [h] at ok
      subst w
      simp
    · contradiction

theorem rejectGap (v : View) (i : Nat) (bytes : List Nat) (gap : v.1 < i) :
    applyDelivery v i bytes = none := by
  simp [applyDelivery, Nat.not_lt.mpr (Nat.le_of_lt gap), Nat.ne_of_gt gap]

def project (v : View) : List (List Nat) → Option View
  | [] => some v
  | x :: xs => do
    let w ← applyDelivery v v.1 x
    project w xs

theorem projectionReplay (xs : List (List Nat)) (i : Nat) (s : Stage) :
    project (i,s) xs = (replay s xs).map (fun t => (i + xs.length, t)) := by
  induction xs generalizing i s with
  | nil => simp [project, replay]
  | cons x xs ih =>
    cases hd : decode x with
    | none => simp [project, applyDelivery, replay, hd]
    | some e =>
      cases he : evolveRust s e <;>
        simp [project, applyDelivery, replay, hd, he, ih, Nat.add_comm, Nat.add_left_comm]

theorem fromCommandsToDatabase (cs : List Command) :
    project (0,.New) ((emit .New cs).map encode) =
      some ((emit .New cs).length, model .New cs) := by
  simp [projectionReplay, composedReplay]

theorem recoveredTrace : delivered = emit .New [.Request,.Timeout,.Authorize,.Capture] ∧
    project (0,.New) (delivered.map encode) = some (4,.Captured) := by decide

-- A fair timer eventually delivers Timeout. No provider response is assumed.
theorem silentProvider (cs : List Command)
    (silent : ∀ c ∈ cs, c ≠ .Authorize ∧ c ≠ .Decline) :
    emit .Uncertain cs = [] ∧ emit .Pending cs = (if .Timeout ∈ cs then [.TimedOut] else []) := by
  induction cs with
  | nil => simp [emit]
  | cons c cs ih =>
    simp only [List.forall_mem_cons] at silent
    have rest := ih silent.2
    cases c <;> simp_all [emit, decideRust, advance, evolveRust]

theorem timeoutIsNotSuccess (cs : List Command)
    (silent : ∀ c ∈ cs, c ≠ .Authorize ∧ c ≠ .Decline) (timer : .Timeout ∈ cs) :
    project (0, .New) ((emit .New (.Request :: cs)).map encode) = some (2, .Uncertain) := by
  have h : emit .New (.Request :: cs) = [.Requested, .TimedOut] := by
    simp [emit, decideRust, advance, evolveRust, (silentProvider cs silent).2, timer]
  rw [h]
  rfl

theorem noSecondRequest (cs : List Command) (s : Stage) (started : s ≠ .New) :
    .Requested ∉ emit s cs := by
  induction cs generalizing s with
  | nil => simp [emit]
  | cons c cs ih =>
    cases s <;> cases c <;> simp_all [emit, decideRust, advance, evolveRust]

theorem atMostOneRequest (cs : List Command) :
    (emit .New cs).count .Requested ≤ 1 := by
  induction cs with
  | nil => simp [emit]
  | cons c cs ih =>
    have absent := noSecondRequest cs .Pending (by decide)
    have zero := List.count_eq_zero_of_not_mem absent
    cases c <;> simp [emit, decideRust, advance, evolveRust, zero, ih]

theorem duplicateCallback (s : Stage) (c : Command) (e : Event)
    (sent : decideRust s c = some e) : decideRust (advance s e) c = none := by
  cases s <;> cases c <;> simp [decideRust] at sent <;> subst e <;> rfl
