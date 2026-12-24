/// How long a key may get before further typing changes nothing.
///
/// Not a guess at what a provider issues, which is far shorter. It is the point
/// past which the input is no longer somebody typing a key, and the field stops
/// growing rather than letting a stuck terminal fill memory with it.
pub const MAX_API_KEY_ENTRY_BYTES: usize = 8 * 1024;

/// How many characters of masking a field of any length is shown as.
///
/// The mask stops before the key does, so the length of what was typed is not
/// readable off the screen once it passes this.
pub const MAX_API_KEY_MASK_GLYPHS: usize = 32;

/// How many characters of masking a manual sign-in code is shown as.
pub const MAX_MANUAL_CODE_MASK_GLYPHS: usize = 32;

/// How long a manual sign-in code may get before further typing changes nothing.
pub const MAX_MANUAL_CODE_BYTES: usize = 4096;
