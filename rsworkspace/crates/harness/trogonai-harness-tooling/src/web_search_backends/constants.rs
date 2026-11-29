/// What the model is told the search tool is for.
pub const WEB_SEARCH_SYSTEM_PROMPT: &str =
    "Research the user's query with the web_search tool and preserve sources for citation.";

/// The environment variable that pins one backend.
pub const BACKEND_ENV: &str = "TROGONAI_AGENT_WEB_SEARCH_BACKEND";

/// What the gateway registers Exa's search under.
pub const EXA_SEARCH: &str = "ai_gateway_exa_search";

/// What the gateway registers Perplexity's search under.
pub const PERPLEXITY_SEARCH: &str = "ai_gateway_perplexity_search";

/// What the gateway registers Parallel's search under.
pub const PARALLEL_SEARCH: &str = "ai_gateway_parallel_search";
