/// The largest body the runtime will turn into text for the model.
///
/// A page over this size is not converted at all rather than converted in part, because half a
/// document answers the wrong question.
pub const MAX_CONVERTED_CONTENT_BYTES: usize = 10 * 1024 * 1024;
