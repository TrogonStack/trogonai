import Std

namespace DeciderJournal

/- Specification laws, not a refinement of Rust or a proof of JetStream.
   Requests include the immutable guard and complete serialized envelopes.
   Atomic create/CAS, durable retained records, complete immutable histories,
   nonempty atomic append and positions that never return to the guard are
   assumptions. Crashes erase local state only. No deletion/TTL is modeled. -/
structure Request where
  guard : Nat
  envelopes : List Nat
  deriving DecidableEq

structure Entry where
  request : Request
  terminal : Option Nat
  deriving DecidableEq

abbrev Journal := Option Entry

def original (journal : Journal) : Option Request := journal.map Entry.request

def prepare (journal : Journal) (candidate : Request) : Journal :=
  match journal with
  | none => some ⟨candidate, none⟩
  | some entry => some entry

def exact (request : Request) (history : List Nat) : Prop :=
  request.envelopes ≠ [] ∧
  request.guard + request.envelopes.length ≤ history.length ∧
  (history.drop request.guard).take request.envelopes.length = request.envelopes

instance (request : Request) (history : List Nat) : Decidable (exact request history) :=
  inferInstanceAs (Decidable (_ ∧ _ ∧ _))

def settle (journal : Journal) (history : List Nat) : Journal :=
  journal.map fun entry =>
    if entry.terminal = none ∧ exact entry.request history then
      ⟨entry.request, some (entry.request.guard + entry.request.envelopes.length)⟩
    else entry

def prepareSend (journal : Journal) : Option Request := original journal

def acknowledge (journal : Journal) (history : List Nat) : Option Nat :=
  match journal with
  | none => none
  | some entry =>
    match entry.terminal with
    | none => none
    | some position =>
      if exact entry.request history ∧
          position = entry.request.guard + entry.request.envelopes.length then
        some position
      else none

inductive Operation where
  | prepare (candidate : Request)
  | settle (history : List Nat)
  | crash

def perform (journal : Journal) : Operation → Journal
  | .prepare candidate => prepare journal candidate
  | .settle history => settle journal history
  | .crash => journal

def run (journal : Journal) : List Operation → Journal
  | [] => journal
  | operation :: rest => run (perform journal operation) rest

theorem firstPreparationWins (candidate loser : Request) :
    prepare (prepare none candidate) loser = some ⟨candidate, none⟩ := by
  rfl

theorem preparedRequestCannotChange (entry : Entry) (candidate : Request) :
    prepare (some entry) candidate = some entry := by
  rfl

theorem unpreparedCannotSend : prepareSend none = none := by rfl

theorem sendUsesCanonicalRequest (entry : Entry) :
    prepareSend (some entry) = some entry.request := by rfl

theorem confirmationPreservesRequest (journal : Journal) (history : List Nat) :
    original (settle journal history) = original journal := by
  cases journal with
  | none => rfl
  | some entry =>
    change some ((if entry.terminal = none ∧ exact entry.request history then
      (⟨entry.request, some (entry.request.guard + entry.request.envelopes.length)⟩ : Entry)
      else entry).request) = some entry.request
    split <;> rfl

theorem operationPreservesOriginal (journal : Journal) (operation : Operation)
    (request : Request) (prepared : original journal = some request) :
    original (perform journal operation) = some request := by
  cases operation with
  | prepare candidate =>
    cases journal with
    | none => contradiction
    | some entry => exact prepared
  | settle history => exact (confirmationPreservesRequest journal history).trans prepared
  | crash => exact prepared

theorem restartResumesOriginal (journal : Journal) (operations : List Operation)
    (request : Request) (prepared : original journal = some request) :
    original (run journal operations) = some request := by
  induction operations generalizing journal with
  | nil => exact prepared
  | cons operation rest ih =>
    exact ih (perform journal operation) (operationPreservesOriginal journal operation request prepared)

theorem restartPreservesGuard (entry : Entry) (operations : List Operation) :
    (original (run (some entry) operations)).map Request.guard = some entry.request.guard := by
  rw [restartResumesOriginal (some entry) operations entry.request rfl]
  rfl

theorem settlementRequiresExactHistory (entry : Entry) (history : List Nat)
    (pending : entry.terminal = none) :
    ∀ confirmed, settle (some entry) history = some confirmed →
      confirmed.terminal ≠ none → exact confirmed.request history := by
  intro confirmed result terminal
  change some (if entry.terminal = none ∧ exact entry.request history then
    ⟨entry.request, some (entry.request.guard + entry.request.envelopes.length)⟩
    else entry) = some confirmed at result
  have result := Option.some.inj result
  split at result
  · rename_i h
    cases result
    exact h.2
  · cases result
    exact False.elim (terminal pending)

theorem settledReceiptNeverChanges (entry : Entry) (history : List Nat)
    (confirmed : entry.terminal ≠ none) :
    settle (some entry) history = some entry := by
  have cannot : ¬(entry.terminal = none ∧ exact entry.request history) :=
    fun h => confirmed h.1
  change some (if entry.terminal = none ∧ exact entry.request history then
    ⟨entry.request, some (entry.request.guard + entry.request.envelopes.length)⟩
    else entry) = some entry
  rw [ite_eq_right cannot]

theorem acknowledgementRequiresRetainedEvidence (journal : Journal) (history : List Nat)
    (position : Nat) (success : acknowledge journal history = some position) :
    ∃ entry, journal = some entry ∧ entry.terminal = some position ∧
      exact entry.request history ∧
      position = entry.request.guard + entry.request.envelopes.length := by
  cases journal with
  | none => contradiction
  | some entry =>
    change (match entry.terminal with
      | none => none
      | some terminal =>
        if exact entry.request history ∧
            terminal = entry.request.guard + entry.request.envelopes.length then
          some terminal else none) = some position at success
    cases receipt : entry.terminal with
    | none => rw [receipt] at success; contradiction
    | some terminal =>
      rw [receipt] at success
      change (if exact entry.request history ∧
          terminal = entry.request.guard + entry.request.envelopes.length then
        some terminal else none) = some position at success
      split at success
      · rename_i evidence
        have same := Option.some.inj success
        cases same
        exact ⟨entry, rfl, receipt, evidence.1, evidence.2⟩
      · contradiction

theorem acknowledgementRejectsMissingBatch (entry : Entry) (history : List Nat)
    (missing : ¬exact entry.request history) :
    acknowledge (some entry) history = none := by
  change (match entry.terminal with
    | none => none
    | some position =>
      if exact entry.request history ∧
          position = entry.request.guard + entry.request.envelopes.length then
        some position else none) = none
  cases receipt : entry.terminal with
  | none => rfl
  | some position =>
    have cannot : ¬(exact entry.request history ∧
        position = entry.request.guard + entry.request.envelopes.length) :=
      fun evidence => missing evidence.1
    change (if exact entry.request history ∧
        position = entry.request.guard + entry.request.envelopes.length then
      some position else none) = none
    rw [ite_eq_right cannot]

theorem crashKeepsDurableReceipt (entry : Entry) :
    perform (some entry) .crash = some entry := by rfl

/- An abstract atomic append trace. Other batches have positive width, and
   every delivery reuses the same guard and nonempty original batch width.
   Read-back, journal operations and crashes are zero-width observations. -/
inductive Delivery where
  | original
  | other (width : Nat) (positive : 0 < width)
  | observe

def accepted (cursor guard width : Nat) : List Delivery → Nat
  | [] => 0
  | .original :: rest =>
      if cursor = guard then 1 + accepted (cursor + width) guard width rest
      else accepted cursor guard width rest
  | .other amount _ :: rest => accepted (cursor + amount) guard width rest
  | .observe :: rest => accepted cursor guard width rest

theorem consumedGuardRejectsAllDeliveries (cursor guard width : Nat)
    (deliveries : List Delivery) (past : guard < cursor) :
    accepted cursor guard width deliveries = 0 := by
  induction deliveries generalizing cursor with
  | nil => rfl
  | cons delivery rest ih =>
    cases delivery with
    | original =>
      have different : cursor ≠ guard := Nat.ne_of_gt past
      simp only [accepted, ite_eq_right different]
      exact ih cursor past
    | other amount positive =>
      exact ih (cursor + amount) (Nat.lt_of_lt_of_le past (Nat.le_add_right cursor amount))
    | observe => exact ih cursor past

theorem durableOriginalAtMostOnce (guard width : Nat) (nonempty : 0 < width)
    (deliveries : List Delivery) : accepted guard guard width deliveries ≤ 1 := by
  induction deliveries with
  | nil => exact Nat.zero_le _
  | cons delivery rest ih =>
    cases delivery with
    | original =>
      change (if guard = guard then 1 + accepted (guard + width) guard width rest
        else accepted guard guard width rest) ≤ 1
      rw [ite_eq_left rfl]
      rw [consumedGuardRejectsAllDeliveries (guard + width) guard width rest (Nat.lt_add_of_pos_right nonempty)]
      exact Nat.le_refl _
    | other amount positive =>
      change accepted (guard + amount) guard width rest ≤ 1
      rw [consumedGuardRejectsAllDeliveries (guard + amount) guard width rest (Nat.lt_add_of_pos_right positive)]
      exact Nat.zero_le _
    | observe => exact ih

#print axioms firstPreparationWins
#print axioms preparedRequestCannotChange
#print axioms unpreparedCannotSend
#print axioms sendUsesCanonicalRequest
#print axioms confirmationPreservesRequest
#print axioms operationPreservesOriginal
#print axioms restartResumesOriginal
#print axioms restartPreservesGuard
#print axioms settlementRequiresExactHistory
#print axioms settledReceiptNeverChanges
#print axioms acknowledgementRequiresRetainedEvidence
#print axioms acknowledgementRejectsMissingBatch
#print axioms crashKeepsDurableReceipt
#print axioms consumedGuardRejectsAllDeliveries
#print axioms durableOriginalAtMostOnce

end DeciderJournal
