// Runs one model-written program for the invoke-recursion experiment.
//
// The driver writes one request line: the program, and, in the invoke arm,
// the Session's value store and history. The program runs in a fresh vm
// context, as each mcp_run_script run starts from a fresh snapshot. A call to
// `invoke` writes a request line and waits for the driver's answer line,
// which the driver produces by running a child agent. The last line is the
// outcome: the program's result, what it printed, and the store as it left it.
//
// vm is not a security boundary. This is an experiment harness for programs
// a model writes against a synthetic workload, not a sandbox for real tools.
'use strict';

const readline = require('node:readline');
const vm = require('node:vm');

const MAX_CONSOLE_BYTES = 4000;

const pending = new Map();
let started = false;
let answered = 0;

function send(message) {
  process.stdout.write(`${JSON.stringify(message)}\n`);
}

// Tells the driver the program has handed control back. setImmediate runs
// only once the program's code and its microtasks have stopped, so a program
// that keeps running never sends this, and the driver's watchdog stops it.
// `after` says how many answers the program had seen, so the driver can tell
// a stale line from a current one.
function yielded() {
  const after = answered;
  setImmediate(() => send({ type: 'idle', after }));
}

// Builds a value inside the program's realm, so its prototypes are the ones
// the program sees and nothing from this realm leaks in.
function inContext(context, value, freeze) {
  context.__incoming = JSON.stringify(value);
  const build = freeze
    ? '(function freeze(o) { Object.freeze(o); for (const k of Object.keys(o)) { if (o[k] && typeof o[k] === "object") freeze(o[k]); } return o; })(JSON.parse(__incoming))'
    : 'JSON.parse(__incoming)';
  const built = vm.runInContext(build, context);
  delete context.__incoming;
  return built;
}

function describe(error) {
  if (error && typeof error === 'object' && 'message' in error) {
    return `${error.name || 'Error'}: ${error.message}`;
  }
  return String(error);
}

async function run(request) {
  const printed = [];
  let printedBytes = 0;
  const context = vm.createContext({});
  context.console = {
    log: (...parts) => {
      const line = parts.map((p) => (typeof p === 'string' ? p : JSON.stringify(p))).join(' ');
      if (printedBytes < MAX_CONSOLE_BYTES) {
        printed.push(line.slice(0, MAX_CONSOLE_BYTES - printedBytes));
        printedBytes += line.length;
      }
    },
  };
  if (request.store !== undefined) {
    context.store = inContext(context, request.store, false);
  }
  if (request.history !== undefined) {
    Object.defineProperty(context, 'history', {
      value: inContext(context, request.history, true),
      writable: false,
      enumerable: true,
    });
  }
  if (request.invoke) {
    let next = 0;
    Object.defineProperty(context, 'invoke', {
      writable: false,
      enumerable: true,
      value: (prompt, inputs) => {
        if (typeof prompt !== 'string' || prompt.trim() === '') {
          return Promise.reject(new TypeError('invoke(prompt, inputs): prompt must be a non-empty string'));
        }
        const id = next++;
        // Inputs cross to the child as JSON, as recorded content would.
        const json = inputs === undefined ? null : JSON.parse(JSON.stringify(inputs));
        send({ type: 'invoke', id, prompt, inputs: json });
        yielded();
        return new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
      },
    });
  }

  const outcome = { type: 'done', result: null, console: printed, error: null };
  try {
    const program = new vm.Script(`(async () => {\n${request.code}\n})()`, { filename: 'program.js' });
    const value = await program.runInContext(context, { timeout: request.sync_ms || 2000 });
    // Serializing runs program code (a toJSON), so it runs in the program's
    // realm under the same timeout.
    context.__result = value;
    const json = vm.runInContext('JSON.stringify(__result)', context, { timeout: request.sync_ms || 2000 });
    delete context.__result;
    outcome.result = json === undefined ? null : JSON.parse(json);
  } catch (error) {
    outcome.error = describe(error);
  }
  if (request.store !== undefined) {
    // The store is whatever the global `store` holds when the program ends.
    // Serializing it runs program code (a toJSON), so it gets the same
    // timeout, and a store that cannot be serialized is refused, not fatal.
    let saved;
    try {
      saved = vm.runInContext('JSON.stringify(typeof store === "undefined" ? {} : store)', context, {
        timeout: request.sync_ms || 2000,
      });
    } catch (error) {
      outcome.store_error = `store could not be saved: ${describe(error)}; nothing was saved`;
    }
    if (!outcome.store_error) {
      if (typeof saved !== 'string') {
        outcome.store_error = 'store must stay a JSON value; nothing was saved';
      } else if (Buffer.byteLength(saved) > request.store_cap) {
        outcome.store_error = `store is ${Buffer.byteLength(saved)} bytes, over the cap of ${request.store_cap}; nothing was saved`;
      } else {
        outcome.store = JSON.parse(saved);
      }
    }
  }
  // Exit only once the line is flushed: a pipe takes a large outcome in
  // several writes, and exiting early would cut it off.
  process.stdout.write(`${JSON.stringify(outcome)}\n`, () => process.exit(0));
}

readline.createInterface({ input: process.stdin }).on('line', (line) => {
  const message = JSON.parse(line);
  if (!started) {
    started = true;
    run(message);
    return;
  }
  const waiting = pending.get(message.id);
  if (!waiting) {
    return;
  }
  pending.delete(message.id);
  answered += 1;
  yielded();
  if (message.error != null) {
    waiting.reject(new Error(message.error));
  } else {
    waiting.resolve(message.value);
  }
});
