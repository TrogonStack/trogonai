import Properties
import Recovery

namespace SchedulerJournal

open JournalSource

abbrev Finder := (StreamEvent → Nat) → List StreamEvent → Nat → Except String Nat

def FinderSound (findPosition : Finder) : Prop :=
  ∀ (events : List StreamEvent) target index,
    findPosition (fun event => event.position) events target = .ok index →
    events[index]?.map (fun event => event.position) = some target

def originalRead (p : Prepared) : RecoveryAction := .read p.scheduleId .beginning

def originalResend (p : Prepared) : RecoveryAction := .append p.scheduleId p.guard p.events

def RetainedEvidence (render : Nat → String) (p : Prepared) (history : RecoveryRead)
    (position : Nat) : Prop :=
  history.head = history.events.getLast?.map (fun event => event.position) ∧
  (∀ event, event ∈ history.events → event.streamId = render p.scheduleId) ∧
  history.events.Pairwise (fun left right => left.position < right.position) ∧
  (history.events.filter (fun event => (p.events.map Event.id).contains event.event.id)).length =
    p.events.length ∧
  ∃ suffix, isSuffixAtGuard history.events
      (match p.guard with | .at original => some original | _ => none) suffix ∧
    0 < p.events.length ∧ (suffix.take p.events.length).map (fun event => event.event) = p.events ∧
    suffix[p.events.length - 1]?.map (fun event => event.position) = some position

/-- The backend, outside the Rust projection, must back a successful resend receipt
    with the exact original batch at the reported position in the committed history. -/
def BackendReceiptValid (render : Nat → String) (p : Prepared) (actions : List RecoveryAction)
    (ack : Except Unit Nat) (committed : RecoveryRead) : Prop :=
  ∀ position, originalResend p ∈ actions → ack = .ok position →
    RetainedEvidence render p committed position

def RecoveryEvidence (render : Nat → String) (p : Prepared) (first : Except Unit RecoveryRead)
    (ack : Except Unit Nat) (second : Except Unit RecoveryRead) (committed : RecoveryRead)
    (actions : List RecoveryAction) (position : Nat) : Prop :=
  (actions = [originalRead p] ∧
    ∃ history, first = .ok history ∧ RetainedEvidence render p history position) ∨
  (actions = [originalRead p, originalResend p] ∧
    ack = .ok position ∧ RetainedEvidence render p committed position) ∨
  (actions = [originalRead p, originalResend p, originalRead p] ∧ ack = .error () ∧
    ∃ history, second = .ok history ∧ RetainedEvidence render p history position)

variable (render : Nat → String) (findPosition : Finder) (p : Prepared)
    (first : Except Unit RecoveryRead) (ack : Except Unit Nat) (second : Except Unit RecoveryRead)

private theorem inspectedEvidence (history : RecoveryRead) (position : Nat)
    (sound : FinderSound findPosition)
    (checked : recoveryInspect render findPosition p history = .ok (some position)) :
    RetainedEvidence render p history position := by
  exact sourceInspectorConfirmsExactBatchAtStoredPosition findPosition (render p.scheduleId)
    p.events (fun id => (p.events.map Event.id).contains id)
    (match p.guard with | .at original => some original | _ => none)
    history.head history.events position (sound history.events) checked

theorem sourceRecoveryRejectsAmbiguousRequest
    (invalid : (p.events.map Event.id).eraseDups.isEmpty = true ∨
      (p.events.map Event.id).eraseDups.length ≠ p.events.length ∨
      p.guard = .any ∨ p.guard = .streamExists) :
    recoverAppend render findPosition p first ack second = ⟨[], .error ()⟩ := by
  rcases invalid with empty | duplicate | weak | weak
  · cases guard : p.guard <;> simp [recoverAppend, guard, empty]
  · cases guard : p.guard <;> simp [recoverAppend, guard, duplicate]
  all_goals simp [recoverAppend, weak]

private theorem pendingRead (readOk : recoveryIsOk first)
    (checkOk : recoveryIsOk (recoveryInspect render findPosition p (recoveryValue first ⟨none, []⟩)))
    (pending : ¬ (recoveryValue
      (recoveryInspect render findPosition p (recoveryValue first ⟨none, []⟩)) none).isSome = true) :
    ∃ history, first = .ok history ∧ recoveryInspect render findPosition p history = .ok none := by
  cases first with
  | error _ => contradiction
  | ok history =>
    refine ⟨history, rfl, ?_⟩
    simp only [recoveryValue] at checkOk pending
    cases checked : recoveryInspect render findPosition p history with
    | error _ => rw [checked] at checkOk; contradiction
    | ok option =>
      rw [checked] at pending
      cases option with
      | none => rfl
      | some _ => contradiction

theorem sourceRecoveryTracePreservesRequest :
    let actions := (recoverAppend render findPosition p first ack second).actions
    actions = [] ∨ actions = [originalRead p] ∨
    ((actions = [originalRead p, originalResend p] ∨
      actions = [originalRead p, originalResend p, originalRead p]) ∧
      ∃ history, first = .ok history ∧ recoveryInspect render findPosition p history = .ok none) := by
  generalize run : recoverAppend render findPosition p first ack second = result
  unfold recoverAppend at run
  cases guard : p.guard <;> simp only [guard, ite_self] at run
  all_goals repeat' split at run
  all_goals rw [← run]; simp [originalRead, originalResend, guard]
  all_goals apply pendingRead render findPosition p first <;> assumption

def RecoveryReady (p : Prepared) : Prop :=
  (p.events.map Event.id).eraseDups.isEmpty = false ∧
  (p.events.map Event.id).eraseDups.length = p.events.length ∧
  (p.guard = .noStream ∨ ∃ position, p.guard = .at position)

theorem sourceRecoveryInitialConfirmationStops (history : RecoveryRead) (position : Nat)
    (ready : RecoveryReady p)
    (found : recoveryInspect render findPosition p history = .ok (some position)) :
    recoverAppend render findPosition p (.ok history) ack second =
      ⟨[originalRead p], .ok position⟩ := by
  rcases ready with ⟨nonempty, unique, guard | ⟨_, guard⟩⟩
  all_goals simp [recoverAppend, guard, nonempty, unique, recoveryValue, recoveryIsOk, found,
    originalRead]

theorem sourceRecoveryResendErrorRechecks (history : RecoveryRead)
    (ready : RecoveryReady p)
    (pending : recoveryInspect render findPosition p history = .ok none) :
    let run := recoverAppend render findPosition p (.ok history) (.error ()) second
    run.actions = [originalRead p, originalResend p, originalRead p] ∧
    (∀ position, run.result = .ok position ↔
      ∃ later, second = .ok later ∧
        recoveryInspect render findPosition p later = .ok (some position)) := by
  rcases ready with ⟨nonempty, unique, guard | ⟨_, guard⟩⟩
  all_goals cases second with
  | error _ => simp [recoverAppend, guard, nonempty, unique, recoveryValue, recoveryIsOk, pending,
      originalRead, originalResend]
  | ok later =>
    cases checked : recoveryInspect render findPosition p later with
    | error _ => simp [recoverAppend, guard, nonempty, unique, recoveryValue, recoveryIsOk, pending,
        originalRead, originalResend, checked]
    | ok option =>
      cases option <;>
        simp [recoverAppend, guard, nonempty, unique, recoveryValue, recoveryIsOk, pending,
          originalRead, originalResend, checked]

private theorem readEvidence (sound : FinderSound findPosition)
    (readOk : recoveryIsOk first)
    (checkOk : recoveryIsOk (recoveryInspect render findPosition p (recoveryValue first ⟨none, []⟩)))
    (found : (recoveryValue
      (recoveryInspect render findPosition p (recoveryValue first ⟨none, []⟩)) none).isSome) :
    ∃ history, first = .ok history ∧ RetainedEvidence render p history
      ((recoveryValue (recoveryInspect render findPosition p (recoveryValue first ⟨none, []⟩))
        none).getD 0) := by
  cases first with
  | error _ => contradiction
  | ok history =>
    refine ⟨history, rfl, inspectedEvidence render findPosition p history _ sound ?_⟩
    simp only [recoveryValue] at checkOk found ⊢
    cases checked : recoveryInspect render findPosition p history with
    | error _ => rw [checked] at checkOk; contradiction
    | ok option =>
      rw [checked] at found
      cases option with
      | none => contradiction
      | some _ => rfl

theorem sourceRecoverySuccessHasEvidence (position : Nat) (committed : RecoveryRead)
    (sound : FinderSound findPosition)
    (backend : BackendReceiptValid render p (recoverAppend render findPosition p first ack second).actions
      ack committed)
    (returned : (recoverAppend render findPosition p first ack second).result = .ok position) :
    RecoveryEvidence render p first ack second committed
      (recoverAppend render findPosition p first ack second).actions position := by
  generalize run : recoverAppend render findPosition p first ack second = result at backend returned ⊢
  unfold recoverAppend at run
  cases guard : p.guard <;> simp only [guard, ite_self] at run
  all_goals repeat' split at run
  all_goals subst result; cases returned
  all_goals first
    | exact .inl ⟨rfl, readEvidence render findPosition p first sound
        (by assumption) (by assumption) (by assumption)⟩
    | (have positive : recoveryIsOk ack := by assumption
       refine .inr (.inl ⟨by simp only [originalRead, originalResend, guard], ?_, backend _
         (by simp [originalResend, guard]) ?_⟩) <;> cases ack <;> first | contradiction | rfl)
    | refine .inr (.inr ⟨by simp only [originalRead, originalResend, guard], ?_,
        readEvidence render findPosition p second sound
          (by assumption) (by assumption) (by assumption)⟩) <;> cases ack <;> first | contradiction | rfl

def callerAck (entry : Entry) (reply : Except Unit Nat) : Except Unit Nat :=
  if entry.confirmed.isSome then readOnlyAppendResult else reply

def callerRecovery (entry : Entry) : RecoveryRun :=
  recoverAppend render findPosition entry.prepared first (callerAck entry ack) second

/-- Bind the result of the projected runtime to the projected caller. On failure the
    caller receives no position, so its position argument is ignored. -/
def composedCaller (command schedule : Nat) (entry : Entry)
    (confirmOk : Bool) (confirmed : Entry) : Except Unit CallerSuccess :=
  match (callerRecovery render findPosition first ack second entry).result with
  | .error _ => recoverCaller command schedule entry 0 false confirmOk confirmed
  | .ok position => recoverCaller command schedule entry position true confirmOk confirmed

theorem sourceComposedCallerSuccess (command schedule : Nat) (entry : Entry)
    (confirmOk : Bool) (confirmed : Entry) (success : CallerSuccess) (committed : RecoveryRead)
    (sound : FinderSound findPosition)
    (backend : BackendReceiptValid render entry.prepared
      (callerRecovery render findPosition first ack second entry).actions
      (callerAck entry ack) committed)
    (accepted : composedCaller render findPosition first ack second command schedule entry
      confirmOk confirmed = .ok success) :
    entry.prepared.commandId = command ∧ entry.prepared.scheduleId = schedule ∧
    confirmOk = true ∧ confirmed.prepared = entry.prepared ∧
    confirmed.confirmed = some success.position ∧
    success.actions = [.recover entry.confirmed.isSome entry.prepared.scheduleId
      entry.prepared.guard entry.prepared.events, .confirm entry success.position] ∧
    (∀ prior, entry.confirmed = some prior → prior = success.position) ∧
    RecoveryEvidence render entry.prepared first (callerAck entry ack) second committed
      (callerRecovery render findPosition first ack second entry).actions success.position := by
  unfold composedCaller at accepted
  split at accepted
  · have impossible := sourceRecoverCallerSuccessPreservesOriginal _ _ _ _ _ _ _ _ accepted
    exact Bool.noConfusion impossible.2.2.1
  · rename_i position recovered
    obtain ⟨cmd, sched, _, confirmedOk, original, receipt, returned, trace, prior⟩ :=
      sourceRecoverCallerSuccessPreservesOriginal _ _ _ _ _ _ _ _ accepted
    rw [returned]
    exact ⟨cmd, sched, confirmedOk, original, receipt, trace, prior,
      sourceRecoverySuccessHasEvidence render findPosition entry.prepared first (callerAck entry ack)
        second position committed sound backend recovered⟩

theorem sourceComposedConfirmedRecoveryReadOnly (command schedule : Nat) (entry : Entry)
    (confirmOk : Bool) (confirmed : Entry) (success : CallerSuccess) (prior : Nat)
    (sound : FinderSound findPosition) (known : entry.confirmed = some prior)
    (accepted : composedCaller render findPosition first ack second command schedule entry
      confirmOk confirmed = .ok success) :
    success.position = prior ∧
    success.actions = [.recover true entry.prepared.scheduleId entry.prepared.guard
      entry.prepared.events, .confirm entry prior] ∧
    readOnlyUnderlyingAppendCalls = 0 ∧
    ∃ history, (first = .ok history ∨ second = .ok history) ∧
      RetainedEvidence render entry.prepared history prior := by
  obtain ⟨refused, noCalls⟩ := sourceReadOnlyWrapperNeverAppends
  have denied : callerAck entry ack = .error () := by simp [callerAck, known, refused]
  obtain ⟨_, _, _, _, _, trace, same, evidence⟩ :=
    sourceComposedCallerSuccess render findPosition first ack second command schedule entry
      confirmOk confirmed success ⟨none, []⟩ sound
      (by intro position _ ok; rw [denied] at ok; contradiction) accepted
  have returned := (same prior known).symm
  refine ⟨returned, by simpa [known, returned] using trace, noCalls, ?_⟩
  rw [returned, denied] at evidence
  rcases evidence with ⟨_, history, read, exactBatch⟩ | ⟨_, impossible, _⟩ |
      ⟨_, _, history, read, exactBatch⟩
  · exact ⟨history, .inl read, exactBatch⟩
  · contradiction
  · exact ⟨history, .inr read, exactBatch⟩

-- Closed examples cover each success path through both projections. The read
-- contains a later event to distinguish the batch terminal from the head.
private def sampleEvent (id : Nat) : Event := ⟨id, "Wakeup", [1], [("key", "value")]⟩
private def sampleRequest : Prepared := ⟨3, 4, .noStream, [sampleEvent 7]⟩
private def sampleEntry (confirmed : Option Nat) : Entry := ⟨sampleRequest, 1, confirmed⟩
private def sampleCommitted : RecoveryRead :=
  ⟨some 15, [⟨"schedule", sampleEvent 7, 10⟩, ⟨"schedule", sampleEvent 8, 15⟩]⟩
private def sampleRender (_ : Nat) : String := "schedule"
private def sampleFinder : Finder := fun _ _ _ => .error "absent"
private def sampleCaller (prior : Option Nat) : CallerSuccess :=
  ⟨10, [.recover prior.isSome 4 .noStream [sampleEvent 7], .confirm (sampleEntry prior) 10]⟩

theorem sourceRecoveryAcceptsInitial :
    composedCaller sampleRender sampleFinder (.ok sampleCommitted) (.ok 99) (.error ())
      3 4 (sampleEntry (some 10)) true (sampleEntry (some 10)) = .ok (sampleCaller (some 10)) := by
  rfl

theorem sourceRecoveryAcceptsAck :
    composedCaller sampleRender sampleFinder (.ok ⟨none, []⟩) (.ok 10) (.error ())
      3 4 (sampleEntry none) true (sampleEntry (some 10)) = .ok (sampleCaller none) := by
  rfl

theorem sourceRecoveryAcceptsRecheck :
    composedCaller sampleRender sampleFinder (.ok ⟨none, []⟩) (.error ()) (.ok sampleCommitted)
      3 4 (sampleEntry none) true (sampleEntry (some 10)) = .ok (sampleCaller none) := by
  rfl

end SchedulerJournal
