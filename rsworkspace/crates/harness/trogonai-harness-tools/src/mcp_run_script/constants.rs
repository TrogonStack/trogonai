/// The name the tool is advertised under.
pub const MCP_RUN_SCRIPT: &str = "mcp_run_script";

/// Longest program accepted, in bytes. A program this size is already far more
/// than chaining a few calls needs, and the model pays for every byte of it.
pub const MAX_PROGRAM_BYTES: usize = 32 * 1024;

/// What the model is told the tool is for.
///
/// Kept under [`trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES`] in
/// both of its forms, because a provider is sent no more than that: a longer
/// one arrives cut off mid-sentence, and what it loses is whatever was said
/// last. The calls a program can make are listed on the `code` argument, which
/// is where a model is looking when it writes one.
pub(super) const DESCRIPTION: &str = "Run a short JavaScript program that calls configured MCP tools and returns only what you keep. Use it when a task needs several MCP calls, or a large MCP result you only need part of; intermediate results never enter the conversation. The program body runs inside an async function: call tools with `await mcp.call(\"mcp__server__tool\", { ...arguments })`, which returns the parsed result or throws if the call is refused or fails, and `return` a JSON-serializable value. Await independent calls together with `Promise.all` so they can run side by side. Find tools inside the program instead of loading their schemas first; the code argument lists the lookups. Only MCP tools can be called, not built-in tools. A call that needs approval is asked about just as a direct call would be; if it is declined, or nobody can answer, `mcp.call` throws with the reason, which the program can catch. There is no require, fetch, process, filesystem or timer.";

/// What replaces the built-in refusal sentence when the session has language
/// servers, which a program may ask through `lsp.*`.
pub(super) const ONLY_MCP: &str = "Only MCP tools can be called, not built-in tools.";

pub(super) const WITH_LSP: &str = "Of the built-in tools, only lsp can be called, as `await lsp.references(...)` and the other calls the code argument lists.";

/// The lookups a program finds tools with, said where the program is written.
pub(super) const CODE_DESCRIPTION: &str = "JavaScript function body. Call tools with `await mcp.call(name, args)` and `return` the result. To find tools, `await mcp.servers()` lists servers, `await mcp.search(\"words\", { server, limit, detail })` finds tools (detail is \"name\", \"description\" or \"schema\"), and `await mcp.describe(name)` returns one tool with its input schema; none of that enters the conversation. A call with bad arguments throws with the tool's schema, so the program can correct it. If this host cannot answer those lookups they throw, and capability_search finds tools instead. `console.log` lines are shown after the result.";

/// The `lsp` calls, added to [`CODE_DESCRIPTION`] for a session with language
/// servers.
pub(super) const CODE_WITH_LSP: &str = " The lsp calls: `await lsp.references(path, line, symbol, { occurrence })`, `lsp.definition(...)` and `lsp.hover(...)` take the same arguments as the lsp tool; `lsp.diagnostics(path)`, `lsp.documentSymbols(path)` and `lsp.workspaceSymbols(query)` too. Each returns JSON (locations with path, line, column and the line's text; symbols with name, kind and place) or throws with the reason.";

pub(super) const UNAVAILABLE: &str = "mcp_run_script needs a script sandbox, which this host does not have.";
