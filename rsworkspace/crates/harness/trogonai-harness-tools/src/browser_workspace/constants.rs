/// What the browser build tells the model about the runtime around its shell.
///
/// The shell description says what one tool can do; this says what the whole embedded build
/// cannot.
pub const MODEL_CONTEXT: &str = concat!(
    "Runtime capabilities: this is the embedded browser version of trogonai, not locally installed trogonai. ",
    "Public web fetch, web search, and general outbound network access are unavailable. ",
    "Do not attempt curl, wget, package managers, raw sockets, or equivalent network workarounds through terminal commands. ",
    "If the user asks for external web content, explain this limitation immediately and say that locally installed trogonai provides the full tool suite. ",
    "When a browser workspace shell is advertised, use it only for the files and commands that workspace exposes.",
);
