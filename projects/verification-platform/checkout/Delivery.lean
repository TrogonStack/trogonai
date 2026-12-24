-- Indices are ranks in the immutable retained stream, not JetStream sequence numbers.
-- A crash or rollback before commit is a stutter. A lost ack permits a duplicate.
def deliver (log : List (List Nat)) (v : View) : Option Nat → View
  | none => v
  | some i => (log[i]?.bind (applyDelivery v i)).getD v

-- Count the longest ordered prefix offered, independently of replay and database state.
def offered (bound k : Nat) : Option Nat → Nat
  | none => k
  | some i => if i = k ∧ i < bound then k + 1 else k

def prefixView (log : List (List Nat)) (k : Nat) (v : View) : Prop :=
  v.1 = k ∧ k ≤ log.length ∧ project (0, .New) (log.take k) = some v

theorem projectAppend (xs ys : List (List Nat)) (v : View) :
    project v (xs ++ ys) = (project v xs).bind (fun w => project w ys) := by
  induction xs generalizing v with
  | nil => rfl
  | cons x xs ih =>
    cases h : applyDelivery v v.1 x <;> simp [project, h, ih]

theorem deliverPrefix (log : List (List Nat)) (final : View)
    (valid : project (0, .New) log = some final) (k : Nat) (v : View)
    (ok : prefixView log k v) (action : Option Nat) :
    prefixView log (offered log.length k action) (deliver log v action) := by
  rcases ok with ⟨rfl, bound, applied⟩
  cases action with
  | none => exact ⟨rfl, bound, applied⟩
  | some i =>
    by_cases next : i = v.1 ∧ i < log.length
    · obtain ⟨rfl, lt⟩ := next
      rw [← List.take_append_drop (v.1 + 1) log, projectAppend] at valid
      obtain ⟨w, prefixOk, _⟩ := Option.bind_eq_some_iff.mp valid
      have commit := prefixOk
      rw [List.take_succ_eq_append_getElem lt, projectAppend, applied] at commit
      cases h : applyDelivery v v.1 log[v.1] with
      | none => simp [project, h] at commit
      | some w' =>
        simp [project, h] at commit
        subst w'
        have position : w.1 = v.1 + 1 := by
          simp [applyDelivery] at h
          cases h' : replay v.2 [log[v.1]] <;> simp [h'] at h
          subst w
          rfl
        simp only [offered, lt, and_self, ite_true, deliver, List.getElem?_eq_getElem lt,
          Option.bind_some, h, Option.getD_some]
        exact ⟨position, lt, prefixOk⟩
    · have unchanged : deliver log v (some i) = v := by
        rw [deliver]
        cases h : log[i]? with
        | none => rfl
        | some bytes =>
          obtain ⟨lt, _⟩ := List.getElem?_eq_some_iff.mp h
          have ne : i ≠ v.1 := fun eq => next ⟨eq, lt⟩
          by_cases old : i < v.1 <;> simp [applyDelivery, ne, old]
      rw [unchanged]
      simpa [offered, next] using (show prefixView log v.1 v from ⟨rfl, bound, applied⟩)

theorem deliverySchedule (log : List (List Nat)) (final : View)
    (valid : project (0, .New) log = some final) (schedule : List (Option Nat))
    (k : Nat) (v : View) (ok : prefixView log k v) :
    prefixView log (schedule.foldl (offered log.length) k) (schedule.foldl (deliver log) v) := by
  induction schedule generalizing k v with
  | nil => exact ok
  | cons a rest ih => exact ih _ _ (deliverPrefix log final valid k v ok a)

def retainedBytes (cs : List Command) := (emit .New cs).map encode

theorem checkoutPrefix (cs : List Command) (schedule : List (Option Nat)) :
    prefixView (retainedBytes cs)
      (schedule.foldl (offered (retainedBytes cs).length) 0)
      (schedule.foldl (deliver (retainedBytes cs)) (0, .New)) := by
  exact deliverySchedule _ _ (fromCommandsToDatabase cs) schedule 0 (0, .New)
    ⟨rfl, Nat.zero_le _, rfl⟩

theorem checkoutRecovery (cs : List Command) (schedule : List (Option Nat))
    (complete : schedule.foldl (offered (retainedBytes cs).length) 0 = (retainedBytes cs).length) :
    schedule.foldl (deliver (retainedBytes cs)) (0, .New) =
      ((emit .New cs).length, model .New cs) := by
  have h := (checkoutPrefix cs schedule).2.2
  rw [complete, List.take_length] at h
  exact Option.some.inj (h.symm.trans (fromCommandsToDatabase cs))

theorem orderedOffers (n bound : Nat) (le : n ≤ bound) :
    ((List.range n).map some).foldl (offered bound) 0 = n := by
  induction n with
  | zero => rfl
  | succ n ih =>
    rw [List.range_succ, List.map_append, List.foldl_append, ih (Nat.le_of_succ_le le)]
    simp [offered, show n < bound from le]
