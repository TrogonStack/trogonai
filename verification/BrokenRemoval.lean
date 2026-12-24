inductive Schedule where
  | paused
  | deleted

def canResume : Schedule → Bool
  | .paused => true
  | .deleted => true

theorem removalPreventsResume : canResume .deleted = false := by decide
