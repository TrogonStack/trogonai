use trogonai_harness_contracts::ToolRisk;

/// What a `web_search` call risks.
///
/// Read-only for the same reason `web_fetch` is: it is one enum where the
/// reference carries two predicates that can disagree.
pub const WEB_SEARCH_RISK: ToolRisk = ToolRisk::ReadOnly;

/// The shortest query worth sending to a search engine.
pub const MIN_QUERY_CHARACTERS: usize = 2;
