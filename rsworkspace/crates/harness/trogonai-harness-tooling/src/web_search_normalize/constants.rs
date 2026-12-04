/// What the model is told when two calls in one completion cannot be told apart.
pub(super) const DUPLICATE_IDENTITY: &str = "provider search tool identity is duplicated";

/// What the model is told when a provider-executed call's arguments are not one
/// complete JSON document.
pub(super) const MALFORMED_ARGUMENTS: &str = "provider search tool arguments are malformed";

/// What the model is told when the worker called something else.
pub(super) const UNEXPECTED_CALL: &str = "private worker returned an unexpected tool call";

/// What the model is told when the worker searched more than once.
pub(super) const MULTIPLE_CALLS: &str = "private worker returned multiple provider search calls";

/// What the model is told when the worker searched not at all.
pub(super) const NO_CALL: &str = "private worker returned no provider search call";

/// The stop reason the runtime writes when the worker stopped without saying why.
pub(super) const MISSING_FINISH: &str = "missing_provider_finish";

/// What a person is told when the worker stopped without saying why.
pub(super) const STOPPED_EARLY: &str = "private web search worker stopped before completion";

/// What a person is told when the worker said it failed.
pub(super) const REPORTED_FAILURE: &str = "private web search worker reported an unsuccessful completion";
