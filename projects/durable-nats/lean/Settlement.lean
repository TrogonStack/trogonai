import Init

set_option autoImplicit false

namespace Settlement

structure Outcome where
  state : String
  value : String
  settledAt : Option Int
  deriving DecidableEq

inductive Record where
  | pending (seq : Option Nat)
  | terminal (result : Outcome) (seq : Option Nat)
  deriving DecidableEq

structure Origin where
  last : Nat
  lookup : Nat → Record

def ceiling : Nat := 18446744073709551615

def write (s : Origin) (id : Nat) (result : Outcome) (last seq : Nat) : Origin :=
  ⟨last, fun k => if k = id then .terminal result (some seq) else s.lookup k⟩

def settle (s : Origin) (id : Nat) (result : Outcome) : Option Origin :=
  match s.lookup id with
  | .terminal _ _ => some s
  | .pending (some seq) => some (write s id result s.last seq)
  | .pending none =>
    if s.last < ceiling then some (write s id result (s.last + 1) (s.last + 1))
    else none

inductive History : Origin → Origin → Prop where
  | refl (s : Origin) : History s s
  | step {a b c : Origin} {id : Nat} {r : Outcome} :
      History a b → settle b id r = some c → History a c

theorem retained {a b : Origin} {key : Nat} {old : Outcome} {seq : Option Nat}
    (prior : a.lookup key = .terminal old seq) (events : History a b) :
    b.lookup key = .terminal old seq := by
  induction events with
  | refl => exact prior
  | @step s t id r _ commit ih =>
    by_cases same : key = id
    · subst id
      simp [settle, ih] at commit
      subst t
      exact ih
    · unfold settle at commit
      split at commit <;> try split at commit
      all_goals simp at commit
      all_goals subst t; simp [write, same, ih]

theorem legacy (s : Origin) (key : Nat) (old new : Outcome)
    (prior : s.lookup key = .terminal old none) :
    settle s key new = some s := by
  simp [settle, prior]

theorem prenumbered (s : Origin) (key n : Nat) (r : Outcome)
    (prior : s.lookup key = .pending (some n)) :
    settle s key r = some (write s key r s.last n) := by
  simp [settle, prior]

theorem exhausted (s : Origin) (key : Nat) (r : Outcome)
    (pending : s.lookup key = .pending none) (full : s.last = ceiling) :
    settle s key r = none := by
  simp [settle, pending, full]

theorem monotone {a b : Origin} (events : History a b) : a.last ≤ b.last := by
  induction events with
  | refl => exact Nat.le_refl _
  | @step _ t _ _ _ commit ih =>
    unfold settle at commit
    split at commit <;> try split at commit
    all_goals simp at commit
    all_goals subst t; try simp [write]
    all_goals omega

theorem numbered (s : Origin) (key : Nat) (r : Outcome)
    (pending : s.lookup key = .pending none) (space : s.last < ceiling) :
    ∃ t, settle s key r = some t ∧ t.last = s.last + 1 ∧
      t.lookup key = .terminal r (some (s.last + 1)) := by
  simp [settle, pending, space, write]

theorem increasing {a b c d : Origin} {i j : Nat} {x y : Outcome}
    (p : a.lookup i = .pending none) (q : c.lookup j = .pending none)
    (first : settle a i x = some b) (events : History b c)
    (later : settle c j y = some d) :
    d.lookup i = .terminal x (some b.last) ∧
    d.lookup j = .terminal y (some d.last) ∧ b.last < d.last := by
  have inc := monotone events
  have proof : b.lookup i = .terminal x (some b.last) := by
    simp [settle, p] at first
    obtain ⟨_, rfl⟩ := first
    simp [write]
  refine ⟨retained proof (.step events later), ?_⟩
  simp [settle, q] at later
  obtain ⟨_, rfl⟩ := later
  simp [write]
  omega

-- IDs are ranks in Rust string order. Both entries are already due.
structure Due where
  deadline : Int
  id : Nat
  timer : Bool

def expire (d : Due) : Outcome :=
  ⟨if d.timer then "resolved" else "rejected_timedout", "", some d.deadline⟩

def expirePair (s : Origin) (x y : Due) : Option Origin := do
  let (a, b) := if x.deadline < y.deadline ∨ (x.deadline = y.deadline ∧ x.id < y.id)
    then (x, y) else (y, x)
  let t ← settle s a.id (expire a)
  settle t b.id (expire b)

theorem earlier (s : Origin) (x y : Due) (order : x.deadline < y.deadline) :
    expirePair s y x = (settle s x.id (expire x)).bind
      (fun t => settle t y.id (expire y)) := by
  have rev : ¬ y.deadline < x.deadline := by omega
  have diff : y.deadline ≠ x.deadline := by omega
  simp [expirePair, rev, diff]

theorem tieOrder (s : Origin) (x y : Due) (same : x.deadline = y.deadline)
    (order : x.id < y.id) : expirePair s x y = expirePair s y x := by
  have rev : ¬ y.id < x.id := by omega
  simp [expirePair, same, order, rev]

theorem ties (s : Origin) (x y : Due) (same : x.deadline = y.deadline)
    (order : x.id < y.id) (p : s.lookup x.id = .pending none)
    (q : s.lookup y.id = .pending none) (space : s.last + 1 < ceiling) :
    ∃ t, expirePair s y x = some t ∧ t.last = s.last + 2 ∧
      t.lookup x.id = .terminal (expire x) (some (s.last + 1)) ∧
      t.lookup y.id = .terminal (expire y) (some (s.last + 2)) := by
  have room : s.last < ceiling := by omega
  have rev : ¬ y.id < x.id := by omega
  have different := Nat.ne_of_lt order
  simp [expirePair, same, rev, settle, p, room, write, different, Ne.symm different, q, space]

end Settlement
