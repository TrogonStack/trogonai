pub(crate) const CALL_TOOL: u32 = 1;
pub(crate) const WRITE_CONSOLE: u32 = 2;
pub(crate) const LIST_SERVERS: u32 = 3;
pub(crate) const SEARCH_TOOLS: u32 = 4;
pub(crate) const DESCRIBE_TOOL: u32 = 5;

/// The host functions by name, which [`SETUP`] captures and deletes.
pub(crate) const HOST_FUNCTIONS: [(u32, &str, bool); 5] = [
    (CALL_TOOL, "__callTool", true),
    (WRITE_CONSOLE, "__writeConsole", false),
    (LIST_SERVERS, "__listServers", false),
    (SEARCH_TOOLS, "__searchTools", false),
    (DESCRIBE_TOOL, "__describeTool", false),
];

/// Builds `tools`, `mcp`, `lsp`, `console` and `performance` around the host functions
/// and leaves one entry, `__run`, which deletes itself when a run starts.
///
/// Everything else is inside one function, so neither the host functions nor
/// the builtins this captures are reachable from a program: it runs through
/// an indirect `eval`, in the global scope, and a top-level `const` here would
/// be visible to it.
///
/// The program text goes inside `(async () => {` on its first line, so `await`
/// and `return` work at its top level and a line number in an error is the
/// line the model wrote (as with the QuickJS component, only columns on that
/// first line are shifted). Its stack frames are renamed `eval_script`, the
/// name QuickJS gives them, and frames that are not the program's are dropped.
pub(crate) const SETUP: &str = r#"
(() => {
const g = globalThis;
const callTool = g.__callTool, writeConsole = g.__writeConsole, listServers = g.__listServers,
      searchTools = g.__searchTools, describeTool = g.__describeTool;
for (const k of ["__callTool", "__writeConsole", "__listServers", "__searchTools", "__describeTool"]) delete g[k];
const parse = JSON.parse, stringify = JSON.stringify, run = eval, now = Date.now;
const isInteger = Number.isInteger, freeze = Object.freeze, keys = Object.keys, isArray = Array.isArray;

// sfc32 over the seed's two halves, warmed up so nearby seeds diverge: the
// QuickJS component's generator, so one seed draws the same numbers in both.
const seed = (seedHigh, seedLow) => {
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
};

const call = async (name, args) => parse(await callTool(name, stringify(args)));
const text = (value, what) => {
  if (typeof value !== "string") throw new TypeError(what + " must be a string");
  return value;
};
const coordinate = (value, name) => {
  if (!isInteger(value) || value < 1) throw new TypeError("lsp " + name + " must be a whole number of 1 or more");
  return value;
};
const at = (operation) => async (path, lineNumber, symbol, options) => {
  const o = options === undefined ? {} : options;
  if (typeof o !== "object" || o === null) throw new TypeError("lsp options must be an object");
  const args = {
    operation,
    path: text(path, "lsp path"),
    line: coordinate(lineNumber, "line"),
    format: "json",
  };
  if (typeof symbol === "number") {
    if (o.occurrence !== undefined) throw new TypeError("lsp occurrence requires a symbol name");
    args.column = coordinate(symbol, "column");
  } else {
    args.symbol = text(symbol, "lsp symbol");
    if (o.occurrence !== undefined) args.occurrence = o.occurrence;
  }
  return call("lsp", args);
};
// A wrong method names the ones there are; a bare "not a function" would be
// answered with another guess. `then` and `toJSON` are asked for by the
// language itself, when a program awaits or returns the object.
const teaching = (name, methods, hint) => new Proxy(freeze(methods), {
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
// The core knows which tools a turn has, so every name goes to it, and a wrong
// one is answered with the ones there are. The prefix tells it a name was asked
// for here rather than through `mcp.call`.
const tools = new Proxy(freeze({}), {
  get: (target, key) => {
    if (key in target || typeof key === "symbol" || key === "then" || key === "toJSON") return target[key];
    return async (args) => {
      const given = args === undefined ? {} : args;
      if (typeof given !== "object" || given === null || isArray(given)) {
        throw new TypeError("tools." + key + " takes one object of arguments");
      }
      return call("tools." + key, given);
    };
  },
});
const details = ["name", "description", "schema"];
const mcp = teaching("mcp", {
  call: async (name, args) => {
    if (typeof name !== "string") throw new TypeError("mcp.call needs a tool name");
    return call(name, args === undefined ? {} : args);
  },
  servers: async () => parse(listServers()),
  search: async (query, options) => {
    const o = options === undefined ? {} : options;
    if (typeof o !== "object" || o === null) throw new TypeError("mcp.search options must be an object");
    const limit = o.limit === undefined ? 0 : o.limit;
    if (!(typeof limit === "number" && isInteger(limit) && limit >= 0 && limit <= 4294967295)) {
      throw new TypeError("mcp.search limit must be a whole number of zero or more");
    }
    const detail = o.detail === undefined ? "description" : o.detail;
    if (!details.includes(detail)) {
      throw new TypeError('mcp.search detail must be "name", "description" or "schema"');
    }
    return parse(searchTools(
      query === undefined ? "" : String(query),
      o.server === undefined || o.server === null ? null : String(o.server),
      limit,
      detail,
    ));
  },
  describe: async (name) => {
    if (typeof name !== "string") throw new TypeError("mcp.describe needs a tool name");
    return parse(describeTool(name));
  },
}, " Call a tool with mcp.call(name, args).");

// One printed value as a person reading the line expects it: strings as
// they are, errors with their stack, everything else as JSON when it has one.
const show = (value) => {
  if (typeof value === "string") return value;
  if (value instanceof Error) {
    const head = value.name + ": " + value.message;
    const stack = frames(value.stack);
    return stack.length > 0 ? head + "\n" + stack.trimEnd() : head;
  }
  try {
    const json = stringify(value);
    if (json !== undefined) return json;
  } catch (_) {
    // A cycle or a BigInt; fall back to the engine's own spelling.
  }
  return String(value);
};
// Every line crosses into the host, which keeps how the output began and how
// it ended, so the last lines a program printed are not lost.
const print = (prefix) => (...values) => {
  writeConsole(prefix + values.map(show).join(" "));
};
const console = freeze({
  log: print(""),
  info: print(""),
  debug: print(""),
  warn: print("warn: "),
  error: print("error: "),
});

// The program's own frames of `stack`, under the name QuickJS gives them.
const frames = (stack) => typeof stack !== "string" ? "" : stack
  .split("\n")
  .filter((frame) => frame.includes("<input>") && !frame.trimStart().startsWith("at <eval> ("))
  .map((frame) => frame.split("<input>").join("eval_script") + "\n")
  .join("");
// What the model is told about a throw: an error's message and the program's
// frames, as the QuickJS component tells it.
const failure = (thrown) => {
  if (thrown instanceof Error) {
    const stack = frames(thrown.stack);
    return stack.trim().length > 0 ? thrown.message + "\n" + stack : thrown.message;
  }
  return show(thrown);
};

// The result comes back tagged: "R" and the result's JSON, "I" for a result
// JSON has no spelling for, or "T" and what the program threw.
g.__run = (code, seedHigh, seedLow, startedAt) => {
  delete g.__run;
  seed(seedHigh, seedLow);
  g.tools = tools;
  g.mcp = mcp;
  g.lsp = lsp;
  g.console = console;
  g.performance = freeze({ timeOrigin: startedAt, now: () => now() - startedAt });
  let promise;
  try {
    promise = run("(async () => {" + code + "\n})()");
  } catch (thrown) {
    return "T" + failure(thrown);
  }
  return promise
    .then((value) => {
      const json = stringify(value === undefined ? null : value);
      return json === undefined ? "I" : "R" + json;
    })
    .catch((thrown) => "T" + failure(thrown));
};
})();
"#;

/// Messages are cut here: a thrown string can be arbitrarily large, and it is
/// read by the model.
pub(crate) const MAX_MESSAGE_BYTES: usize = 4 * 1024;

/// Fuel per [`Instance::step`]: how much a program runs between two checks
/// that its turn was cancelled or its time is up.
pub(crate) const SLICE_FUEL: u64 = 200_000;
