import Replay

namespace Scheduler

def replay (s : Status × Option Bool) (events : List Change) : Status × Option Bool :=
  events.foldl (fun state event => evolve state.1 state.2 event) s

theorem removedIsDeleted (s : Status) (c : Option Bool) :
    evolve s c .Removed = (.Deleted, c) := by
  cases s <;> cases c with
  | none => rfl
  | some b => cases b <;> rfl

theorem deletedStaysDeleted (c : Option Bool) (event : Change) :
    (evolve .Deleted c event).1 = .Deleted := by
  cases c with
  | none => cases event <;> rfl
  | some b => cases b <;> cases event <;> rfl

theorem deletionSurvivesReplay (c : Option Bool) (suffix : List Change) :
    (replay (.Deleted, c) suffix).1 = .Deleted := by
  induction suffix generalizing c with
  | nil => rfl
  | cons event rest ih =>
    change (replay ((evolve .Deleted c event).1, (evolve .Deleted c event).2) rest).1 = .Deleted
    rw [deletedStaysDeleted]
    exact ih _

theorem deletedRejectsResume (id : List UInt8) (c : Option Bool) :
    resume id .Deleted c = .terminal (.Deleted, c) .Removed := by
  cases c with
  | none => rfl
  | some b => cases b <;> rfl

theorem removalPreventsResume (id : List UInt8) (s : Status) (c : Option Bool) (suffix : List Change) :
    let final := replay (s, c) (.Removed :: suffix)
    resume id final.1 final.2 = .terminal (final.1, final.2) .Removed := by
  have deleted : (replay (s, c) (.Removed :: suffix)).1 = .Deleted := by
    change (replay (evolve s c .Removed) suffix).1 = _
    rw [removedIsDeleted, deletionSurvivesReplay]
  dsimp only
  rw [deleted, deletedRejectsResume]

theorem incompleteCanResume (id : List UInt8) (c : Option Bool) (h : c ≠ some true) :
    resume id .Disabled c =
      .append "trogonai.scheduler.schedules.v1.ScheduleResumed" (stringField 1 id) := by
  cases c with
  | none => rfl
  | some b =>
    cases b with
    | false => rfl
    | true => exact False.elim (h rfl)

theorem resumedWireBytes (id : List UInt8) (width : id.length = 40)
    (c : Option Bool) (h : c ≠ some true) :
    resume id .Disabled c =
      .append "trogonai.scheduler.schedules.v1.ScheduleResumed" (0x0a :: 0x28 :: id) := by
  rw [incompleteCanResume id c h, stringField, width]
  rfl

theorem completedRejectsResume (id : List UInt8) :
    resume id .Disabled (some true) = .reject .AlreadyCompleted id := by
  rfl

theorem missingRejectsResume (id : List UInt8) (c : Option Bool) :
    resume id .Missing c = .reject .ScheduleNotFound id := by
  cases c with
  | none => rfl
  | some b => cases b <;> rfl

theorem enabledRejectsResume (id : List UInt8) (c : Option Bool) :
    resume id .Enabled c = .reject .AlreadyActive id := by
  cases c with
  | none => rfl
  | some b => cases b <;> rfl

theorem pausedIsReachable :
    replay (.Missing, none) [.CreatedEnabled, .Paused] = (.Disabled, none) := by
  rfl

theorem pausedReplayWireBytes (id : List UInt8) (width : id.length = 40) :
    let final := replay (.Missing, none) [.CreatedEnabled, .Paused]
    resume id final.1 final.2 =
      .append "trogonai.scheduler.schedules.v1.ScheduleResumed" (0x0a :: 0x28 :: id) := by
  rw [pausedIsReachable]
  exact resumedWireBytes id width none (by decide)

theorem completionMarksDisabledSchedule (c : Option Bool) :
    evolve .Disabled c .Completed = (.Disabled, some true) := by
  cases c with
  | none => rfl
  | some b => cases b <;> rfl

theorem resumedIsEnabled (c : Option Bool) :
    evolve .Disabled c .Resumed = (.Enabled, c) := by
  cases c with
  | none => rfl
  | some b => cases b <;> rfl

#print axioms removedIsDeleted
#print axioms deletedStaysDeleted
#print axioms deletionSurvivesReplay
#print axioms deletedRejectsResume
#print axioms removalPreventsResume
#print axioms incompleteCanResume
#print axioms resumedWireBytes
#print axioms completedRejectsResume
#print axioms missingRejectsResume
#print axioms enabledRejectsResume
#print axioms pausedIsReachable
#print axioms pausedReplayWireBytes
#print axioms completionMarksDisabledSchedule
#print axioms resumedIsEnabled

end Scheduler
