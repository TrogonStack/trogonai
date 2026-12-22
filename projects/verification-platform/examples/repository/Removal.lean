inductive Schedule where
  | paused
  | deleted

def canResume : Schedule → Bool
  | .paused => true
  | .deleted => false

theorem removalPreventsResume : canResume .deleted = false := by decide
