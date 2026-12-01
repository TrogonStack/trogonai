//! The engine code mode runs model-written programs in.
//!
//! QuickJS-NG, compiled to a component whose only imports beyond the WASI
//! basics libc needs are the host's tool calls, its tool catalogue and a line
//! of console output. There is no filesystem, network, timer or module
//! loader: a program can compute, print, ask the host to call a tool, and ask
//! what tools exist, and nothing else.
//!
//! Each run gets a fresh runtime, so nothing a program defines survives into
//! the next one.
//!
//! Tool calls are async imports. A call starts a host subtask and hands the
//! program a promise, so `Promise.all` over calls holds them all open at once.
//! The run loop drains the engine's job queue, starts any calls the program
//! asked for, tells the host it is blocked, and settles whichever call the
//! host answers first.

#[allow(
    unsafe_code,
    missing_docs,
    reason = "wit-bindgen generates the import glue undocumented"
)]
mod bindings {
    wit_bindgen::generate!({
        path: "../../wit/deps/trogonstack-trogonai-script-0.3.0",
        world: "script-sandbox",
    });
}

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use bindings::exports::trogonstack::trogonai_script::runner::{Guest, RunError};
use bindings::trogonstack::trogonai_script::host::{self, SearchDetail, ToolSearch};
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt as _, StreamExt as _};
use rquickjs::{
    CatchResultExt, CaughtError, Context, Ctx, Exception, Function, Persistent, Runtime, Value, promise::Promise,
};

/// One open tool call: its ticket and, once the host answers, the answer.
type OpenCall = Pin<Box<dyn Future<Output = (u32, Result<String, String>)>>>;

/// The calls a run has started and not yet settled.
#[derive(Default)]
struct OpenCalls {
    next_ticket: u32,
    started: FuturesUnordered<OpenCall>,
}

/// The program text is placed inside this, so `await` and `return` work at
/// its top level and its result arrives serialized.
///
/// The start shares the program's first line, so a line number in an error
/// is the line the model wrote; only columns on that first line are shifted.
/// The end starts on a line of its own so a program ending in a `//` comment
/// does not comment it out.
const WRAP_START: &str = "(async () => {";
const WRAP_END: &str = "\n})().then((value) => JSON.stringify(value === undefined ? null : value))";

/// Builds the three globals a program sees beyond the language itself:
/// `mcp`; `lsp`, which asks the session's language servers through the same
/// tool call a model would make; and `console`, whose lines go to the host.
///
/// Models print to check their work by habit, so `console` exists rather
/// than failing the program with a `ReferenceError` it must be retried for.
///
/// It is a function of the host's functions, so they are captured here and
/// never placed on the global scope: a program reaches the host only through
/// these methods. Whether `lsp` answers is the host's decision; without
/// language servers each method throws with the reason.
const PRELUDE: &str = r#"
(startCall, listServers, searchTools, describeTool, writeConsole, seedHigh, seedLow) => {
// Math.random from the run's seed rather than the engine's own, which QuickJS
// draws from the clock: a replay given the same seed draws the same numbers.
// sfc32 over the seed's two halves, warmed up so nearby seeds diverge. Not
// for anything that must be unpredictable; nothing here is.
{
  let a = seedLow >>> 0, b = seedHigh >>> 0, c = (seedLow ^ 0x9e3779b9) >>> 0, d = (seedHigh ^ 0x85ebca6b) >>> 0;
  const next = () => {
    const t = (((a + b) >>> 0) + d) >>> 0;
    d = (d + 1) >>> 0;
    a = b ^ (b >>> 9);
    b = (c + (c << 3)) >>> 0;
    c = ((c << 21) | (c >>> 11)) >>> 0;
    c = (c + t) >>> 0;
    return t;
  };
  for (let i = 0; i < 16; i++) next();
  Math.random = () => next() / 4294967296;
}
const keys = Object.keys;
const open = new Map();
const call = (name, args) => new Promise((resolve, reject) => {
  open.set(startCall(name, JSON.stringify(args)), { resolve, reject });
});
// Settles one open call. Kept out of the global scope: only the run loop
// holds it, so a program cannot answer its own calls.
const settle = (ticket, ok, text) => {
  const waiter = open.get(ticket);
  open.delete(ticket);
  if (waiter === undefined) return;
  if (ok) {
    try { waiter.resolve(JSON.parse(text)); } catch (e) { waiter.reject(e); }
  } else {
    waiter.reject(new Error(text));
  }
};
const text = (value, what) => {
  if (typeof value !== "string") throw new TypeError(what + " must be a string");
  return value;
};
const line = (value) => {
  if (!Number.isInteger(value) || value < 1) throw new TypeError("lsp line must be a whole number of 1 or more");
  return value;
};
const at = (operation) => async (path, lineNumber, symbol, options) => {
  const o = options === undefined ? {} : options;
  if (typeof o !== "object" || o === null) throw new TypeError("lsp options must be an object");
  const args = {
    operation,
    path: text(path, "lsp path"),
    line: line(lineNumber),
    symbol: text(symbol, "lsp symbol"),
    format: "json",
  };
  if (o.occurrence !== undefined) args.occurrence = o.occurrence;
  return call("lsp", args);
};
// A wrong method names the ones there are; a bare "not a function" would be
// answered with another guess. `then` and `toJSON` are asked for by the
// language itself, when a program awaits or returns the object.
const teaching = (name, methods, hint) => new Proxy(Object.freeze(methods), {
  get: (target, key) => {
    if (key in target || typeof key === "symbol" || key === "then" || key === "toJSON") return target[key];
    throw new TypeError(name + "." + key + " does not exist; " + name + " has " + keys(target).join(", ") + "." + hint);
  },
});
const lsp = teaching("lsp", {
  diagnostics: async (path) => call("lsp", { operation: "diagnostics", path: text(path, "lsp path"), format: "json" }),
  definition: at("definition"),
  references: at("references"),
  hover: at("hover"),
  documentSymbols: async (path) => call("lsp", { operation: "document_symbols", path: text(path, "lsp path"), format: "json" }),
  workspaceSymbols: async (query) => call("lsp", { operation: "workspace_symbols", query: text(query, "lsp query"), format: "json" }),
}, "");
const mcp = teaching("mcp", {
  call: async (name, args) => {
    if (typeof name !== "string") throw new TypeError("mcp.call needs a tool name");
    return call(name, args === undefined ? {} : args);
  },
  servers: async () => JSON.parse(listServers()),
  search: async (query, options) => {
    const o = options === undefined ? {} : options;
    if (typeof o !== "object" || o === null) throw new TypeError("mcp.search options must be an object");
    return JSON.parse(searchTools(
      query === undefined ? "" : String(query),
      o.server === undefined ? null : o.server,
      o.limit === undefined ? 0 : o.limit,
      o.detail === undefined ? "description" : o.detail,
    ));
  },
  describe: async (name) => {
    if (typeof name !== "string") throw new TypeError("mcp.describe needs a tool name");
    return JSON.parse(describeTool(name));
  },
}, " Call a tool with mcp.call(name, args).");
// One printed value as a person reading the line expects it: strings as
// they are, errors with their stack, everything else as JSON when it has one.
const show = (value) => {
  if (typeof value === "string") return value;
  if (value instanceof Error) {
    const head = value.name + ": " + value.message;
    return typeof value.stack === "string" && value.stack.length > 0 ? head + "\n" + value.stack.trimEnd() : head;
  }
  try {
    const json = JSON.stringify(value);
    if (json !== undefined) return json;
  } catch (_) {
    // A cycle or a BigInt; fall back to the engine's own spelling.
  }
  return String(value);
};
const print = (prefix) => (...values) => {
  writeConsole(prefix + values.map(show).join(" "));
};
const console = Object.freeze({
  log: print(""),
  info: print(""),
  debug: print(""),
  warn: print("warn: "),
  error: print("error: "),
});
return Object.freeze({ mcp, lsp, console, settle });
}
"#;

/// Messages are cut here: a thrown string can be arbitrarily large, and it is
/// read by the model.
const MAX_MESSAGE_BYTES: usize = 4 * 1024;

/// Most console bytes sent to the host for one run. The host keeps the same
/// amount (`ScriptConsole::MAX_BYTES`); stopping here as well keeps a program
/// that prints in a loop from crossing into the host on every iteration.
const MAX_CONSOLE_BYTES: usize = 4 * 1024;

/// The line sent once when the program prints past [`MAX_CONSOLE_BYTES`]. It
/// matches the host's (`ScriptConsole::TRUNCATED`), so a bound reached here
/// and one reached there read the same.
const CONSOLE_TRUNCATED: &str = "[console output truncated]";

/// The stack frame QuickJS reports for the wrapper's own call of the
/// program. It names a line the model did not write, so it is dropped.
const WRAPPER_FRAME: &str = "at <eval> (eval_script:";

struct Sandbox;

impl Guest for Sandbox {
    async fn run(code: String, memory_bytes: u64, seed: u64) -> Result<String, RunError> {
        let runtime = Runtime::new().map_err(|error| RunError::Threw(error.to_string()))?;
        runtime.set_memory_limit(usize::try_from(memory_bytes).unwrap_or(usize::MAX));
        let context = Context::full(&runtime).map_err(|error| RunError::Threw(error.to_string()))?;
        let calls = Rc::new(RefCell::new(OpenCalls::default()));
        let (promise, settle) = context.with(|ctx| start(&ctx, &code, seed, &calls))?;
        loop {
            if let Some(result) = context.with(|ctx| finished(&ctx, &promise))? {
                // Dropping `calls` here abandons any call the program stopped
                // waiting for, which tells the host its answer is unwanted.
                return result;
            }
            let mut open = std::mem::take(&mut calls.borrow_mut().started);
            // Polling once starts every call the program asked for since the
            // last turn, so the host has them all before hearing it is blocked.
            let answered = match open.next().now_or_never() {
                Some(Some(answered)) => answered,
                Some(None) => {
                    return Err(RunError::Threw(
                        "the program is waiting on something that will never finish".to_owned(),
                    ));
                }
                None => {
                    host::blocked();
                    match open.next().await {
                        Some(answered) => answered,
                        None => unreachable!("a set that was not empty yielded nothing"),
                    }
                }
            };
            calls.borrow_mut().started.extend(open);
            context.with(|ctx| deliver(&ctx, &settle, answered))?;
        }
    }
}

/// Installs the globals and starts the program, returning its result promise
/// and the function that settles its calls.
fn start(
    ctx: &Ctx<'_>,
    code: &str,
    seed: u64,
    calls: &Rc<RefCell<OpenCalls>>,
) -> Result<(Persistent<Promise<'static>>, Persistent<Function<'static>>), RunError> {
    let settle = install(ctx, seed, calls)
        .catch(ctx)
        .map_err(|caught| failure(&caught))?;
    let wrapped = format!("{WRAP_START}{code}{WRAP_END}");
    let promise: Promise = ctx.eval(wrapped).catch(ctx).map_err(|caught| failure(&caught))?;
    Ok((Persistent::save(ctx, promise), Persistent::save(ctx, settle)))
}

/// Runs every job the engine has queued, then says how the program ended, or
/// `None` while it is still waiting on a call.
fn finished(
    ctx: &Ctx<'_>,
    promise: &Persistent<Promise<'static>>,
) -> Result<Option<Result<String, RunError>>, RunError> {
    while ctx.execute_pending_job() {}
    let promise = promise
        .clone()
        .restore(ctx)
        .map_err(|error| RunError::Threw(error.to_string()))?;
    let Some(result) = promise.result::<Value>() else {
        return Ok(None);
    };
    let value = match result.catch(ctx) {
        Ok(value) => value,
        Err(caught) => return Ok(Some(Err(failure(&caught)))),
    };
    // JSON.stringify answers undefined for a function or a symbol, and throws
    // for a BigInt or a cycle; both mean the result is not JSON.
    Ok(Some(
        value
            .as_string()
            .and_then(|text| text.to_string().ok())
            .ok_or(RunError::InvalidResult),
    ))
}

/// Settles one open call with the host's answer.
fn deliver(
    ctx: &Ctx<'_>,
    settle: &Persistent<Function<'static>>,
    (ticket, answer): (u32, Result<String, String>),
) -> Result<(), RunError> {
    let settle = settle
        .clone()
        .restore(ctx)
        .map_err(|error| RunError::Threw(error.to_string()))?;
    let (ok, text) = match answer {
        Ok(json) => (true, json),
        Err(message) => (false, message),
    };
    settle
        .call::<_, ()>((ticket, ok, text))
        .catch(ctx)
        .map_err(|caught| failure(&caught))
}

/// Sets `mcp` and `lsp`, built by [`PRELUDE`] around the host's functions,
/// and returns the function that settles a call.
fn install<'js>(ctx: &Ctx<'js>, seed: u64, calls: &Rc<RefCell<OpenCalls>>) -> rquickjs::Result<Function<'js>> {
    let calls = Rc::clone(calls);
    let start_call = Function::new(
        ctx.clone(),
        move |name: String, arguments_json: String| -> rquickjs::Result<u32> {
            let mut calls = calls.borrow_mut();
            let ticket = calls.next_ticket;
            calls.next_ticket = calls.next_ticket.wrapping_add(1);
            calls.started.push(Box::pin(async move {
                (ticket, host::call_tool(name, arguments_json).await)
            }));
            Ok(ticket)
        },
    )?;
    let list_servers = Function::new(ctx.clone(), |ctx: Ctx<'_>| answered(&ctx, host::list_servers()))?;
    let search_tools = Function::new(
        ctx.clone(),
        |ctx: Ctx<'_>, query: String, server: Option<String>, limit: f64, detail: String| {
            let detail = match detail.as_str() {
                "name" => SearchDetail::Name,
                "description" => SearchDetail::Description,
                "schema" => SearchDetail::Schema,
                _ => {
                    return Err(Exception::throw_type(
                        &ctx,
                        "mcp.search detail must be \"name\", \"description\" or \"schema\"",
                    ));
                }
            };
            if !(limit >= 0.0 && limit.fract() == 0.0 && limit <= f64::from(u32::MAX)) {
                return Err(Exception::throw_type(
                    &ctx,
                    "mcp.search limit must be a whole number of zero or more",
                ));
            }
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "checked above to be a whole number within u32"
            )]
            let limit = limit as u32;
            answered(
                &ctx,
                host::search_tools(&ToolSearch {
                    query,
                    server,
                    limit,
                    detail,
                }),
            )
        },
    )?;
    let describe_tool = Function::new(ctx.clone(), |ctx: Ctx<'_>, name: String| {
        answered(&ctx, host::describe_tool(&name))
    })?;
    let console_sent = Cell::new(0_usize);
    let write_console = Function::new(ctx.clone(), move |line: String| {
        write_console_line(&console_sent, line);
    })?;
    let build: Function = ctx.eval(PRELUDE)?;
    let globals: rquickjs::Object = build.call((
        start_call,
        list_servers,
        search_tools,
        describe_tool,
        write_console,
        // A JavaScript number holds 53 bits, so the seed crosses as halves.
        seed_half(seed >> 32),
        seed_half(seed),
    ))?;
    let mcp: Value = globals.get("mcp")?;
    let lsp: Value = globals.get("lsp")?;
    let console: Value = globals.get("console")?;
    let settle: Function = globals.get("settle")?;
    ctx.globals().set("mcp", mcp)?;
    ctx.globals().set("lsp", lsp)?;
    ctx.globals().set("console", console)?;
    Ok(settle)
}

/// Sends one printed line to the host while the run is within
/// [`MAX_CONSOLE_BYTES`], and then, once, the line saying the rest was not
/// sent. `sent` counts what this run has sent so far.
///
/// A line that does not fit is not sent at all, since a line cut short reads
/// as one the program printed; only a first line is cut, so that a program
/// whose one line is too long still shows something.
fn write_console_line(sent: &Cell<usize>, line: String) {
    let so_far = sent.get();
    if so_far >= MAX_CONSOLE_BYTES {
        return;
    }
    // Each line costs its bytes and the newline the host ends it with, and
    // room is kept for the notice line.
    let cost = line.len() + 1;
    let room = MAX_CONSOLE_BYTES - CONSOLE_TRUNCATED.len() - 1;
    if so_far + cost <= room {
        sent.set(so_far + cost);
        host::write_console(&line);
        return;
    }
    if so_far == 0 {
        let mut end = room.saturating_sub(1).min(line.len());
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        if end > 0 {
            host::write_console(&line[..end]);
        }
    }
    host::write_console(CONSOLE_TRUNCATED);
    sent.set(MAX_CONSOLE_BYTES);
}

/// The low 32 bits of `bits`, exactly representable as a JavaScript number.
fn seed_half(bits: u64) -> f64 {
    f64::from(u32::try_from(bits & 0xffff_ffff).unwrap_or(u32::MAX))
}

/// A host answer as a JavaScript value, or its refusal as an exception the
/// program can catch.
fn answered(ctx: &Ctx<'_>, answer: Result<String, String>) -> rquickjs::Result<String> {
    answer.map_err(|message| Exception::throw_message(ctx, &message))
}

/// What the model is told about an exception, cut to a readable size.
fn failure(caught: &CaughtError<'_>) -> RunError {
    let text = match caught {
        CaughtError::Exception(exception) => {
            let message = exception.message().unwrap_or_default();
            if message.contains("out of memory") {
                return RunError::OutOfMemory;
            }
            match exception.stack().map(|stack| without_wrapper_frame(&stack)) {
                Some(stack) if !stack.trim().is_empty() => format!("{message}\n{stack}"),
                _ => message,
            }
        }
        CaughtError::Value(value) => value
            .as_string()
            .and_then(|text| text.to_string().ok())
            .unwrap_or_else(|| format!("{value:?}")),
        CaughtError::Error(error) => {
            let text = error.to_string();
            if text.contains("out of memory") {
                return RunError::OutOfMemory;
            }
            text
        }
    };
    RunError::Threw(truncate(text))
}

/// `stack` without the frame of the wrapper's own call, which names a line
/// past the end of the program and would send the model looking for code it
/// did not write.
fn without_wrapper_frame(stack: &str) -> String {
    stack
        .lines()
        .filter(|frame| !frame.trim_start().starts_with(WRAPPER_FRAME))
        .map(|frame| format!("{frame}\n"))
        .collect()
}

fn truncate(mut text: String) -> String {
    if text.len() > MAX_MESSAGE_BYTES {
        let mut end = MAX_MESSAGE_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("...");
    }
    text
}

#[allow(unsafe_code, reason = "the export macro generates the canonical ABI glue")]
mod export {
    use super::Sandbox;

    crate::bindings::export!(Sandbox with_types_in crate::bindings);
}
