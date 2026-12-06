/// The number the question carries while it is being built for its label alone.
///
/// A prompt id is what an answer is matched back to, and nothing here is ever
/// shown or answered, so this question has no answer to be matched to.
pub(super) const UNASKED_REQUEST_ID: u64 = 0;
