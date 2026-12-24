/-
Hand model of a complete, newest-first project history. Length stands for the
last matching sequence. Intent represents the already authenticated request.
Each guard isolates one decision with all other admission checks satisfied.
Time and amounts are natural numbers within the implementation's ranges.
These laws do not establish Rust correspondence, broker behavior or delivery.
-/
namespace VerificationJournal

structure Decision where
  command : Nat
  intent : Nat
  receipt : Nat
  pending : List Nat
  withdrawal : Option Nat
deriving DecidableEq

abbrev History := List Decision

def find : History → Nat → Option Decision
  | [], _ => none
  | d :: rest, id => if d.command = id then some d else find rest id

def commit (h : History) (head : Nat) (d : Decision) : History :=
  if h.length = head then
    if find h d.command = none then d :: h else h
  else h

inductive Lookup where
  | fresh
  | replay (receipt : Nat)
  | conflict
deriving DecidableEq

def lookup (h : History) (command intent : Nat) : Lookup :=
  match find h command with
  | none => .fresh
  | some d => if d.intent = intent then .replay d.receipt else .conflict

def reserve (remaining cost : Nat) : Option Nat :=
  if 0 < cost ∧ cost ≤ remaining then some (remaining - cost) else none

structure Lease where
  holder : Nat
  generation : Nat
  expiresAt : Nat

abbrev Lease.live (l : Lease) (actor generation now : Nat) : Prop :=
  actor = l.holder ∧ generation = l.generation ∧ now < l.expiresAt

abbrev Lease.expire (l : Lease) (generation due now : Nat) : Prop :=
  generation = l.generation ∧ due = l.expiresAt ∧ l.expiresAt ≤ now

-- The pin is required by the accepted decision. Refusing publication may
-- still record a refusal receipt in the journal.
def eligible (pin : Nat) : History → Bool
  | [] => true
  | d :: rest => if d.withdrawal = some pin then false else eligible pin rest

theorem stale (h : History) (d : Decision) (head : Nat) (ne : h.length ≠ head) :
    commit h head d = h := by
  unfold commit
  exact ite_eq_right ne

theorem wins (h : History) (d : Decision) (fresh : find h d.command = none) :
    commit h h.length d = d :: h := by
  unfold commit
  rw [ite_eq_left rfl, ite_eq_left fresh]

theorem retry (h : History) (old next : Decision) (head : Nat)
    (known : find h next.command = some old) :
    commit h head next = h := by
  unfold commit
  have present : some old ≠ none := by intro e; cases e
  rw [known, ite_eq_right present]
  split <;> rfl

theorem competing (h : History) (first second : Decision)
    (fresh : find h first.command = none) :
    commit (commit h h.length first) h.length second = first :: h := by
  rw [wins h first fresh]
  exact stale _ _ _ (Nat.succ_ne_self _)

theorem recover (h : History) (d : Decision) (fresh : find h d.command = none) :
    find (commit h h.length d) d.command = some d := by
  rw [wins h d fresh]
  unfold find
  exact ite_eq_left rfl

theorem replayReceipt (h : History) (old : Decision) (id : Nat)
    (known : find h id = some old) :
    lookup h id old.intent = .replay old.receipt := by
  unfold lookup
  rw [known]
  exact ite_eq_left rfl

theorem conflictingIntent (h : History) (old : Decision) (id intent : Nat)
    (known : find h id = some old) (changed : old.intent ≠ intent) :
    lookup h id intent = .conflict := by
  unfold lookup
  rw [known]
  exact ite_eq_right changed

-- Keep the arithmetic proof free of the propositional extensionality axiom.
private theorem balance (remaining cost : Nat) (funded : cost ≤ remaining) :
    remaining - cost + cost = remaining := by
  induction cost generalizing remaining with
  | zero => rfl
  | succ cost ih =>
    cases remaining with
    | zero => exact False.elim (Nat.not_succ_le_zero cost funded)
    | succ remaining =>
      rw [Nat.succ_sub_succ_eq_sub, Nat.add_succ, ih remaining (Nat.le_of_succ_le_succ funded)]

theorem reservationBalance (remaining cost after : Nat)
    (granted : reserve remaining cost = some after) : after + cost = remaining := by
  unfold reserve at granted
  split at granted
  · rename_i funded
    rw [← Option.some.inj granted]
    exact balance remaining cost funded.2
  · cases granted

theorem overspendRefused (remaining first second after : Nat)
    (granted : reserve remaining first = some after)
    (over : remaining < first + second) : reserve after second = none := by
  rw [← reservationBalance remaining first after granted, Nat.add_comm first second] at over
  exact ite_eq_right (fun allowed => Nat.not_le_of_gt (Nat.lt_of_add_lt_add_right over) allowed.2)

theorem deadlineExcludesSubmission (l : Lease) (actor generation now : Nat)
    (due : l.expiresAt ≤ now) : ¬ l.live actor generation now :=
  fun valid => Nat.not_lt_of_ge due valid.2.2

theorem renewedIgnoresTimer (l : Lease) (untilTime now : Nat)
    (extension : l.expiresAt < untilTime) :
    ¬ ({ l with expiresAt := untilTime } : Lease).expire l.generation l.expiresAt now :=
  fun expired => Nat.ne_of_lt extension expired.2.1

theorem replacementFencesLease (old next : Lease) (actor now : Nat)
    (newer : old.generation < next.generation) :
    ¬ next.live actor old.generation now ∧ ¬ next.expire old.generation old.expiresAt now :=
  ⟨fun valid => Nat.ne_of_lt newer valid.2.1,
   fun expired => Nat.ne_of_lt newer expired.1⟩

theorem withdrawnBlocksPublication (pin : Nat) (d : Decision) (before later : History)
    (withdrawn : d.withdrawal = some pin) :
    eligible pin (later ++ d :: before) = false := by
  induction later with
  | nil => exact ite_eq_left withdrawn
  | cons first rest ih =>
    rw [List.cons_append, eligible]
    split
    · rfl
    · exact ih

example : let a := Decision.mk 1 10 2 [3] none
          let b := Decision.mk 2 11 4 [] (some 7)
          commit [a] 1 b ≠ [a] ∧ eligible 8 [b, a] = true := by decide

example : reserve 60 40 = some 20 ∧ reserve 20 20 = some 0 := by decide

example : let l := Lease.mk 3 1 15
          l.live 3 1 14 ∧ l.expire 1 15 15 := by decide

#print axioms stale
#print axioms retry
#print axioms competing
#print axioms recover
#print axioms replayReceipt
#print axioms conflictingIntent
#print axioms reservationBalance
#print axioms overspendRefused
#print axioms deadlineExcludesSubmission
#print axioms renewedIgnoresTimer
#print axioms replacementFencesLease
#print axioms withdrawnBlocksPublication

end VerificationJournal
