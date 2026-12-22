namespace VerificationJournal

structure Decision where
  command : Nat
  receipt : Nat
  pending : List Nat
deriving DecidableEq

abbrev History := List Decision

def find : History → Nat → Option Decision
  | [], _ => none
  | d :: rest, id => if d.command = id then some d else find rest id

def commit (h : History) (head : Nat) (d : Decision) : History :=
  if h.length = head then
    if find h d.command = none then d :: h else h
  else h

theorem stale (h : History) (d : Decision) (head : Nat) (ne : h.length ≠ head) :
    commit h head d = h := by
  unfold commit
  exact ite_eq_right ne

theorem wins (h : History) (d : Decision) (fresh : find h d.command = none) :
    commit h h.length d = d :: h := by
  unfold commit
  rw [ite_eq_left rfl, ite_eq_left fresh]

theorem retry (h : History) (old next : Decision) (head : Nat)
    (same : old.command = next.command) :
    commit (old :: h) head next = old :: h := by
  have found : find (old :: h) next.command = some old := by
    unfold find
    exact ite_eq_left same
  unfold commit
  have present : some old ≠ none := by intro e; cases e
  rw [found, ite_eq_right present]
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

example : let a := Decision.mk 1 2 [3]
          let b := Decision.mk 2 4 []
          commit [a] 1 b ≠ [a] := by decide

#print axioms stale
#print axioms retry
#print axioms competing
#print axioms recover

end VerificationJournal
