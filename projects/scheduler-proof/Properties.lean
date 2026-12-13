import Lifecycle

open Aeneas.Std lifecycle

namespace Scheduler

-- Fold the extracted Rust transition, preserving failure and divergence.
def replay (initial : Lifecycle) : List Change → Result Lifecycle
  | [] => .ok initial
  | event :: rest => Aeneas.Std.bind (evolve initial event) fun next => replay next rest

theorem removedIsDeleted (initial : Lifecycle) :
    evolve initial .Removed = .ok .Deleted := by
  cases initial <;> rfl

theorem deletedStaysDeleted (event : Change) :
    evolve .Deleted event = .ok .Deleted := by
  cases event <;> rfl

theorem deletionSurvivesReplay (initial : Lifecycle) (suffix : List Change) :
    replay initial (.Removed :: suffix) = .ok .Deleted := by
  rw [replay, removedIsDeleted, bind_ok]
  induction suffix with
  | nil => rfl
  | cons event rest ih =>
    rw [replay, deletedStaysDeleted, bind_ok]
    exact ih

theorem deletedRejectsResume (completed : Option Bool) :
    resume .Deleted completed = .ok .Deleted := by
  rfl

theorem removalPreventsResume (initial : Lifecycle) (suffix : List Change) (completed : Option Bool) :
    Aeneas.Std.bind (replay initial (.Removed :: suffix)) (fun state => resume state completed) =
      .ok .Deleted := by
  rw [deletionSurvivesReplay, bind_ok, deletedRejectsResume]

theorem incompleteCanResume (completed : Option Bool) (h : completed ≠ some true) :
    resume .Disabled completed = .ok .EmitResumed := by
  cases completed with
  | none => rfl
  | some b =>
    cases b with
    | false => rfl
    | true => exact False.elim (h rfl)

theorem completedRejectsResume :
    resume .Disabled (some true) = .ok .AlreadyCompleted := by
  rfl

theorem missingRejectsResume (completed : Option Bool) :
    resume .Missing completed = .ok .NotFound := by
  rfl

theorem enabledRejectsResume (completed : Option Bool) :
    resume .Enabled completed = .ok .AlreadyActive := by
  rfl

theorem pausedIsReachable :
    replay .Missing [.CreatedEnabled, .Paused] = .ok .Disabled := by
  simp [replay, evolve]

theorem resumedIsEnabled :
    evolve .Disabled .Resumed = .ok .Enabled := by
  rfl

#print axioms removedIsDeleted
#print axioms deletedStaysDeleted
#print axioms deletionSurvivesReplay
#print axioms deletedRejectsResume
#print axioms removalPreventsResume
#print axioms incompleteCanResume
#print axioms completedRejectsResume
#print axioms missingRejectsResume
#print axioms enabledRejectsResume
#print axioms pausedIsReachable
#print axioms resumedIsEnabled

end Scheduler
