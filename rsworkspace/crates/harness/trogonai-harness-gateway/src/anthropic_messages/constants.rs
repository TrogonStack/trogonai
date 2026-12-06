/// What the API says when a thinking block sent back to it fails any check.
/// The prefix-mismatch, bad-signature and edited-block refusals all carry one
/// of these.
pub(super) const REFUSED_THINKING_NEEDLES: [&str; 2] = [
    "Invalid `signature` in `thinking` block",
    "blocks in the latest assistant message cannot be modified",
];

/// The API reports an empty balance as an invalid request, not as the
/// billing error its reference names.
pub(super) const NO_CREDIT_NEEDLE: &str = "credit balance is too low";
