/// Most images the conservative fallback admits in one request.
///
/// The same number as the most images one tool result may carry, which is
/// the floor of every vendor count in the image-limit table.
pub(super) const FALLBACK_MAX_IMAGES_PER_REQUEST: usize = 8;

/// The id of the profile a model no built-in row names resolves to.
pub(super) const DEFAULT_PROFILE_ID: &str = "default";

/// The only model whose provider reads who is asking out of the request body.
///
/// It is the same string as the gateway's default model, and that is a
/// coincidence rather than a relationship: one is the model the runtime picks
/// when nothing says otherwise, this is the model whose provider wants to be
/// told the product name. Changing either should not move the other.
pub(super) const REQUEST_USER_AGENT_MODEL: &str = "zai/glm-5.2";

/// The id of [`REQUEST_USER_AGENT_MODEL`]'s own profile.
pub(super) const REQUEST_USER_AGENT_PROFILE_ID: &str = "model/zai/glm-5.2";
