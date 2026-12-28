import Init

set_option autoImplicit false

namespace Conflict

inductive Reply where
  | stored (revision : Nat)
  | refused (code : Nat)
  deriving DecidableEq

inductive Save where
  | saved (revision : Nat)
  | conflict
  | failed
  deriving DecidableEq

inductive Outcome where
  | committed (revision : Nat)
  | exhausted
  | aborted
  deriving DecidableEq

def stale (code : Nat) : Bool := code == 10071 || code == 10164

def save : Reply → Save
  | .stored revision => .saved revision
  | .refused code => if stale code then .conflict else .failed

-- `budget` counts attempts. Each attempt reloads and consumes one reply.
def attempts : Nat → List Reply → Outcome
  | 0, _ => .exhausted
  | _, [] => .exhausted
  | budget + 1, reply :: rest =>
    match save reply with
    | .saved revision => .committed revision
    | .conflict => attempts budget rest
    | .failed => .aborted

theorem recognized (code : Nat) :
    save (.refused code) = .conflict ↔ code = 10071 ∨ code = 10164 := by
  by_cases committed : code = 10071 <;> simp [save, stale, committed]

theorem unrelated (code : Nat) (other : ¬(code = 10071 ∨ code = 10164)) :
    save (.refused code) = .failed := by
  simpa [save, stale] using other

theorem retried (codes : List Nat) (budget revision : Nat) (rest : List Reply)
    (known : ∀ code ∈ codes, code = 10071 ∨ code = 10164)
    (room : codes.length < budget) :
    attempts budget (codes.map .refused ++ .stored revision :: rest) = .committed revision := by
  induction codes generalizing budget with
  | nil =>
    cases budget with
    | zero => simp at room
    | succ n => simp [attempts, save]
  | cons code tail step =>
    cases budget with
    | zero => simp at room
    | succ n =>
      have first := (recognized code).mpr (known code (by simp))
      simp only [List.map_cons, List.cons_append, attempts, first]
      exact step n (fun c member => known c (by simp [member])) (by simpa using room)

theorem bounded (codes : List Nat) (rest : List Reply)
    (known : ∀ code ∈ codes, code = 10071 ∨ code = 10164) :
    attempts codes.length (codes.map .refused ++ rest) = .exhausted := by
  induction codes with
  | nil => simp [attempts]
  | cons code tail step =>
    have first := (recognized code).mpr (known code (by simp))
    simp only [List.map_cons, List.cons_append, List.length_cons, attempts, first]
    exact step (fun c member => known c (by simp [member]))

end Conflict
