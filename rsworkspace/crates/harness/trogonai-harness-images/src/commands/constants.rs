/// The topic every notice from this module carries.
pub(super) const TOPIC: &str = "images";

/// What the person is told when the draft has no room for a placeholder.
pub(super) const INPUT_FULL_NOTICE: &str = "input is full; image not attached";

/// The characters a typed path is stripped of before it is read as one.
pub(super) const TRIMMED: [char; 2] = [' ', '\t'];
