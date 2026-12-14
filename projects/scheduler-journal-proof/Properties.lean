import Std
import Source
import Inspect
import Caller

namespace SchedulerJournal

open JournalSource

theorem mapRoundTrip {Source Stored : Type} (encode : Source → Stored)
    (decode : Stored → Source) (law : ∀ source, decode (encode source) = source)
    (values : List Source) :
    (values.map encode).map decode = values := by
  induction values with
  | nil => rfl
  | cons value rest ih =>
    change decode (encode value) :: (rest.map encode).map decode = value :: rest
    rw [law value, ih]

theorem mapMResultRoundTrip {Source Stored Failure : Type}
    (encode : Source → Stored) (decode : Stored → Except Failure Source)
    (law : ∀ source, decode (encode source) = .ok source) (values : List Source) :
    (values.map encode).mapM decode = (.ok values : Except Failure (List Source)) := by
  induction values with
  | nil => rfl
  | cons value rest ih =>
    rw [List.map_cons, List.mapM_cons, law value, ih]
    rfl

theorem mapMResultRoundTripOn {Source Stored Failure : Type}
    (encode : Source → Stored) (decode : Stored → Except Failure Source)
    (values : List Source)
    (law : ∀ source, source ∈ values → decode (encode source) = .ok source) :
    (values.map encode).mapM decode = (.ok values : Except Failure (List Source)) := by
  induction values with
  | nil => rfl
  | cons value rest ih =>
    have first := law value List.mem_cons_self
    have remaining : ∀ source, source ∈ rest → decode (encode source) = .ok source :=
      fun source member => law source (List.mem_cons_of_mem value member)
    rw [List.map_cons, List.mapM_cons, first, ih remaining]
    rfl

theorem exactPrefixBounds {Stored Payload : Type} (project : Stored → Payload)
    (history : List Stored) (batch : List Payload) (width : Nat)
    (complete : (history.take width).map project = batch)
    (sameWidth : batch.length = width) : width ≤ history.length := by
  have lengths := congrArg List.length complete
  rw [List.length_map, List.length_take, sameWidth] at lengths
  have bounded := Nat.min_le_right width history.length
  rw [lengths] at bounded
  exact bounded

theorem prefixLastAtIndex {Stored : Type} (history : List Stored) (width : Nat)
    (nonempty : 0 < width) (bounded : width ≤ history.length) :
    (history.take width).getLast? = history[width - 1]? := by
  cases width with
  | zero => exact False.elim (Nat.not_lt_zero 0 nonempty)
  | succ count =>
    rw [List.getLast?_eq_getElem?, List.length_take_of_le bounded]
    exact List.getElem?_take_of_succ

theorem prefixLastUsesStoredPosition {Stored Position : Type} (position : Stored → Position)
    (history : List Stored) (width : Nat) (nonempty : 0 < width)
    (bounded : width ≤ history.length) :
    (history.take width).getLast?.map position = history[width - 1]?.map position := by
  exact congrArg (Option.map position) (prefixLastAtIndex history width nonempty bounded)

theorem adjacentOrderImpliesPairwise {Stored : Type} (position : Stored → Nat)
    (events : List Stored) :
    (events.zip events.tail).all (fun pair => decide (position pair.1 < position pair.2)) = true →
      events.Pairwise (fun left right => position left < position right) := by
  induction events with
  | nil =>
    intro _
    exact .nil
  | cons first rest ih =>
    intro ordered
    cases rest with
    | nil =>
      exact .cons (fun _ member => False.elim (List.not_mem_nil member)) .nil
    | cons second tail =>
      change (decide (position first < position second) &&
        ((second :: tail).zip (second :: tail).tail).all
          (fun pair => decide (position pair.1 < position pair.2))) = true at ordered
      have checks := Bool.and_eq_true_iff.mp ordered
      have before : position first < position second := of_decide_eq_true checks.1
      have remaining := ih checks.2
      apply List.Pairwise.cons
      · intro event member
        cases member with
        | head =>
          exact before
        | tail _ later =>
          exact Nat.lt_trans before ((List.pairwise_cons.mp remaining).1 event later)
      · exact remaining

theorem encodedEventPreservesFields (event : Event) :
    (encodeEvent event).id = event.id ∧
    (encodeEvent event).typeName = event.typeName ∧
    (encodeEvent event).content = event.content ∧
    (encodeEvent event).headers = event.headers := by
  exact ⟨rfl, rfl, rfl, rfl⟩

theorem encodedEventsPreserveOrder (events : List Event) :
    (events.map encodeEvent).map (fun stored =>
      ({ id := stored.id, typeName := stored.typeName,
         content := stored.content, headers := stored.headers } : Event)) = events := by
  apply mapRoundTrip
  intro event
  cases event
  rfl

theorem entryConstructorPreservesFields (prepared : Prepared) (revision : Nat)
    (confirmed : Option Position) (entry : Entry)
    (accepted : newEntry prepared revision confirmed = .ok entry) :
    entry.prepared = prepared ∧ entry.revision = revision ∧ entry.confirmed = confirmed := by
  cases guard : prepared.guard <;> cases confirmed <;>
    simp only [newEntry, guard] at accepted
  all_goals
    repeat (first | split at accepted | contradiction)
    cases accepted
    exact ⟨rfl, rfl, rfl⟩

theorem entryConstructorRejectsZeroRevision (prepared : Prepared) (confirmed : Option Position) :
    newEntry prepared 0 confirmed = .error .invalid := by
  cases guard : prepared.guard <;> cases confirmed <;> simp [newEntry, guard]

theorem entryConstructorRequiresNonzeroRevision (prepared : Prepared) (revision : Nat)
    (confirmed : Option Position) (entry : Entry)
    (accepted : newEntry prepared revision confirmed = .ok entry) : revision ≠ 0 := by
  intro zero
  subst revision
  rw [entryConstructorRejectsZeroRevision] at accepted
  cases accepted

theorem entryConstructorRejectsTerminalBeforeGuard (prepared : Prepared) (revision guard terminal : Nat)
    (atGuard : prepared.guard = .at guard) (notAfter : terminal ≤ guard) :
    newEntry prepared revision (some terminal) = .error .invalid := by
  simp [newEntry, atGuard, notAfter]

theorem entryConstructorRequiresTerminalAfterGuard (prepared : Prepared)
    (revision guard terminal : Nat) (entry : Entry) (atGuard : prepared.guard = .at guard)
    (accepted : newEntry prepared revision (some terminal) = .ok entry) : guard < terminal := by
  apply Nat.lt_of_not_ge
  intro notAfter
  rw [entryConstructorRejectsTerminalBeforeGuard prepared revision guard terminal atGuard notAfter] at accepted
  cases accepted

theorem entryConstructorAcceptsValid (prepared : Prepared) (revision : Nat)
    (confirmed : Option Position) (nonzero : revision ≠ 0)
    (afterGuard : ∀ guard terminal, prepared.guard = .at guard →
      confirmed = some terminal → guard < terminal) :
    newEntry prepared revision confirmed =
      .ok { prepared := prepared, revision := revision, confirmed := confirmed } := by
  cases guard : prepared.guard <;> cases receipt : confirmed <;>
    simp only [newEntry, guard]
  all_goals simp only [nonzero, decide_false, Bool.false_eq_true, ite_false]
  rename_i guardPosition position
  have after := afterGuard guardPosition position guard receipt
  simp [Nat.not_le_of_lt after]

theorem sourceEventEqualityIsExact (left right : Event)
    (matched : sourceEventEq left right = true) : left = right := by
  cases left
  cases right
  simp_all [sourceEventEq]

theorem sourceEventEqualityIsReflexive (event : Event) : sourceEventEq event event = true := by
  cases event
  simp [sourceEventEq]

theorem sourcePreparedEqualityIsExact (left right : Prepared)
    (matched : sourcePreparedEq left right = true) : left = right := by
  cases left
  cases right
  simp_all [sourcePreparedEq]

theorem sourcePreparedEqualityIsReflexive (prepared : Prepared) :
    sourcePreparedEq prepared prepared = true := by
  cases prepared
  simp [sourcePreparedEq]

theorem sourceSequenceEqualityIsExact {Value : Type} (compare : Value → Value → Bool)
    (sound : ∀ left right, compare left right = true → left = right)
    (left right : List Value) (matched : sourceSequenceEqBy compare left right = true) :
    left = right := by
  induction left generalizing right with
  | nil =>
    cases right with
    | nil => rfl
    | cons => contradiction
  | cons first rest ih =>
    cases right with
    | nil => contradiction
    | cons next remaining =>
      change (compare first next && sourceSequenceEqBy compare rest remaining) = true at matched
      have checks := Bool.and_eq_true_iff.mp matched
      have values := sound first next checks.1
      have tails := ih remaining checks.2
      cases values
      cases tails
      rfl

theorem sourceEventSequencePreservesAllEnvelopes (left right : List Event)
    (matched : sourceSequenceEqBy sourceEventEq left right = true) : left = right := by
  exact sourceSequenceEqualityIsExact sourceEventEq sourceEventEqualityIsExact left right matched

private def inspectSuffixResult (eventEq : Event → Event → Bool)
    (suffix : List StreamEvent) (batch : List Event) (count : Nat) :
    Except String (Option Nat) :=
  if count == 0 then
    if suffix.isEmpty then .ok none else .error "Superseded"
  else if !(count == batch.length) then
    .error "InconsistentHistory"
  else if sourceSequenceEqBy eventEq ((suffix.take count).map (fun event => event.event)) batch then
    if decide (1 ≤ count) then
      match suffix[count - 1]? with
      | none => .error "panic"
      | some event => .ok (some event.position)
    else .error "panic"
  else .error "InconsistentHistory"

private theorem inspectSuffixSuccess (eventEq : Event → Event → Bool)
    (sound : ∀ left right, eventEq left right = true → left = right)
    (suffix : List StreamEvent) (batch : List Event) (count position : Nat)
    (returned : inspectSuffixResult eventEq suffix batch count = .ok (some position)) :
    count = batch.length ∧ 0 < batch.length ∧ (suffix.take batch.length).map (fun event => event.event) = batch ∧
      suffix[batch.length - 1]?.map (fun event => event.position) = some position := by
  unfold inspectSuffixResult at returned
  split at returned
  · split at returned <;> cases returned
  · split at returned
    · contradiction
    · rename_i notBadWidth
      have width : count = batch.length := by simpa using notBadWidth
      split at returned
      · rename_i matched
        split at returned
        · rename_i positive
          cases found : suffix[count - 1]? with
          | none =>
            rw [found] at returned
            contradiction
          | some event =>
            rw [found] at returned
            have terminal : event.position = position := by cases returned; rfl
            have complete := sourceSequenceEqualityIsExact eventEq sound
              ((suffix.take count).map (fun event => event.event)) batch matched
            refine ⟨width, ?_, ?_, ?_⟩
            · have nonempty : 1 ≤ count := of_decide_eq_true positive
              have positiveCount := Nat.lt_of_lt_of_le (Nat.zero_lt_succ 0) nonempty
              simpa only [width] using positiveCount
            · simpa only [width] using complete
            · rw [← width, found]
              exact congrArg some terminal
        · contradiction
      · contradiction

def isSuffixAfterGuard
    (findPosition : (StreamEvent → Nat) → List StreamEvent → Nat → Except String Nat)
    (events : List StreamEvent) (guard : Option Nat) (suffix : List StreamEvent) : Prop :=
  match guard with
  | none => suffix = events
  | some position => ∃ index,
      findPosition (fun event => event.position) events position = .ok index ∧
      suffix = events.drop (index + 1)

theorem sourceInspectorSuccessRequiresRetainedEvidence
    (eventEq : Event → Event → Bool)
    (sound : ∀ left right, eventEq left right = true → left = right)
    (findPosition : (StreamEvent → Nat) → List StreamEvent → Nat → Except String Nat)
    (streamId : String) (batch : List Event) (ids : Nat → Bool)
    (guard : Option Nat) (head : Option Nat) (events : List StreamEvent) (position : Nat)
    (returned : inspectWith eventEq findPosition streamId batch ids guard head events = .ok (some position)) :
    head = events.getLast?.map (fun event => event.position) ∧
    (∀ event, event ∈ events → event.streamId = streamId) ∧
    events.Pairwise (fun left right => left.position < right.position) ∧
    (events.filter (fun event => ids event.event.id)).length = batch.length ∧
    ∃ suffix, isSuffixAfterGuard findPosition events guard suffix ∧
      0 < batch.length ∧ (suffix.take batch.length).map (fun event => event.event) = batch ∧
      suffix[batch.length - 1]?.map (fun event => event.position) = some position := by
  unfold inspectWith at returned
  split at returned
  · contradiction
  · rename_i validHead
    have headEvidence : head = events.getLast?.map (fun event => event.position) := by
      simpa using validHead
    split at returned
    · contradiction
    · rename_i validStreams
      have noMismatch : events.any (fun event => !(event.streamId == streamId)) = false := by
        simpa using validStreams
      have streams : ∀ event, event ∈ events → event.streamId = streamId := by
        intro event member
        have same := (List.any_eq_false.mp noMismatch) event member
        simpa using same
      split at returned
      · rename_i validOrder
        have ordered := adjacentOrderImpliesPairwise (fun event : StreamEvent => event.position)
          events validOrder
        refine ⟨headEvidence, streams, ordered, ?_⟩
        cases guard with
        | none =>
          change inspectSuffixResult eventEq events batch
            (events.filter (fun event => ids event.event.id)).length = .ok (some position) at returned
          have evidence := inspectSuffixSuccess eventEq sound events batch _ position returned
          exact ⟨evidence.1, events, rfl, evidence.2⟩
        | some original =>
          dsimp only at returned
          cases found : findPosition (fun event => event.position) events original with
          | error failure =>
            rw [found] at returned
            dsimp only [Except.mapError] at returned
            contradiction
          | ok index =>
            rw [found] at returned
            dsimp only [Except.mapError] at returned
            split at returned
            · split at returned
              · change inspectSuffixResult eventEq (events.drop (index + 1)) batch
                  (events.filter (fun event => ids event.event.id)).length = .ok (some position) at returned
                have evidence := inspectSuffixSuccess eventEq sound _ batch _ position returned
                exact ⟨evidence.1, events.drop (index + 1), ⟨index, found, rfl⟩, evidence.2⟩
              · contradiction
            · contradiction
      · contradiction

theorem sourceEventCodecRoundTrip
    (restoreHeaders : HeaderEntries → Except Error HeaderEntries) (event : Event)
    (unique : (event.headers.map Prod.fst).Nodup)
    (restored : restoreHeaders event.headers = .ok event.headers) :
    decodeEvent restoreHeaders (encodeEvent event) = .ok event := by
  simp [decodeEvent, encodeEvent, uniqueHeaders, unique, restored]

theorem sourceEventListCodecRoundTrip
    (restoreHeaders : HeaderEntries → Except Error HeaderEntries) (events : List Event)
    (headers : ∀ event, event ∈ events → (event.headers.map Prod.fst).Nodup ∧
      restoreHeaders event.headers = .ok event.headers) :
    (events.map encodeEvent).mapM (decodeEvent restoreHeaders) =
      (.ok events : Except Error (List Event)) := by
  apply mapMResultRoundTripOn
  intro event member
  exact sourceEventCodecRoundTrip restoreHeaders event (headers event member).1 (headers event member).2

theorem sourceEventDecoderRejectsDuplicateHeaders
    (restoreHeaders : HeaderEntries → Except Error HeaderEntries) (stored : StoredEvent)
    (duplicates : ¬(stored.headers.map Prod.fst).Nodup) :
    decodeEvent restoreHeaders stored = .error .invalid := by
  simp [decodeEvent, uniqueHeaders, duplicates]

def sameStoredGuard : Guard → StoredGuard → Prop
  | .noStream, .noStream => True
  | .at original, .at stored => original = stored
  | _, _ => False

theorem sourceStoredRecordPreservesFields (renderSchedule : Id → String)
    (entry : Entry) (stored : StoredWakeup) (encoded : toStored renderSchedule entry = .ok stored) :
    stored.version = 1 ∧ stored.commandId = entry.prepared.commandId ∧
    stored.scheduleId = renderSchedule entry.prepared.scheduleId ∧
    stored.events = entry.prepared.events.map encodeEvent ∧ stored.confirmed = entry.confirmed ∧
    sameStoredGuard entry.prepared.guard stored.guard := by
  cases guard : entry.prepared.guard <;> simp only [toStored, guard] at encoded
  all_goals try contradiction
  all_goals
    cases encoded
    refine ⟨rfl, rfl, rfl, rfl, rfl, ?_⟩
    simp [sameStoredGuard]

theorem sourcePreparedRequestPreservesFields (deriveEvent : Id → Nat → Id)
    (commandId scheduleId : Id) (guard : Guard) (events : List Event) (prepared : Prepared)
    (accepted : fromRequest deriveEvent commandId scheduleId guard events = .ok prepared) :
    prepared.commandId = commandId ∧ prepared.scheduleId = scheduleId ∧
    prepared.guard = guard ∧ prepared.events = events := by
  cases guard <;> dsimp only [fromRequest] at accepted
  all_goals
    repeat (first | split at accepted | contradiction)
  all_goals
    cases accepted
    exact ⟨rfl, rfl, rfl, rfl⟩

theorem sourcePreparedRequestAcceptsValid
    (deriveEvent : Id → Nat → Id) (commandId scheduleId : Id)
    (guard : Guard) (events : List Event)
    (allowed : guard = .noStream ∨ ∃ position, guard = .at position)
    (nonempty : events.isEmpty = false)
    (envelopes : ∀ event index, (event, index) ∈ events.zipIdx →
      event.id = deriveEvent commandId index ∧ event.typeName.isEmpty = false) :
    fromRequest deriveEvent commandId scheduleId guard events =
      .ok { commandId := commandId, scheduleId := scheduleId, guard := guard, events := events } := by
  have validEvents : (events.zipIdx.any (fun (event, index) =>
      if decide (event.id ≠ deriveEvent commandId index) then true
      else if event.typeName.isEmpty then true else false)) = false := by
    apply List.any_eq_false.mpr
    intro pair member
    have valid := envelopes pair.1 pair.2 member
    simp [valid.1, valid.2]
  rcases allowed with emptyGuard | ⟨position, atGuard⟩
  · simp only [fromRequest, emptyGuard, nonempty, Bool.false_eq_true, ↓reduceIte, validEvents]
  · simp only [fromRequest, atGuard, nonempty, Bool.false_eq_true, ↓reduceIte, validEvents]

theorem sourceStoredCodecRoundTrip
    (renderSchedule : Id → String) (deriveEvent : Id → Nat → Id)
    (restoreHeaders : HeaderEntries → Except Error HeaderEntries)
    (entry : Entry) (stored : StoredWakeup) (revision : Nat)
    (valid : fromRequest deriveEvent entry.prepared.commandId entry.prepared.scheduleId
      entry.prepared.guard entry.prepared.events = .ok entry.prepared)
    (headers : ∀ event, event ∈ entry.prepared.events →
      (event.headers.map Prod.fst).Nodup ∧
      restoreHeaders event.headers = .ok event.headers)
    (encoded : toStored renderSchedule entry = .ok stored) :
    fromStored renderSchedule deriveEvent restoreHeaders stored revision
      entry.prepared.commandId entry.prepared.scheduleId =
      newEntry entry.prepared revision entry.confirmed := by
  have decoded := sourceEventListCodecRoundTrip restoreHeaders entry.prepared.events headers
  cases entry with
  | mk prepared oldRevision confirmed =>
    cases prepared with
    | mk commandId scheduleId guard events =>
      cases guard <;> simp only [fromRequest] at valid
      all_goals try contradiction
      all_goals
        repeat (first | split at valid | contradiction)
      all_goals
        simp only [toStored] at encoded
        cases encoded
        dsimp only at decoded
        cases confirmed <;> simp only [fromStored, newEntry]
      all_goals
        rw [decoded]
        simp_all only [ne_eq, not_true_eq_false, decide_false, Bool.false_eq_true, ↓reduceIte]

theorem sourceEncodedBytesComeFromStored
    (serialize : StoredWakeup → Except Error (List UInt8))
    (renderSchedule : Id → String) (entry : Entry) (bytes : List UInt8)
    (encoded : encodeBytes serialize renderSchedule entry = .ok bytes) :
    ∃ stored, toStored renderSchedule entry = .ok stored ∧ serialize stored = .ok bytes := by
  cases guard : entry.prepared.guard <;> simp only [encodeBytes, guard] at encoded
  all_goals try contradiction
  all_goals
    split at encoded
    next => contradiction
    next storedBytes serialization =>
      cases encoded
      exact ⟨_, by simp only [toStored, guard], serialization⟩

theorem sourceByteCodecRoundTrip
    (serialize : StoredWakeup → Except Error (List UInt8))
    (deserialize : List UInt8 → Except Error StoredWakeup)
    (renderSchedule : Id → String) (deriveEvent : Id → Nat → Id)
    (restoreHeaders : HeaderEntries → Except Error HeaderEntries)
    (entry : Entry) (bytes : List UInt8) (revision : Nat)
    (valid : fromRequest deriveEvent entry.prepared.commandId entry.prepared.scheduleId
      entry.prepared.guard entry.prepared.events = .ok entry.prepared)
    (headers : ∀ event, event ∈ entry.prepared.events →
      (event.headers.map Prod.fst).Nodup ∧
      restoreHeaders event.headers = .ok event.headers)
    (serde : ∀ stored encoded, serialize stored = .ok encoded →
      deserialize encoded = .ok stored)
    (encoded : encodeBytes serialize renderSchedule entry = .ok bytes) :
    decodeBytes deserialize renderSchedule deriveEvent restoreHeaders bytes revision
      entry.prepared.commandId entry.prepared.scheduleId =
      newEntry entry.prepared revision entry.confirmed := by
  obtain ⟨stored, storedRecord, serialization⟩ :=
    sourceEncodedBytesComeFromStored serialize renderSchedule entry bytes encoded
  simp only [decodeBytes, serde stored bytes serialization]
  exact sourceStoredCodecRoundTrip renderSchedule deriveEvent restoreHeaders entry stored revision
    valid headers storedRecord

theorem sourceByteCodecReturnsOriginalAtSuppliedRevision
    (serialize : StoredWakeup → Except Error (List UInt8))
    (deserialize : List UInt8 → Except Error StoredWakeup)
    (renderSchedule : Id → String) (deriveEvent : Id → Nat → Id)
    (restoreHeaders : HeaderEntries → Except Error HeaderEntries)
    (entry : Entry) (bytes : List UInt8) (revision : Nat)
    (valid : fromRequest deriveEvent entry.prepared.commandId entry.prepared.scheduleId
      entry.prepared.guard entry.prepared.events = .ok entry.prepared)
    (headers : ∀ event, event ∈ entry.prepared.events →
      (event.headers.map Prod.fst).Nodup ∧
      restoreHeaders event.headers = .ok event.headers)
    (serde : ∀ stored encoded, serialize stored = .ok encoded →
      deserialize encoded = .ok stored)
    (encoded : encodeBytes serialize renderSchedule entry = .ok bytes)
    (nonzero : revision ≠ 0)
    (afterGuard : ∀ guard terminal, entry.prepared.guard = .at guard →
      entry.confirmed = some terminal → guard < terminal) :
    decodeBytes deserialize renderSchedule deriveEvent restoreHeaders bytes revision
      entry.prepared.commandId entry.prepared.scheduleId =
      .ok { prepared := entry.prepared, revision := revision, confirmed := entry.confirmed } := by
  rw [sourceByteCodecRoundTrip serialize deserialize renderSchedule deriveEvent restoreHeaders
    entry bytes revision valid headers serde encoded]
  exact entryConstructorAcceptsValid entry.prepared revision entry.confirmed nonzero afterGuard

def isSuffixAtGuard (events : List StreamEvent) (guard : Option Nat)
    (suffix : List StreamEvent) : Prop :=
  match guard with
  | none => suffix = events
  | some position => ∃ index,
      events[index]?.map (fun event => event.position) = some position ∧
      suffix = events.drop (index + 1)

theorem sourceInspectorConfirmsExactBatchAtStoredPosition
    (findPosition : (StreamEvent → Nat) → List StreamEvent → Nat → Except String Nat)
    (streamId : String) (batch : List Event) (ids : Nat → Bool)
    (guard : Option Nat) (head : Option Nat) (events : List StreamEvent) (position : Nat)
    (finderSound : ∀ target index,
      findPosition (fun event => event.position) events target = .ok index →
      events[index]?.map (fun event => event.position) = some target)
    (returned : inspectWith sourceEventEq findPosition streamId batch ids guard head events =
      .ok (some position)) :
    head = events.getLast?.map (fun event => event.position) ∧
    (∀ event, event ∈ events → event.streamId = streamId) ∧
    events.Pairwise (fun left right => left.position < right.position) ∧
    (events.filter (fun event => ids event.event.id)).length = batch.length ∧
    ∃ suffix, isSuffixAtGuard events guard suffix ∧
      0 < batch.length ∧ (suffix.take batch.length).map (fun event => event.event) = batch ∧
      suffix[batch.length - 1]?.map (fun event => event.position) = some position := by
  obtain ⟨headEvidence, streams, ordered, count, suffix, afterGuard, batchEvidence⟩ :=
    sourceInspectorSuccessRequiresRetainedEvidence sourceEventEq sourceEventEqualityIsExact
      findPosition streamId batch ids guard head events position returned
  refine ⟨headEvidence, streams, ordered, count, suffix, ?_, batchEvidence⟩
  cases guard with
  | none => exact afterGuard
  | some original =>
    obtain ⟨index, found, suffixEvidence⟩ := afterGuard
    exact ⟨index, finderSound original index found, suffixEvidence⟩

theorem sourceRecoverCallerSuccessPreservesOriginal
    (storeCommandId scheduleId : Nat) (entry : Entry) (recovered : Nat)
    (recoveryOk confirmOk : Bool) (confirmed : Entry) (success : CallerSuccess)
    (accepted : recoverCaller storeCommandId scheduleId entry recovered recoveryOk confirmOk
      confirmed = .ok success) :
    entry.prepared.commandId = storeCommandId ∧ entry.prepared.scheduleId = scheduleId ∧
    recoveryOk = true ∧ confirmOk = true ∧ confirmed.prepared = entry.prepared ∧
    confirmed.confirmed = some recovered ∧ success.position = recovered ∧
    success.actions = [.recover entry.confirmed.isSome entry.prepared.scheduleId
      entry.prepared.guard entry.prepared.events, .confirm entry recovered] ∧
    (∀ prior, entry.confirmed = some prior → prior = recovered) := by
  cases recoveryOk <;> cases confirmOk <;> cases receipt : entry.confirmed <;>
    simp only [recoverCaller, receipt, Option.isSome, Option.any, Bool.false_eq_true,
      ↓reduceIte] at accepted
  all_goals
    repeat (first | split at accepted | contradiction)
  all_goals
    cases accepted
  all_goals
    have same : confirmed.prepared = entry.prepared :=
      sourcePreparedEqualityIsExact _ _ (by simp_all)
    simp_all

theorem sourceConfirmedCallerUsesReadOnlyRecovery
    (storeCommandId scheduleId : Nat) (entry : Entry) (prior recovered : Nat)
    (recoveryOk confirmOk : Bool) (confirmed : Entry) (success : CallerSuccess)
    (receipt : entry.confirmed = some prior)
    (accepted : recoverCaller storeCommandId scheduleId entry recovered recoveryOk confirmOk
      confirmed = .ok success) :
    prior = recovered ∧ success.actions = [.recover true entry.prepared.scheduleId
      entry.prepared.guard entry.prepared.events, .confirm entry recovered] := by
  have evidence := sourceRecoverCallerSuccessPreservesOriginal storeCommandId scheduleId
    entry recovered recoveryOk confirmOk confirmed success accepted
  exact ⟨evidence.2.2.2.2.2.2.2.2 prior receipt, by simpa [receipt] using evidence.2.2.2.2.2.2.2.1⟩

theorem sourceRecoverCallerAcceptsValid
    (storeCommandId scheduleId : Nat) (entry : Entry) (recovered : Nat) (confirmed : Entry)
    (commandIdentity : entry.prepared.commandId = storeCommandId)
    (scheduleIdentity : entry.prepared.scheduleId = scheduleId)
    (original : confirmed.prepared = entry.prepared)
    (receipt : confirmed.confirmed = some recovered)
    (priorReceipt : entry.confirmed = none ∨ entry.confirmed = some recovered) :
    recoverCaller storeCommandId scheduleId entry recovered true true confirmed =
      .ok { position := recovered, actions := [.recover entry.confirmed.isSome
        entry.prepared.scheduleId entry.prepared.guard entry.prepared.events,
        .confirm entry recovered] } := by
  rcases priorReceipt with absent | same
  all_goals simp_all [recoverCaller, sourcePreparedEqualityIsReflexive]

theorem sourceReadOnlyWrapperNeverAppends :
    readOnlyAppendResult = (.error () : Except Unit Nat) ∧
    readOnlyUnderlyingAppendCalls = 0 := by
  exact ⟨rfl, rfl⟩

end SchedulerJournal
