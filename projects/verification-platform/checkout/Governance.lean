-- Authenticated facts and time are inputs from the operator, never supplied by a model.
inductive Finding where
  | missing | tested | proved | violation
  deriving DecidableEq

structure Review where
  revision : Nat
  scope : Nat
  validUntil : Nat
  signer : Nat
  reviewer : Nat
  signedByRole : Bool
  reviewed : Bool
  rationale : String

def Review.current (r : Review) (revision scope now : Nat) : Bool :=
  r.revision == revision && r.scope == scope && now < r.validUntil &&
  r.signedByRole && r.reviewed && r.signer != r.reviewer && r.rationale != ""

structure Obligation where
  scope : Nat
  finding : Finding
  assumptions : List (Option Review)
  exception : Option Review

def ready (revision now : Nat) (o : Obligation) : Bool :=
  o.assumptions.all (fun answer => answer.any (fun r => r.current revision o.scope now)) &&
  (o.finding == .proved || (o.finding == .missing &&
    o.exception.any (fun r => r.current revision o.scope now)))

def closed (revision now : Nat) (required : List Nat) (rows : List Obligation) : Bool :=
  !required.isEmpty && rows.map Obligation.scope == required && rows.all (ready revision now)

theorem noOmission (rev now : Nat) (required : List Nat) (rows : List Obligation)
    (h : closed rev now required rows = true) :
    required ≠ [] ∧ rows.map Obligation.scope = required := by
  simp [closed] at h
  exact h.1

theorem everyPremise (rev now : Nat) (required : List Nat) (rows : List Obligation)
    (h : closed rev now required rows = true) (o : Obligation) (member : o ∈ rows) :
    ready rev now o = true := by
  simp [closed] at h
  exact h.2 o member

theorem noSilentException (rev now : Nat) (o : Obligation) (ok : ready rev now o = true)
    (absent : o.finding ≠ .proved) :
    o.finding = .missing ∧ ∃ r, o.exception = some r ∧ r.current rev o.scope now = true := by
  cases he : o.exception <;> simp [ready, absent, he] at ok ⊢
  exact ok.2

theorem violationBlocks (rev now : Nat) (o : Obligation) (bad : o.finding = .violation) :
    ready rev now o = false := by simp [ready, bad]

theorem unknownBlocks (rev now : Nat) (o : Obligation) (unknown : none ∈ o.assumptions) :
    ready rev now o = false := by
  have h : o.assumptions.all (fun a => a.any (fun r => r.current rev o.scope now)) = false := by
    apply Bool.eq_false_iff.mpr
    intro all
    have impossible := List.all_eq_true.mp all none unknown
    contradiction
  simp [ready, h]

theorem expiredReview (rev scope now : Nat) (r : Review) (h : r.validUntil ≤ now) :
    r.current rev scope now = false := by simp [Review.current, Nat.not_lt.mpr h]

theorem independentReview (rev scope now : Nat) (r : Review)
    (h : r.current rev scope now = true) :
    r.signer ≠ r.reviewer ∧ r.scope = scope ∧ r.revision = rev ∧ now < r.validUntil := by
  simp [Review.current] at h
  grind

theorem reachableClosure (rev now : Nat) :
    closed rev now [1] [⟨1, .proved, [], none⟩] = true := by rfl
