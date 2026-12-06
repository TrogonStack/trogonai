/// How many refusals the wallet had issued when a funding call began, so a later clear can tell whether a newer
/// refusal arrived in between.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct FundingGeneration(pub(crate) u64);
