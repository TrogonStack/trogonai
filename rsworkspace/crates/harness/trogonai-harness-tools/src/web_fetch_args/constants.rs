use trogonai_harness_contracts::ToolRisk;

/// What a `web_fetch` call risks.
///
/// One value says the same thing without the pair that means nothing.
pub const WEB_FETCH_RISK: ToolRisk = ToolRisk::ReadOnly;
