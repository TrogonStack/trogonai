# Harness behavior decisions

The harness preserves explicit behavioral contracts across refactors. This page
records the policy boundaries that should guide changes; detailed format and
protocol contracts live in [the reference pages](/reference/harness/documentation-map#reference).

## Compatibility identifiers

The primary executable is `trogonai-agent`; `trogonai` remains a compatibility entry
point. Published wire identifiers keep their existing names and versions.

Application environment controls use `TROGONAI_AGENT_*`, the default profile is
`~/.trogonai-agent`, and workspace settings live in `.trogonai-agent.json`.
Retired environment names and default paths are not consulted. An explicitly
selected profile may have any directory name; selection does not migrate or
remove existing data. Child commands receive `AI_AGENT=trogonai-agent`.

## Permission and tool failures

An unresolved approval request denies the call. Unknown tools, invalid arguments,
and denied calls produce results the model can act on. Filesystem rules apply
to resolved targets, and a stale staged mutation cannot be silently replaced by
a new change after approval.

## Anthropic Messages providers

A required or named tool call is sent as an automatic choice and enforced when
the answer arrives. Current models refuse a forced choice, and the permission
reviewer depends on a required call.

A refusal ends the turn with the provider's stated category. The runtime does
not ask for a fallback model: which model answers is the person's choice.

Saved thinking is sent back with its signatures. Because the runtime edits
history, a request asks the provider to drop thinking it can no longer verify
instead of failing, and a turn that is still refused is sent once more with no
saved thinking. Losing thinking is preferred to failing a turn.

See [the protocol reference](/reference/harness/protocols#anthropic-messages).

## Persistence and recovery

Session codecs own the on-disk representation independently of internal Rust
structs. Loading, migration, recovery, and replay must preserve the format's
identity and authority checks. A lost reply does not authorize redispatching an
ambiguous side effect under a new identity.

Use the [session and settings format contract](/reference/harness/formats) for
schema versions, admission limits, migration files, and recovery behavior.

## Resource ownership

Cancellation, completion, and teardown must release the resources owned by a
turn or session without discarding an admitted operation's unresolved outcome.
Platform adapters must preserve process identity and constrain cleanup to the
processes they own. Component limits and grants remain host-owned.

See the [component delivery contract](/reference/harness/component-delivery) and
[embedding contract](/reference/harness/embedding) for the runtime boundaries.

## MCP in the WebAssembly terminal

The terminal component reaches MCP only through the host's broker: it holds no
connection of its own. Besides `/mcp`, a model turn may search the host's
catalogue, select a tool and call it. Each call is decided like any other the
terminal makes, rules, grants, the automatic reviewer and then the person at the
terminal, and only an admitted call reaches the broker.

## Code mode

`run_script` runs a model-written program that calls tools and returns only
what it keeps. It was named `mcp_run_script` while MCP tools were all a program
could reach. Only the new name is offered; the old one is still understood
where it was written down: a recorded call counts as a script's, a permission
rule or grant naming it still decides, and a model that calls it runs
`run_script`.

Natively it is offered only when `TROGONAI_AGENT_SCRIPT_SANDBOX` selects an
engine: the path of the QuickJS component, or `djs` for the djs engine built
into the agent. Both are held to one suite of claims, so a program sees the
same globals, seeded `Math.random`, clock, console bound and error lines in
either. It is also offered only when a program has something to call: an MCP
server, a language server, or a built-in tool that allows it. Its description
names only what the session has. The core and terminal WebAssembly components
offer it when their host imports `script-runs` with a sandbox behind it and also
brokers MCP; the wasmtime host provides one with
`--script-sandbox <component>` for either world. The terminal has no language
servers and none of its tools allows it, so there a program's calls are MCP
tools only. Each call the program makes is admitted and dispatched as if the
model had made it directly, under the same permission gate and output ceiling,
and a call that needs approval is asked about as a direct call would be. The
program's limits (fuel, memory, a deadline that counts time waiting on calls,
the turn's cancel token, and 20 calls) are host-owned; a WebAssembly guest's
requested limits are lowered to the host's.

A program calls a built-in as `tools.<name>(arguments)`, with the name and the
arguments the turn offers the model, and gets the text a direct call would show.
The text is never parsed, so a JSON file arrives as text too. A wrong name
throws, naming the tools there are. The workspace file tools are callable: the
ones that read (`read_file`, `glob_files`, `grep_files`, `list_files` and
`file_info`) and the ones that change files (`write_file`, `edit_file`,
`create_folder`, `delete_file`, `rename_file` and `copy_file`), or whatever a
presentation names them. So is `lsp`, which a program reaches through a frozen
`lsp` global (`lsp.references(path, line, symbol)` and the other operations)
that answers JSON. A tool must declare itself script-callable, and either be
read-only or declare the one file change it makes, because the account under
the result has to be able to say what a call did. Every other built-in is
refused, the shell among them, and a script cannot start another script. These
calls count against the same 20 and are named in the line under the result. The
tool's description says scripts can change files only in a session that offers
the model a tool that does.

A built-in call runs through the path a direct call takes, with the authority
its approval produced, so a read outside the workspace runs once somebody
approves it. What a program reads, the model has not read: the read is reported
to the program only, never to the turn as something the model saw.

A change to a file goes through what the model's own edit does, in the same
order: the `PreToolUse` hooks, staging, the rules and grants, then the person
with the difference in front of them, and a commit held to exactly what was
approved. A denied change throws and changes nothing, and a turn with nobody to
ask refuses whatever a rule does not allow. One difference remains: the
automatic reviewer is not asked about a program's call, so what it could have
settled goes to the person. A program changes one thing at a time, in the order
it asked, even under `Promise.all`: a change waits for every built-in call the
program asked for before it, and every built-in call asked for after it waits
for the change. A second edit is therefore approved against the first one's
result, and no read sees a file from before an edit the program had already
asked for. Reads still overlap each other, and MCP calls wait for neither.

Under the result, `[files this script changed]` lists every change: created,
edited, removed, renamed from and to, or copied from and to. It is there when
the program returns, throws, is cancelled, or runs out of fuel, memory, time or
calls. A change that failed is listed with the tool's reason. A change the
program stopped waiting for is seen through when it had already begun, so the
list says what came of it, and counted as never started when it had not. One
that was cut short, because the turn was stopped while it was being made, is
listed as one that may have taken effect. When a turn is stopped, a script that
had changed something keeps this list as its result, instead of the general
answer that it may have executed.

A committed change reaches the rest of the turn as a direct one does: the
language servers are told and asked for diagnostics, and the host's publisher
gets it for its diff view and change tracker.

A program killed with its process is never run again, like any interrupted
call. Where the recovery checkpoint is a turn's only record of its calls
(`ask` and the terminal), each of the program's calls is written into it as it
starts and finishes, so a resumed session tells the model which calls finished
or were refused, which one was still running and may have executed, which files
its changes touched, and that the program went no further. A session with a
journal records the program's answers there instead, and an explicit rerun of
the call replays them, except that a read is made again and compared with its
record: when the answers differ, the rest of the record is dropped and the
program goes on live.

No rerun makes a change twice. The start of a change is written down before the
change can take effect, and a change whose start cannot be written is refused.
Once the interrupted run had changed something, its rerun follows the record or
stops. A finished change is answered from the record. A change that had started
and has no recorded ending stops the script, because it may have taken effect. So
does a read that answers differently now, and any request the interrupted run did
not make. The result then lists what had been changed, and the model writes a new
script for the rest. The same script under a new call id, in a session with a
journal or without one, is stopped before it runs, with the same list; asked for
once more after that, it runs, since the model has been told.
An MCP call does not count as a change here, because its idempotency key covers
a repeat: a script that only made MCP calls is replayed, or run again, as before.

In a session with a journal, a script the model runs again under a new call id
also keeps the interrupted run's start time, and its MCP idempotency keys while
it makes the same calls ([embedding](embedding.md)); `ask` and the terminal give
it a new time and new keys.

A program may also print with `console`; the lines, at most 4 KiB, follow the
result or the error under a `[console]` header, including for a program
stopped for its fuel or its deadline. A result too large to fit with them, the
changed files and the line of calls under the turn's output ceiling is cut so
that the rest still reaches the model. The list of changed files is never cut
for anything else. There is no `require`, `fetch`, `process` or timer, and the
tool description says so.

## Verification

A focused test establishes only the behavior it exercises. Source accounting,
compilation, component packaging, runtime acceptance, and release validation
are separate forms of evidence. Preserve failing and interrupted receipts until
their causes are understood; a narrower passing rerun does not replace them.

The workspace verification kit retains historical analysis. Current product
behavior is specified by the Rust implementation, its tests, and the linked
contracts above.
