import Init

set_option autoImplicit false

namespace Clock

def saturate (n : Int) : Int := max (-9223372036854775808) (min 9223372036854775807 n)

def estimate (stamp age : Int) : Int :=
  saturate (stamp + max 0 (age - 1))

structure Probe where
  sent : Int
  received : Int
  stamp : Int
  deriving DecidableEq

def precise (p : Probe) : Prop :=
  let rtt := saturate (p.received - p.sent)
  0 ≤ rtt ∧ rtt ≤ 1000

instance (p : Probe) : Decidable (precise p) := by unfold precise; infer_instance

def reading (sample : Option Probe) (now : Int) : Option Int := do
  let p ← sample
  let age := saturate (now - p.received)
  if precise p ∧ 0 ≤ age ∧ age ≤ 65000 then some (estimate p.stamp age) else none

theorem limits (p : Probe) (now result : Int) :
    reading (some p) now = some result ↔
      0 ≤ p.received - p.sent ∧ p.received - p.sent ≤ 1000 ∧
      0 ≤ now - p.received ∧ now - p.received ≤ 65000 ∧
      result = estimate p.stamp (now - p.received) := by
  simp [reading]
  have valid : (precise p ∧ 0 ≤ saturate (now - p.received) ∧
      saturate (now - p.received) ≤ 65000) ↔
      p.sent ≤ p.received ∧ p.received - p.sent ≤ 1000 ∧
      p.received ≤ now ∧ now - p.received ≤ 65000 := by
    unfold precise saturate
    omega
  rw [valid]
  by_cases age : p.received ≤ now ∧ now - p.received ≤ 65000
  · have same : saturate (now - p.received) = now - p.received := by
      unfold saturate
      omega
    rw [same]
    omega
  · omega

-- Broker and local instants below are in nanoseconds, with unrelated epochs.
theorem lowerBound (stamp brokerReceipt brokerNow localReceipt localNow : Int)
    (epoch : 0 ≤ stamp) (causal : stamp ≤ brokerReceipt)
    (forward : localReceipt ≤ localNow)
    (rate : localNow - localReceipt ≤ brokerNow - brokerReceipt) :
    estimate (stamp / 1000000) (localNow / 1000000 - localReceipt / 1000000)
      ≤ brokerNow / 1000000 := by
  unfold estimate saturate
  omega

theorem safeReading (stamp brokerReceipt brokerNow localReceipt localNow sent result : Int)
    (epoch : 0 ≤ stamp) (causal : stamp ≤ brokerReceipt)
    (forward : localReceipt ≤ localNow)
    (rate : localNow - localReceipt ≤ brokerNow - brokerReceipt)
    (ok : reading (some ⟨sent, localReceipt / 1000000, stamp / 1000000⟩)
      (localNow / 1000000) = some result) :
    result ≤ brokerNow / 1000000 := by
  rw [((limits _ _ _).mp ok).2.2.2.2]
  exact lowerBound stamp brokerReceipt brokerNow localReceipt localNow epoch causal forward rate

theorem roundingExample :
    let age : Int := 1000000 / 1000000 - 999999 / 1000000
    (10000000 : Int) / 1000000 + age > 10000001 / 1000000 ∧
    estimate (10000000 / 1000000) age = 10000001 / 1000000 := by decide

theorem overflow (stamp age : Int) (high : 9223372036854775807 ≤ stamp + (age - 1)) :
    estimate stamp age = 9223372036854775807 := by
  unfold estimate saturate
  omega

def record (old : Option Probe) (p : Probe) : Option Probe :=
  if precise p then some p else
    match old with
    | some prior => if precise prior then old else some p
    | none => some p

theorem uncertain (p prior : Probe) (bad : ¬ precise p) (good : precise prior) :
    record (some prior) p = some prior ∧ reading (record none p) p.received = none := by
  simp [record, bad, good, reading]

-- Earlier invalidation is observable even if installation is rejected.
def install (old : Option Probe) (p : Probe) (before after : Option Nat)
    (started current : Nat) : Option Probe :=
  let invalid := before ≠ after ∨ after = none
  let previous := if invalid ∨ started ≠ current then none else old
  if started = current ∧ ¬ invalid then record previous p else previous

theorem suspended (old : Option Probe) (p : Probe) (a w w' : Nat)
    (changed : w ≠ w') :
    install old p (some a) (some a) w w' = none := by
  simp [install, changed]

theorem authorityLost (old : Option Probe) (p : Probe) (a b : Option Nat)
    (w : Nat) (invalid : a ≠ b ∨ b = none) :
    install old p a b w w = none := by
  simp [install, invalid]

theorem stable (old : Option Probe) (p : Probe) (a w : Nat) (ok : precise p) :
    install old p (some a) (some a) w w = some p := by
  simp [install, record, ok]

def due (deadline : Int) (time : Option Int) : Option Bool :=
  time.map fun now => decide (deadline ≤ now)

theorem boundary (deadline now : Int) :
    due deadline (some now) = some true ↔ deadline ≤ now := by
  simp [due]

def dispatch (deadline first : Int) (conflict : Bool) (reloaded : Option Int) : Option Bool :=
  due deadline (if conflict then reloaded else some first)

theorem resample (deadline first : Int) (reloaded : Option Int) :
    dispatch deadline first true reloaded = due deadline reloaded := by
  rfl

theorem conflictAtDeadline (deadline : Int) :
    dispatch deadline (deadline - 1) false none = some false ∧
    dispatch deadline (deadline - 1) true (some deadline) = some true ∧
    dispatch deadline (deadline - 1) true none = none := by
  simp [dispatch, due]
  omega

end Clock
