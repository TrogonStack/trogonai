/// The one model that reads who is asking out of the request body.
///
/// It is the same string as [`DEFAULT_MODEL`], and that is a coincidence rather
/// than a relationship: one is the model the runtime picks when nothing says otherwise,
/// this is the model whose provider wants to be told the product name. Changing
/// either should not move the other.
///
/// [`DEFAULT_MODEL`]: crate::provider::DEFAULT_MODEL
pub const IDENTIFIED_MODEL: &str = "zai/glm-5.2";
