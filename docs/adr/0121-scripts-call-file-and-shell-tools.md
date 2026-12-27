---
number: "0121"
slug: scripts-call-file-and-shell-tools
status: draft
date: 2026-12-24
---

# ADR#0121: A Script May Call File and Shell Tools, and Every Change It Makes Is Approved, Recorded and Reported

## Context

`mcp_run_script` runs a program the model wrote. The program can call MCP tools
and one built-in, the read-only `lsp`. Every other built-in is refused, because
`Tool::script_callable` holds that "the model never sees them happen, so nothing
that changes anything belongs there".

That rule does not match what a program can already do. An MCP tool can change
anything its server can, and a program may call it: the call goes through the
turn's approver and dispatcher, and the line under the result names it. What
protects the person is the approval and the report, not the kind of tool.

The rule also keeps programs away from most of the work an agent does. Reading
several files and keeping three lines, or running a command and acting on its
exit code, takes one model round trip per call today, and every intermediate
result enters the conversation.

File and shell tools differ from MCP tools in three ways that need a decision:

- An MCP call carries an idempotency key, so a server can recognize a repeat. A
  shell command and a file change carry none.
- A file can change between a program's run and its rerun after a restart, so an
  answer the script journal recorded can be out of date.
- A command can run far longer than a program's deadline.

## Decision

### 1. The rule is approved, recorded and reported, not read-only

A built-in may be called from a script when its tool says so. Every call it
makes is judged as the model's own call would be: rules and grants first, then
whoever the mode asks, one question at a time. There is no approval of a whole
script, because the calls a script will make cannot be known before it runs. A
turn with nobody to ask refuses the call back to the program.

A call runs through the same execution path as a direct call, with the authority
its approval produced: the approved external path of a read, the staged change of
an edit, or the command authority of a shell run. A script cannot reach a tool
the turn does not offer, and cannot start another script.

### 2. The tool is `run_script`, and built-ins are `tools.*`

`mcp_run_script` is renamed to `run_script`, since MCP is no longer all it
reaches. Sessions and journals that hold the old name keep working: a recorded
call is recognized under either name, and only `run_script` is offered.

A program calls a built-in as `tools.<name>(arguments)`, with the name and the
arguments the turn offers the model. `mcp.*` and `lsp.*` stay as they are.
`tools` holds only what this turn can call, and a wrong name answers with the
ones there are.

### 3. What a script reads, the model has not read

A read inside a script counts as a read for that script only. It is not reported
to the turn as something the model saw, so nothing that asks whether the model
read a file is satisfied by it.

### 4. The result always says what changed

The text under a script's result lists every file it changed and every command
it ran with its exit code. It does so when the program returns, throws, is
cancelled or runs out of a limit, and it is never what the output ceiling cuts.
Edits to one file run one at a time, in the order the program asked, even under
`Promise.all`.

### 5. A rerun never repeats a change, and never trusts a stale read

A rerun of an interrupted script is answered from the script journal, as today,
with these rules for built-ins. A change here is a file change or a shell command.
An MCP call is not one: a rerun that makes it again sends the same idempotency
key, so it keeps the rules it has today, even when it changes something on its
server.

- **Reads run again.** A read-only file call is safe to repeat, so a rerun makes
  it and compares the answer with the recorded one. When they match, the rerun
  goes on along the record. When they differ and the script had changed nothing,
  the rest of the record is dropped and the script continues live.
- **A stale read after a change stops the script.** When they differ and the
  record holds a change, the script stops and reports what it had already done.
- **A finished change is answered from the record.** It is never made again.
- **A change that was running stops the script.** A shell command or file change
  that was started and has no recorded answer may have taken effect. The script
  stops there and says so. It is never repeated automatically.

A call the shell classifies as reading only is still a command, and follows the
rules for changes.

### 6. A command has its own time limit

Time a program spends waiting on a shell command does not count against the
script's deadline. Each command runs under its own timeout, as a direct call
does. Cancelling the turn stops the script and ends the command's process.

A command answers `{ exitCode, output, truncated }`. A non-zero exit code is an
answer, not an error, because a program that runs tests needs to read it. A
command that was refused, could not start or timed out throws.

### 7. It stays off by default until it is measured

Scripts run only where a script engine is selected. Turning that on by default,
or raising the limit of 20 calls, waits for a comparison of scripts with direct
calls on pass rate, billed tokens and steps, as
[ADR#0103](./0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md)
requires for guidance.

The rule that decides both was written before the first run, in the
[real-repo suite](../../experiments/harbor-openenv/realrepo/README.md#scripts-against-direct-calls).

| Workload | Date | Pairs | Pass rate (direct → scripts) | Input tokens | Scripts at the limit | Meets the rule |
| --- | --- | ---: | --- | --- | ---: | --- |
| Real-repo bug fixes, DeepSeek V4.1 Flash | 2026-12-25 | 12 | 75% → 83%, no clear difference | 15% more, no clear difference | 0 of 143 | No |

Scripts stay off by default and the limit stays at 20. The model ran one call in
most of its scripts, so it combined little that a script could save.

## Alternatives Rejected

### One approval for the whole script

Rejected. A person would approve code, not effects: the paths and commands it
builds at run time are what matter, and they are not known yet.

### Resuming the program from a snapshot of the engine

Rejected for now. It avoids the rerun, but it does not answer whether a command
that was running took effect, which is the hard case here. It would also tie
recovery to one engine, and two are supported.

### Replaying recorded reads without checking them

Rejected. A program would edit a file from contents that are no longer there.

### A filesystem and `fetch` API instead of the tools

Rejected. It would be a second path to the workspace and the network with its own
rules. A program uses the tools, which already have a gate.

## Consequences

- `Tool::script_callable` no longer requires `ToolRisk::ReadOnly`. A tool that
  opts in must be one whose effects Decision 4 can report.
- The script journal records when a change starts, which is a format change under
  the session's documented codecs, and a command is recorded as one. Journals
  written before either still load.
- The decision landed in steps: read-only file tools first, then file changes,
  then the shell.
- A script waits for each command to end, so a command nobody gave a timeout gets
  one, and nothing a command starts may outlive it. A direct call keeps the
  freedom to leave a command running.
- Commands run one at a time, in the order the program asked, because each is a
  change. `Promise.all` over commands saves no time.
- A rerun of a script that read a file and then edited it stops, because the
  script's own edit makes the read stale. The report tells the model what was
  done, and it continues with a new script.
- Both script engines, and the native and WebAssembly hosts, must behave the
  same. The shared contract suite covers the `tools` object and the deadline.

## References

- [ADR#0105: A Code-Mode Program Calls the Model Only Through a Child Session, and Keeps Values Only Within Its Own Session](./0105-programs-call-the-model-through-child-sessions-and-keep-session-scoped-values.md)
- [Harness divergences: code mode](../reference/harness/divergences.md#code-mode)
- [Code Mode, Anomaly](https://anoma.ly/notes/codemode/)
