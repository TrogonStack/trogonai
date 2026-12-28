import Init

set_option autoImplicit false

namespace Lease

inductive Task where
  | pending (version : Nat)
  | acquired (version owner : Nat) (deadline : Int)
  | fulfilled (version : Nat)
  deriving DecidableEq

open Lease.Task

def wake (t : Task) (v : Nat) (armed now : Int) : Task :=
  match t with
  | acquired current _ deadline =>
    if current = v ∧ deadline = armed ∧ armed ≤ now then pending current else t
  | _ => t

def fulfill (t : Task) (v : Nat) (now root : Int) : Task :=
  match t with
  | acquired current _ _ => if current = v ∧ now < root then fulfilled current else t
  | _ => t

def acquire (t : Task) (v owner : Nat) (deadline : Int) : Task :=
  match t with
  | pending current => if current = v then acquired (current + 1) owner deadline else t
  | _ => t

def afterEviction (floor removed : Nat) : Nat :=
  max floor (removed + 1)

theorem reusedId (floor removed stale owner : Nat) (deadline now root : Int)
    (prior : stale ≤ removed) :
    let fresh := afterEviction floor removed
    acquire (pending fresh) stale owner deadline = pending fresh ∧
    fulfill (acquire (pending fresh) fresh owner deadline) stale now root =
      acquired (fresh + 1) owner deadline := by
  have offer : afterEviction floor removed ≠ stale := by unfold afterEviction; omega
  have lease : afterEviction floor removed + 1 ≠ stale := by unfold afterEviction; omega
  simp [acquire, fulfill, offer, lease]

theorem early (v owner : Nat) (deadline now : Int) (before : now < deadline) :
    wake (acquired v owner deadline) v deadline now = acquired v owner deadline := by
  simp [wake, Int.not_le.mpr before]

theorem obsolete (v owner delivered : Nat) (deadline armed now : Int)
    (stale : v ≠ delivered ∨ deadline ≠ armed) :
    wake (acquired v owner deadline) delivered armed now = acquired v owner deadline := by
  rcases stale with h | h <;> simp [wake, h]

theorem fulfillFirst (v owner : Nat) (deadline now root : Int)
    (live : now < root) :
    fulfill (acquired v owner deadline) v now root = fulfilled v ∧
    wake (fulfill (acquired v owner deadline) v now root) v deadline now = fulfilled v := by
  simp [wake, fulfill, live]

theorem wakeFirst (v owner : Nat) (deadline now later root : Int)
    (due : deadline ≤ now) :
    wake (acquired v owner deadline) v deadline now = pending v ∧
    fulfill (wake (acquired v owner deadline) v deadline now) v later root = pending v := by
  simp [wake, fulfill, due]

theorem takeover (v old next : Nat) (deadline now fresh : Int) (due : deadline ≤ now) :
    acquire (wake (acquired v old deadline) v deadline now) v next fresh =
      acquired (v + 1) next fresh := by
  simp [wake, acquire, due]

theorem staleVersion (v owner submitted : Nat) (deadline now root : Int)
    (stale : v ≠ submitted) :
    fulfill (acquired v owner deadline) submitted now root = acquired v owner deadline := by
  simp [fulfill, stale]

theorem staleOwner (v old next : Nat) (deadline now fresh later root : Int)
    (due : deadline ≤ now) :
    fulfill (acquire (wake (acquired v old deadline) v deadline now) v next fresh)
      v later root = acquired (v + 1) next fresh := by
  rw [takeover v old next deadline now fresh due]
  exact staleVersion _ _ _ _ _ _ (by omega)

theorem expiredRoot (v owner : Nat) (deadline now : Int) :
    fulfill (acquired v owner deadline) v now now = acquired v owner deadline := by
  simp [fulfill]

-- A pending offer goes to whichever owner asks first. Until that lease ends,
-- the same offer is worthless to everyone else.
theorem offerTaken (v holder target : Nat) (deadline later : Int) :
    acquire (acquire (pending v) v holder deadline) v target later =
      acquired (v + 1) holder deadline := by
  simp [acquire]

theorem heldUntilExpiry (v holder target : Nat) (deadline now later : Int)
    (before : now < deadline) :
    acquire (wake (acquire (pending v) v holder deadline) (v + 1) deadline now) v target later =
      acquired (v + 1) holder deadline := by
  simp [acquire, wake, Int.not_le.mpr before]

end Lease
