/// Longest program accepted, in bytes. A program this size is already far more
/// than chaining a few calls needs, and the model pays for every byte of it.
pub const MAX_PROGRAM_BYTES: usize = 32 * 1024;

/// How the description starts, whatever the session offers.
///
/// Every description a session can be given stays under
/// [`trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES`], because a
/// provider is sent no more than that: a longer one arrives cut off
/// mid-sentence, and what it loses is whatever was said last. The calls a
/// program can make are listed on the `code` argument, which is where a model is
/// looking when it writes one.
pub(super) const LEAD: &str = "Run a short JavaScript program that calls tools and returns only what you keep. Use it when a task needs several calls, or only part of a large result; intermediate results never enter the conversation. The program body runs inside an async function: `await` each call, independent ones together with `Promise.all` so they run side by side, and `return` a JSON-serializable value.";

pub(super) const REACHES_MCP: &str = " MCP tools are called with `await mcp.call(\"mcp_server_tool\", { ...arguments })`, which returns the parsed result; find them inside the program, not by loading their schemas first.";

/// What a session is told whose callable built-ins all read.
pub(super) const REACHES_TOOLS: &str =
    " Read-only built-ins are called with `await tools.<name>({ ...arguments })`, returning their text.";

/// What a session is told that also offers its programs a tool that changes
/// files. Never said otherwise: a model told it can edit writes programs that
/// only fail.
pub(super) const REACHES_CHANGES: &str = " Built-ins are called with `await tools.<name>({ ...arguments })`. Some change files; each change is approved as a direct one is.";

/// What a session is told of its built-ins when one of them runs commands. The
/// forms that say so are shorter ones: with every object a session can have,
/// the longer ones already fill what a provider is sent.
pub(super) const REACHES_BUILT_INS: &str = " Built-ins are called with `await tools.<name>({ ...arguments })`.";

/// Followed when some of those also change files.
pub(super) const REACHES_CHANGES_TOO: &str = " Some change files; each change is approved as a direct one is.";

pub(super) const REACHES_COMMANDS: &str = " One runs shell commands, each approved as a direct one is.";

pub(super) const REACHES_MCP_SHORT: &str =
    " MCP tools are called with `await mcp.call(\"mcp_server_tool\", { ...arguments })`; find them inside the program.";

pub(super) const REACHES_LSP: &str = " Language servers answer `await lsp.references(...)` and the other lsp calls.";

/// What a session with nothing but MCP is told, so its programs do not try the
/// built-in tools the model has beside this one.
pub(super) const ONLY_MCP: &str =
    " Only MCP tools can be called, not built-in tools; the code argument lists the lookups.";

pub(super) const LISTED: &str = " No other built-in can be called; the code argument lists the calls.";

pub(super) const TAIL: &str = " A call that needs approval is asked about as a direct call would be; a refused or failed one throws a reason the program can catch. There is no require, fetch, process, filesystem or timer.";

pub(super) const CODE_LEAD: &str = "JavaScript function body; `return` the result.";

/// The lookups a program finds MCP tools with, said where the program is written.
pub(super) const CODE_MCP: &str = " Call MCP tools with `await mcp.call(name, args)`; bad arguments throw with the tool's schema. To find tools, `await mcp.servers()` lists servers, `await mcp.search(\"words\", { server, limit, detail })` finds tools (detail is \"name\", \"description\" or \"schema\"), and `await mcp.describe(name)` returns one with its input schema. If this host cannot answer those lookups they throw, and capability_search finds tools instead.";

/// Followed by the names, or by nothing when they do not fit.
pub(super) const CODE_TOOLS: &str = " Call a built-in tool as `const text = await tools.<name>({ ...arguments })`, with the arguments it takes directly";

pub(super) const CODE_TOOLS_UNNAMED: &str = "; a wrong name throws with the ones there are.";

pub(super) const CODE_LSP: &str = " The lsp calls: `await lsp.references(path, line, symbol, { occurrence })`, `lsp.definition(...)` and `lsp.hover(...)`, `lsp.diagnostics(path)`, `lsp.documentSymbols(path)` and `lsp.workspaceSymbols(query)`; each returns JSON (locations with path, line, column and text; symbols with name, kind and place).";

/// The same calls, for a session that is also told how to run a command.
pub(super) const CODE_MCP_SHORT: &str = " Call MCP tools with `await mcp.call(name, args)`; bad arguments throw with the tool's schema. Find them with `await mcp.servers()`, `await mcp.search(\"words\", { server, limit, detail })` (detail is \"name\", \"description\" or \"schema\") and `await mcp.describe(name)`. Where those throw, capability_search finds tools instead.";

pub(super) const CODE_LSP_SHORT: &str = " `await lsp.references(path, line, symbol, { occurrence })`, `lsp.definition(...)`, `lsp.hover(...)`, `lsp.diagnostics(path)`, `lsp.documentSymbols(path)` and `lsp.workspaceSymbols(query)` return JSON.";

pub(super) const CODE_LSP_POSITION: &str = " `await lsp.references(path, line, column)`, `lsp.definition(...)`, `lsp.hover(...)`, `lsp.diagnostics(path)`, `lsp.documentSymbols(path)` and `lsp.workspaceSymbols(query)` return JSON. Lines and columns start at 1.";

/// What a command answers, after `tools.<name>({ command })`. It says the order
/// too: a model that starts commands together expects them to overlap.
pub(super) const CODE_COMMANDS: &str = " waits for the command to end and returns { exitCode, output, truncated }: a non-zero exit does not throw, a refusal or a timeout does. Commands and file changes run one at a time, in the order asked.";

pub(super) const CODE_TAIL: &str = " `console.log` lines are shown after the result.";

pub(super) const UNAVAILABLE: &str = "run_script needs a script sandbox, which this host does not have.";

/// The name `lsp` calls go out under. A program reaches it through its own
/// `lsp` object, so it is taught apart from `tools`.
pub(super) const LSP: &str = "lsp";
