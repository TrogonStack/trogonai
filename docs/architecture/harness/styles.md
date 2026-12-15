# How the harness composes FreeHand and Pi behavior

Ask an agent to replace two lines in a file. FreeHand gives the model a
shell, so the model chooses how to inspect and change the file. Pi offers
an edit tool that can describe both replacements in a single call.
That distinction affects the first request, the actions the model can take
and the evidence it sees before deciding whether to stop.

TrogonAI has a separate binary for each style. Both reuse the
[production harness](/architecture/harness). In the
[controlled comparison](#what-the-paired-runs-showed), both styles
matched every OpenAI Responses request for the scripted cases. Installed
commands choose their own session identifiers, paths and host context.
The experiment measures a specific configuration, with no overall
fidelity score.

## Where configuration lives

The binary chooses the style. For example, in a build that provides the
style binaries, the same read-only task can start either session.

```sh
trogonai-freehand "Find where the project defines its test command."
trogonai-pi "Find where the project defines its test command."
```

Both styles select automatic permission mode (`Yolo`). A read-only prompt
does not restrict the commands the model can run. Use an isolated workspace
with appropriate [host permissions](/architecture/harness/security-boundaries).

The existing profile supplies the provider, model and credentials.
The style supplies the model instructions, reasoning preference, available
tools, output limits, history policy, step budget, pacing and optional
model-call hook. There is no style
selector in the ordinary CLI and no extra style settings file.

| Stage | What happens |
| --- | --- |
| Select | `freehand()` or `pi()` constructs a `Style` in its own Rust crate. |
| Compose | `trogonai-harness-style` registers the selected tools, builds a `LaunchConfig` and disables unrelated context, project notes, history hints and finish review. |
| Open | `StyleSession` resolves session paths, reads workspace guidance, builds the prompt and attaches the requested hook. |
| Call | The production loop assembles messages and tools. The provider adapter serializes them for the selected model. |
| Act | The host checks the operation and runs the tool. The result becomes part of the next request. History and stopping rules determine what follows. |

The easiest place to see a difference is the request **after** the model
calls a tool. The names can agree on the first request while the second
contains different file contents, status information or errors.

### Continue an existing session

Use `--print-session-id` to have the style CLI print a
`TROGONAI_SESSION_ID` line on standard error. The answer stays on
standard output. Pass the returned ID to the same binary in the same
workspace and profile. Use `--` before prompts that begin with options.

```sh
trogonai-pi --print-session-id -- "Which test covers this behavior?"
trogonai-pi --resume "$session_id" -- "Which assertion checks it?"
```

Set `session_id` to the ID from the first invocation. FreeHand accepts
the same options. Each new CLI session records its style, workspace and
ID in the private session directory. The CLI checks that record before
loading. It rejects unmarked sessions, including sessions created by
older versions. The library caller remains responsible for choosing
which session to reopen. Neither binary searches for the latest session.

## FreeHand

The reference is [FreeHand at 67a968330f](https://github.com/microsoft/FreeHand/tree/67a968330f376e5b3791e2778caf27cd908c5781)
in headless mode. Both tables describe the local binaries with default
settings and a model that supports the requested options. The original
source audit used TrogonAI revision `aaaec9b770`. The tables include the
changes made since that audit.

| Behavior | FreeHand reference | TrogonAI FreeHand style |
| --- | --- | --- |
| Opening message | Environment, user guidance, eligible skills and integration notes. Trusted projects contribute instructions from the repository root through the working directory. | The pinned system prompt names the session transcript. The first user message includes environment facts, workspace skills and guidance, preferring `AGENTS.md` over `CLAUDE.md`. |
| Model settings | Prefers high reasoning effort. The headless loop defaults to 1,000 iterations. | Requests high reasoning and sets a 1,000-step limit. |
| Bash declaration | Only `bash`. Its schema requires `command` and `description`. | Only `bash`. Both fields are required in the schema. The runtime accepts a missing description. |
| Command timeout | `timeout_s` defaults to 120 seconds and accepts up to 86,400. | Same default and upper bound. |
| Command output | Keeps the beginning and end at a 40,000-character limit and names a saved output file. A timeout preserves partial output. | Keeps the beginning and end. The native host retains output captured before timeout and saves a bounded copy of long output in the session directory. |
| After a step | Sends a developer message with context usage and cumulative totals. | Configured Responses sends each runtime status as a developer message. The host still receives its own per-call notice. |
| Long conversations | The model can edit its transcript. Fallback compaction can still run near a known window limit or after overflow. | The transcript hook imports edits. `HistoryStrategy::Fallback` can summarize older context before another call or retry an eligible overflow once. |

For example, after a long build, the model can ask Bash to search the
[saved output](#bash-arguments-and-results) for the first compiler error.
The saved copy has a byte limit, so the model may still need to rerun a
particularly noisy command with a filter.

### What the model sees after a step

Suppose the first request asks Bash to print `ready`. The next request
contains the Bash result followed by a status note. The note reports
the step number, current context usage, cumulative input and output
tokens and elapsed minutes. It includes the context window, cached tokens
and cost when available. Missing token counts contribute zero. The model can read the note without opening the
log. The host receives a separate `[call N]` notice for each answered call.

The two counters have different purposes. An attempted call can fail
before it produces a usable reply. Retrying that call must leave the
previous status in place exactly once. A settled answer gets its own
note after the answer when the session rebuilds history. Appending that
note to the preceding Bash result would change the request prefix the
provider had already seen.

On the configured Responses route, FreeHand opts into
`ResponsesPresentation.developer_status`. The runtime tracks which
messages originated as step or answer notes. The encoder uses the
original note text only when the carrier at that position is unchanged
and has no images. A user typing the same text, a pasted context tag
or an imported transcript cannot acquire the developer role this way.
Other routes keep the user-role envelope. Reopening a session restores
previous notes, but the new hook starts its counters from zero.

### When a transcript edit is refused

Suppose the model shortens a transcript and the provider accepts the
next request. If the provider later refuses a request that simply carries
that accepted conversation, the local harness leaves the file alone.
It handles the provider error under its ordinary retry rules.

Two checks protect that distinction. The agent loop compares the outgoing
messages with the conversation it would have sent. The file hook also
tracks whether it loaded a new, parseable edit. This matters when a
session can carry an accepted edit in memory but cannot journal it.

When a new edit causes an eligible refusal and replay is safe, the hook
tries to put the last accepted bytes back on disk. The next request uses
the accepted history and includes one explanation of the refusal. That
edit gets only one restoration attempt. A malformed file produces a
separate explanation before the request goes out. A retryable provider
error follows the normal retry policy.

For an edit made by a tool, the retry can restore the request that
preceded the editing call. The journal keeps the execution. The retry
omits that call and its result. FreeHand can now send a separate developer
notice for a recognized validation failure. It builds the notice from
a supported error type, message pattern and numeric input index.
Unrecognized diagnostics retain the user role. Copying status text into
a transcript gives it no developer authority. The hook distinguishes a
live status from an imported copy by its origin and position.

For an already accepted transcript, the hook can repair a missing
tool result or remove an image the provider rejects. It sends one
corrected request and never executes a historical call to fill a gap.
An edited Responses message can supply bounded inline image data.
The hook verifies the bytes in memory and cannot open an image path
from the edit. A later process cannot recover those in-memory bytes
from an attachment identifier alone.

## Pi

The reference is [Pi at 7cf495dd7a](https://github.com/badlogic/pi-mono/tree/7cf495dd7a90b837afe3ca5eaf35180f561e4b8f)
with its default coding tools and no optional extensions. Both implementations
offer `read`, `bash`, `edit` and `write`.

| Behavior | Pi reference | TrogonAI Pi style |
| --- | --- | --- |
| System prompt | Builds sections for tools, rules, documentation, eligible project guidance and skills, model and working directory. Supports replacement and appended instructions. | Builds sections with tools, rules, workspace guidance, skills, model, provider and working directory. Documentation paths require explicit host input. Supports workspace replacement and append files. |
| Guidance discovery | Considers the agent directory and ancestor directories, including `AGENTS.override.md`. | Prefers `AGENTS.override.md` at the workspace root. A host can grant access to the agent directory and ancestors. |
| Reasoning | Defaults to medium thinking where supported. | Requests medium reasoning where supported. |
| Bash | Optional `timeout` in seconds with no default. Uses a non-login shell. | Uses a non-login shell and optional `timeout` with no default. |
| Bash results | Keeps the tail, identifies saved output when truncated and retains partial output on timeout. | Keeps the tail and reports a failed exit as an error. The native host retains partial output on timeout and saves a bounded copy of long output. |
| Reading | Returns the first part of a long selection and a continuation offset. Can return image content. | Keeps the first part and names the next offset. Supports four image formats with size limits and no resizing. |
| Editing | Accepts a list of replacements against the original file. Handles line endings and some non-exact matches. | Matches a batch against one snapshot, then writes once. The shared edit tool keeps its single exact replacement. |
| History | Reserves 16,384 tokens by default, aims to retain 20,000 recent tokens and can compact and retry once on eligible overflow. | `HistoryStrategy::Summarize` uses the same reserve and retention target. The session can summarize during a turn, after success or on the first eligible overflow. |

## How the local settings work

### Reasoning and step limits

| Local style | Preferred effort | Step budget per prompt |
| --- | --- | --- |
| FreeHand | `high` | 1,000 |
| Pi | `medium` | No style limit |

`compose` puts a named effort in `LaunchConfig.effort_override`. A caller
can replace that override before opening the session. A custom style that
sets `ReasoningEffort::Auto` leaves the profile's preference in place.
The model catalog determines whether the gateway request carries the
requested effort. When the model lacks that level, this path omits the
field. The ordinary headless harness keeps its own 200-step default.

The scripted session tests serialize the requests with the gateway's
`request_body` function. With a host-managed catalog offering both
levels, the first request carries `"reasoning": "high"` for FreeHand and
`"reasoning": "medium"` for Pi. The tests also check Pi's subsequent
requests and omission for a FreeHand model without known reasoning
support. The paired runs also confirmed these efforts in the first
OpenAI Responses request and after CLI continuation on the same model.
Other providers and explicit overrides still need verification.

### Configured OpenAI Responses requests

`TurnPolicy.responses` selects how the gateway serializes an existing
conversation. The configured provider still owns the model, route,
capabilities and any explicit parallelism setting. Ordinary launches
keep their existing wire defaults. Neither style changes the protocol of
a profile that uses a different endpoint.

| Wire choice | FreeHand | Pi |
| --- | --- | --- |
| System text | Top-level `instructions` | First `developer` input item |
| Conversation | Explicit message items, implicit assistant completion | Standard input items, replay provider item IDs on the same route |
| Reasoning when supported | High, no summary preference | Medium with automatic reasoning summaries |
| Automatic tool choice and function strictness | Both fields omitted | Both fields omitted |
| Parallel tool calls | Requests parallel calls unless the provider overrides it | Provider setting |
| Session cache | Compact hexadecimal partition | Hyphenated hexadecimal partition |
| Normal output limit | Omits the known model default, sends lower limits | Sends the resolved limit |
| Tool-free summary | Empty tool list, same cache partition, up to 16,384 tokens | Omits tools and cache partition, uses the model budget |

Both styles keep explicit tool choices. A parallelism preference on a
model request does not authorize concurrent execution. Replay IDs refer
to existing assistant items. A replay record cannot supply a new command
or replace its arguments. For a local Pi edit, the tool can present a
repaired array on subsequent requests. Legacy fields remain visible
as submitted. Execution and the journal keep the admitted call.

The host derives the cache partition from a
domain-separated digest of the session ID. Reopening a session keeps the
partition. Starting another session changes it.

`TurnPolicy.responses_summary` selects the model's supported effort and
an optional ceiling for compaction. Its `SummaryPrompt` supplies system
instructions and the requested checkpoint format. When a turn is still
in progress, `active_prompt` asks for the earlier steps needed to
understand the retained work. The two styles use a standalone request
with no tools. A `SplitSummary` supplies a transcript layout and the text
around the handoff when a cut includes the first task. FreeHand renders
individual JSON calls and typed developer statuses. Pi groups named
arguments by assistant message. The runtime selects the source steps,
keeps the recent exchanges intact and validates the resulting handoff
against its 2,048-token budget. Extra output allowance can cover reasoning.

### Tool descriptions and schemas

Each style keeps its pinned prompts, tool and parameter descriptions in its own
`src/wording.rs`. FreeHand draws from
[the Bash declaration](https://github.com/microsoft/FreeHand/blob/67a968330f376e5b3791e2778caf27cd908c5781/src/freehand/runtime/agent.py#L273-L318).
Pi draws from [the default file and shell tools](https://github.com/badlogic/pi-mono/tree/7cf495dd7a90b837afe3ca5eaf35180f561e4b8f/packages/coding-agent/src/core/tools).
The two wording modules carry the MIT terms in `LICENSES/MIT.txt`.
The root license remains Apache-2.0. Run either binary with `--licenses`
to print both texts without opening a profile. The opening renderers use
[FreeHand's prompt](https://github.com/microsoft/FreeHand/blob/67a968330f376e5b3791e2778caf27cd908c5781/src/freehand/prompt.md)
and [Pi's system sections](https://github.com/badlogic/pi-mono/blob/7cf495dd7a90b837afe3ca5eaf35180f561e4b8f/packages/coding-agent/src/core/system-prompt.ts).
A session supplies its own paths. A source digest test with fixed inputs
checks the wording independently of the live request comparison.

FreeHand sends a login label to the model in the Bash description. The
launch reads the first nonempty host value in `LOGNAME`, `USER`, `LNAME`,
`USERNAME` order. It accepts up to 64 ASCII letters, digits, dots,
underscores or hyphens. A missing or rejected label becomes
`the current user`. The label grants no permissions. FreeHand's upstream
description mentions `config.json`. TrogonAI still takes its working
directory from the launch and the default timeout from its Bash policy.

A host can pass a closure to `launch_with_tools`. This example starts
with the shared tool descriptions and customizes the timeout field.

```rust
use trogonai_harness_freehand::{launch_with_tools, tools_with_wording};
use trogonai_harness_style::ToolWording;

let launch = launch_with_tools(&deps, |shape| {
    tools_with_wording(shape, ToolWording {
        description: None,
        parameters: &[("/properties/timeout_s", "Time limit in seconds")],
    })
})?;
```

Each pointer names a parameter schema. The builder writes only an
existing description string. An unknown path leaves the schema alone.
The gateway still applies its description size limits. Changing the
wording cannot change required arguments, permission targets or tool
execution. A replacement tool factory can replace behavior, so give that
choice only to the code composing the launch.

Pi leaves additional keys unspecified on file tools and on each edit
item. The read schema advertises numeric offsets and limits. The reader
still validates positive whole numbers and checks the workspace grant.
The ordinary constructors retain their original schemas.

### Ending a turn

The composition root sets `Style.turn_policy`. The runtime applies it
after resolving the effective step limit. FreeHand lets repeated tool
results consume the finite budget and returns `max_turns=N reached`
when that budget runs out. Its silent step policy suppresses the
intermediate stall reminder while retaining the stop. The trace
records the step limit. The caller
can distinguish this stop from an answer produced by the model.
Token exhaustion, cancellation and exhausted permission recovery
remain separate stops. The ordinary harness and unbounded Pi runs
keep their usual repeated-work guard.

FreeHand retries a completed empty response up to twice, waiting
200 milliseconds between attempts. The wait can be cancelled.
The requests consume budget and contribute to cumulative usage without
inserting an empty assistant message or a separate status. For a text
response cut short by the output limit, the next request keeps the
partial answer and includes a runtime notice naming the output limit. An incomplete
tool call cannot take that path.

### Keeping context during a long turn

A single prompt can generate enough tool exchanges to fill a window.
The ordinary harness defaults to `Shed`. Both styles instead reserve
16,384 tokens and aim to keep the newest 20,000 tokens. With a known
window, input must exceed the window minus the reserve to trigger a
summary. Before another call, Pi uses the previous reported input.
FreeHand adds an estimate of the assistant text just produced. If the
measured input would crowd out its requested answer, fallback can lower
the answer cap to the remaining positive space. With
`ResponsesOutputLimit::ProviderWindow`, FreeHand lets the configured
Responses endpoint fit a catalog-default reply to that space. Lower
explicit limits still apply. A full window still stops the request.

For example, with three long Bash exchanges, the first can go into a
tool-free summary. The next request contains the handoff and the last
two call/result pairs. A shorter first turn can put just the initial
text task into a fallback summary. The agent counts roughly four
characters per token for active steps, keeps parallel batches intact
and declines to cut through steering or incomplete results. A rejected
request can trigger one safe overflow retry even without a known window.

An active summary changes what the provider sees for the rest of the
turn. The journal and recovery checkpoint keep the original tool work.
Completed turns use a separate, word-based estimate and a durable
summary. The two cuts can differ after reload. A failed or cancelled
turn skips post-turn compaction.

### Bash arguments and results

The binaries select a `BashPresentation` independently of the
output limit. The following contracts apply to the native tool.

| Choice | FreeHand | Pi |
| --- | --- | --- |
| Advertised fields | Required `command` and `description`, optional `timeout_s` | Required `command`, optional `timeout` |
| Omitted deadline | 120 seconds | No tool deadline |
| Explicit deadline | Truncate numeric values to whole seconds, accept digit strings, then require 1 through 86,400 seconds | Positive number of seconds up to 2,147,483.647 |
| Invocation | Login shell | Non-login shell |
| Successful `printf ready` | `ready` followed by an exit and elapsed-time line | `ready` alone |
| Nonzero exit | Return the exit status as text | Append the status and mark the result as an error |
| Shell terminated by SIGTERM on Unix | Show the negative signal number, `-15` | Report the shell exit code, `143`, as an error |

FreeHand's declaration and its argument checks differ. A provider can
reject a call missing `description` against the advertised schema. If
`{"command":"printf ready"}` reaches the headless runtime anyway, its
argument check accepts it. The adapter makes the same distinction.
The host must still authorize that exact command before it runs.

Both styles ask the native host to return the bytes captured before a
deadline. The tool includes that text before its timeout notice. A host
that only reports a timeout cannot supply those bytes. The ordinary
shared Bash tool retains its original timeout behavior.

Both styles select `ToolErrorPresentation::Verbatim`. A failed tool
keeps its error status in the journal. The Responses encoder sends the
tool's own diagnostic without adding another label. The ordinary
harness keeps the `Tool error: ` prefix. Permission denials retain
their existing handling.

The stock binaries opt into `BashTool::with_shell_session()`. The
host supplies the session directory for `FREEHAND_SESSION` or the
session log for `PI_SESSION_FILE`, along with Pi's session and model
information. When output is truncated, the host creates a new file
inside that session's private `.bash-output` directory. FreeHand puts
its absolute path between the two retained pieces. The private file
starts with `$ ` and the command, then a newline and the captured output.
The inline result excludes that header. Pi saves only the captured output
and puts the path after the tail. Bash can reopen the file under the
existing host permissions.
The workspace-only Pi reader cannot follow this path outside its grant.
If the session store is unavailable, the stock tools leave the workspace
untouched. Standalone tools without the session option keep their
workspace-relative recovery behavior.

Each file holds at most the first 4,000,000 bytes of UTF-8 text, ending
on a character boundary. A marker that says `full output` can therefore
point to a partial copy. After a write, cleanup tries to keep the eight
newest recovery files in that session directory. It leaves older flat
files and other sessions alone. These limits apply per session, so a
profile containing many sessions can accumulate more files.

Use `launch_with_bash` to configure the stock style's Bash tool.
`with_command_timer` starts a new stopwatch for each command's
elapsed-time footer. It leaves the timeout and cancellation clocks
alone. `with_preferred_recovery_name` tries one filename in the
granted private directory. A collision falls back to a unique name.
While present, the preferred file occupies one of the eight slots.
Cleanup leaves it in place because it may belong to another writer.
The installed binaries keep the host clock and generated filenames.

### Guidance and trust

`freehand_instructions` selects a walk from a supplied project root to
the working directory. `pi_instructions` orders ancestor directories
root first, strips a leading byte-order mark and looks for
`AGENTS.override.md`, `AGENTS.md`, `AGENTS.MD`, `CLAUDE.md` and `CLAUDE.MD`
in that order. A supplied nested worktree mapping lets the worktree's
file take precedence over its matching main checkout file.

The stock binaries grant access to the workspace only. Without a trust
decision they can load guidance there. They do not assume access to a
home directory or a parent checkout. To supply these inputs, pass
`OpeningHost` to the style crate's `open_with_host` for both launch and
resume. Set an explicit grant, trust decision and repository root. Add
the agent directory and platform facts where available. A documentation
path tells Pi where to point the model. It grants no file access.
Skill directories and files must resolve within a grant.

A host building its own style can also pass an explicit
`InstructionDiscovery` and an `Opening` to `StyleSession::start_with_opening`
or `resume_with_opening`. An untrusted project contributes no project
guidance or skills. Granted user guidance can still apply.

`compose_opening` places the selected files and host facts in one of two
locations.

- FreeHand prefixes the first user message with the working directory,
  instructions and eligible skills. It limits each instruction file to
  40,000 characters. It checks `.agents/skills` then `.freehand/skills`,
  preferring the later entry for duplicate names. The `TaskFile` renderer
  trims the opening task and adds a final newline. A resumed session
  skips the first-user prefix.
- Pi builds system sections and lists skills from `.pi/skills`. The first
  skill with a given name wins. A granted `.pi/SYSTEM.md` replaces the
  default preamble, tool list and rules. Guidance and the working directory
  still appear. `.pi/APPEND_SYSTEM.md` adds an addendum before project guidance.

FreeHand uses the host date, OS family, architecture and shell basename.
It checks for a file or directory named `.git` in the workspace. It does
not search parents for a repository or infer trust from that marker.
Pi reads the selected model ID and provider label from the open session.
User directories, documentation paths and integration names still need
explicit host input. The stock launchers do not grant these directories.

To change formatting without changing which files the host may read,
supply `OpeningKind::RenderedFirstUser`, `OpeningKind::TaskFile` or
`OpeningKind::RenderedSystem`.
The functions receive the selected files and visible skills. A disabled
skill still wins a name collision under the selected precedence rule,
so an older copy cannot silently reappear. Discovery-only constructors
retain the simpler guidance placement.

### Reading a long file

The Pi reader keeps the beginning of the requested range. Bash
still keeps the end of long command output. For example, a file containing
2,005 short lines followed by a final newline has 2,006 positions when
split on newlines. The initial read shows lines 1 through 2,000 and tells
the model to continue at `offset=2001`. The next read starts there.

Pi displays binary sizes with a single decimal place above 1,023 bytes.
For example, both the reader and Bash display 51,456 bytes as `50.3KB`.
If Bash cuts a long final line, its marker reports the size of the
open line. A terminating newline resets that count to `0B` even when
the marker follows the visible tail of the preceding line.

The reader stops at 2,000 lines or 50 KiB of text, whichever comes first.
If the first line alone exceeds the byte budget, it suggests a bounded
shell read. The host still limits files to 16 MiB. For PNG, JPEG, GIF and
WebP, the reader can return an image attachment within the encoded image
budget. Pi converts BMP to PNG when the decoded pixels fit within 16 MiB
and the result fits the encoded attachment budget. It reports an omission
when conversion fails or an image is too large. The configured
Responses route accepts `supports_vision` in the selected model's
metadata. A model with that capability receives the text and image
together. Models without the capability keep the text-only path.

`ReadTool::presented(ReadPresentation::Pi)` reports an empty file as
`(no tool output)` and includes the total line count in an invalid
offset error. `ReadTool::new` keeps the shared result format.

### What a model can ask the edit tool to do

Suppose the original file contains `port=3000` and `debug=true` on separate
lines. Both Pi implementations advertise a request of this form.

```json
{
  "path": "app.conf",
  "edits": [
    { "oldText": "port=3000", "newText": "port=4000" },
    { "oldText": "debug=true", "newText": "debug=false" }
  ]
}
```

The Pi composition root selects
`EditTool::presented(EditPresentation::Pi)`. The matcher checks each
replacement against the original file. If the second match is missing,
ambiguous or overlaps the first, neither change is written. A valid
batch produces one filesystem write. The example returns
`Successfully replaced 2 block(s) in app.conf.` This guarantee covers validation.
It does not provide a transaction across files or concurrent writers.

The Pi decoder also accepts a single object, a JSON-encoded array or
a top-level `oldText` and `newText` pair. It keeps the advertised shape
narrow. The matcher handles a leading byte order mark, line endings and
some differences in punctuation, spacing and Unicode normalization.

Callers that use `EditTool::new()` keep the single exact replacement
contract.

```json
{
  "path": "app.conf",
  "old_text": "port=3000",
  "new_text": "port=4000"
}
```

## How to change one behavior

To keep Pi's tool interfaces and change how Bash trims command output,
change the output shape at the composition root.

```rust
use trogonai_harness_pi::pi;
use trogonai_harness_style::OutputShape;

let mut style = pi();
style.output = OutputShape::freehand();
let tools = (style.tools)(style.output);
```

This constructs the same ordered tools, `read`, `bash`, `edit` and `write`.
A long command result now keeps both ends. A long file read still starts
at the requested line. The shell schema, timeout and permission mode have
not changed. To use a custom style for a session, pass the same value to
`compose` and `StyleSession::start_with_opening` with compatible opening facts. The stock Pi binary constructs its own style in both places.

To change the shell interface while keeping Pi's trimming, replace the
Bash entry in the tool factory instead.

```rust
use std::sync::Arc;
use trogonai_harness_contracts::Tool;
use trogonai_harness_pi::pi;
use trogonai_harness_style::{BashPresentation, BashTool, EditPresentation, EditTool, OutputShape, ReadPresentation, ReadTool, WriteTool};

fn mixed_tools(shape: OutputShape) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(ReadTool::presented(ReadPresentation::Pi)),
        Arc::new(BashTool::presented(BashPresentation::FreeHand, shape).with_shell_session()),
        Arc::new(EditTool::presented(EditPresentation::Pi)),
        Arc::new(WriteTool::new().with_receipt(|path, _| format!("Successfully wrote to {path}"))),
    ]
}

let mut style = pi();
style.tools = mixed_tools;
```

The mixed style still offers a single operation named `bash`. It now
advertises FreeHand's fields and uses a login shell, while the result
still keeps the tail. `BashTool::new(shape)` retains the original shared
contract for existing callers.

### Tool order, storage and write confirmations

The ordinary registry sorts by name. A composition root that knows the
order it wants can use `Registry::in_registration_order()`. In a composed
session, removing and adding a tool again moves it to the end. A rejected
duplicate leaves the original order intact.

A second limit matters after a tool formats its result. The ordinary
harness can show a preview with a handle to retrieve the remaining text.
These styles do not offer the retrieval tool. The composed launch chooses
`with_inline_tool_results(true)` to return the bounded text directly
while retaining the durable copy. A read can then show the next offset
without making the model look up a handle.

`WriteTool::with_receipt` selects the text returned after a successful
write. Pi names the path. The shared default also reports the byte count.
Both use the same write operation and record the same touched path.

## Which choices should remain independent

When adding a style, choose each behavior at the composition root. The
last column lists what to verify when changing a choice.

| Choice | Example | Invariant |
| --- | --- | --- |
| Discover and render context | Place trusted project guidance in the first user message or the system prompt. | Apply the host's trust policy before reading project content. |
| Present a capability | Give a shell operation a particular schema, decoder, timeout policy and result format. | The same stable operation identity drives authorization, execution and replay. |
| Select an implementation | Bind file operations to a native implementation or a compatible WebAssembly component. | Every advertised operation has an implementation that preserves its effects, including failure behavior. |
| Shape each result | Keep the first lines of a file and the last lines of command output. | Indicate what was omitted and how the model can retrieve it. |
| Manage the next call | Insert a status note, adopt a transcript edit or summarize before retrying. | Never repeat completed mutations during recovery. |

The mixed-tool tests check declarations and permission metadata. Replay,
component bindings and recovery after a failed call still need separate
verification.

## What the comparison covers today

The source audit maps 124 findings to scenarios or explicit scope
decisions. Of 54 scenarios, 51 are provisionally in scope for OpenAI
Responses. A host constraint, an optional tool set and a provider-specific
case remain separate. The counts below describe inventory version
`1.1.0`.

| Style | In scope | Critical | Fixture scripts | Upstream probes run four times | Requests per sweep |
| --- | ---: | ---: | ---: | ---: | ---: |
| FreeHand | 28 | 12 | 19 | 28 | 1,070 |
| Pi | 23 | 11 | 19 | 23 | 59 |

The 38 fixture scripts provide initial exchanges. The live driver adds
13 specialized probes and exercises extra inputs in selected scripts.
The independent synthetic client still tests the recorder without running
an agent. The live driver starts the pinned agents themselves.

### What the reference runs established

Four isolated sweeps used the same synthetic reasoning model and a local
OpenAI Responses endpoint. The agents started with fresh copies of the
fixtures. Each sweep included a second invocation with `-c -p` for
FreeHand's first-user guidance case and Pi's print continuation. Both
agents sent the previous answer and the new user message on continuation.

- FreeHand requested high effort, advertised one Bash tool, and added a
  developer message containing step and context usage after a tool. Its
  budget case accounted for 1,000 requests in each sweep. It stopped
  there. All four runs retained output written before a Bash timeout.
- Pi requested medium effort and automatic reasoning summaries. It
  declared `read`, `bash`, `edit`, `write` in that order. An overlapping
  batch left the target unchanged. A separate batch applied all four
  fuzzy matches. The image read returned text and image input together.
- Both agents made a tool-free summary request after a simulated context
  overflow, then offered the tools again on the next request.

Request counts, exit codes, answers and final workspace file hashes
repeated for all 51 probes. Four probes had different tool output across
runs, including recovery file paths and session paths.
Even the same agent produced different raw requests on repeat. Temporary
roots, session identifiers and clocks remain visible in these diagnostics.

The instructions in `experiments/harness-fidelity/live/README.md`
describe how to rebuild the references, collect fresh trials and compare
the captures. Keep raw traffic private. Refresh one pinned revision at a
time, rerun both sides against the same inventory, and review the changed
fields before updating expectations. Count partial variants and missing
continuations explicitly.

### How closely do tool outputs match?

With paired host inputs at `40b1872f7d`, the complete ordered output
items matched in 18/18 FreeHand and 15/15 Pi cases on every one of four
trials. Each side used separate files under the same absolute names.
The test launchers supplied session identities and recovery names before
execution. FreeHand measured elapsed time in completed seconds and Pi
used Bash 5 on both hosts. The comparator kept every field, including
the printed paths, environment order and duration.

This earlier experiment measured tool results. The full request
experiment below also controls routing keys and opening context.

At `e94166ad72`, the exact output items matched in 13/18 FreeHand
cases and 13/15 Pi cases on all four repeats. Both styles printed their
own session and recovery paths. Pi also printed a distinct session ID
and ordered its environment differently. Three more FreeHand cases
differed only in the elapsed seconds shown after Bash ran.

A separate check passed for 18/18 FreeHand and 15/15 Pi cases. It
verified the printed session values against the session on disk, the
saved output against expected file bytes and the six fixed Pi settings.
It allowed one tenth of a second of variation within the measured
exchange interval. This leaves the exact comparison unchanged. See
`experiments/harness-fidelity/live/results.md` for repeat counts and
the limits of each check.

### What the paired runs showed

At `e85df4745a`, the complete sequences matched in 28/28 FreeHand
and 23/23 Pi cases on each of four controlled trials. All 4,280 FreeHand
and 236 Pi requests matched, including the tool-free summaries, retries,
resume and the 1,000-step stop. The comparison checks the POST path
and parsed body. It uses a digest of the full body for the long budget
case. It excludes headers and JSON serialization differences.

The test launchers supplied matching paths, platform facts, guidance
grants, trust decisions and time inputs. Each pair shared a fresh routing
identity. The reference bootstrap supplied FreeHand's UUID and a test
loader changed the routing ID at Pi SDK construction. The native styles
derived the key normally. The comparator kept the keys and history in
the comparison. These conditions do not measure the default allocation
of session identities. See `experiments/harness-fidelity/live/results.md`
for the exact conditions and checks.

In a separate stock trial at the same revision, the three Pi summaries
matched. The other 1,126 request pairs used different cache keys.
The installed commands also exposed independent paths, environment and
timing. All 51 scripts completed with matching file contents, answers,
tool declarations and exits. No entire stock sequence matched.

### Earlier stock comparison

At `3929a8c33d`, the stock binaries matched the ordered tool
declarations in all 4,516 request pairs. This includes nested schemas
and the distinction between absent tools and an empty list. All 9,032
request bodies passed the configured pre-redaction checks. Each case
below counts once and must match on every repeat.

| Exact comparison across four trials | FreeHand | Pi |
| --- | ---: | ---: |
| Both completed the script | 28/28 | 23/23 |
| Both completed the critical script | 12/12 | 11/11 |
| Same workspace files, final answer, exit and request count | 28/28 | 23/23 |
| Same ordered tool declarations on every request | 28/28 | 23/23 |
| Same follow-up tool output items | 13/18 | 13/15 |
| Same entire request sequence | 0/28 | 0/23 |

No individual request matched exactly. In 4,504 pairs the cache keys
differed. The other 12 pairs were Pi summaries with different inputs.
Neither reference repeated its own full request sequence across fresh
sessions. Sharing a fixed cache key would change session isolation.

The FreeHand status probe matched the developer message on every run.
All 20 summary calls matched their reference system instructions,
checkpoint task and output ceiling. The history inside those requests
differed. The stock launchers also lack user and ancestor grants,
and the untrusted FreeHand fixture did not reach the launcher as a
trust decision. See `experiments/harness-fidelity/live/results.md` for
the measured differences, conditions and limits of the comparison.

### Earlier comparison of tool results

At `9f8a30a483`, both styles finished every scripted exchange. They
also matched the final workspace files, answers and process exit codes.
Each row counts a case only when the observation held in all four trials.
The output row covers the 33 cases in which the reference sent tool
results back to the model.

| Observation | FreeHand | Pi |
| --- | ---: | ---: |
| Paired captures | 28/28 | 23/23 |
| Both completed the script | 28/28 | 23/23 |
| Both completed the critical script | 12/12 | 11/11 |
| Same number of requests | 28/28 | 23/23 |
| Same initial reasoning effort | 28/28 | 23/23 |
| Same initial tool order | 28/28 | 23/23 |
| Same full initial declarations | 0/28 | 0/23 |
| Same follow-up tool output items | 11/18 | 13/15 |
| Same workspace file hashes | 28/28 | 23/23 |
| Same final answer | 28/28 | 23/23 |
| Same initial exit status | 28/28 | 23/23 |
| Same entire request sequence | 0/28 | 0/23 |

A finished script can still hide different behavior. The endpoint
returns the next scripted response even when the request differs.
For example, the stock FreeHand binary included project guidance in
an untrusted workspace because the host supplied no trust decision.
Both styles missed some home and project instructions in nested runs.
FreeHand sent status and refusal notices on a different message role.
Both styles sent different tool descriptions and schemas.

### Why nine tool outputs differed

Five FreeHand cases differed only in the elapsed time in the Bash exit
footer. Even a change from `0.0s` to `0.1s` counts. The other four cases
also varied when we repeated the references alone.

- The FreeHand login shell prints the session directory. Pi prints
  its session ID and log path. Both candidates named paths under their
  own disposable homes. Pi's fixed environment settings matched, with
  a different order in the printed output.
- Both long-output probes print a path to the saved bytes. The
  candidate files under the advertised paths had the expected hashes
  in all four trials. The reference snapshots did not include those
  external files. The workspace comparison covers every workspace file.

We also ran all 33 output cases one at a time in two separate sets of
four trials. FreeHand matched 12/18 in the first set and 15/18 in the
second. Pi matched 13/15 in both. Different commands missed on timing.
The table keeps the original full sweeps.

FreeHand reached the 1,000-request limit and returned the same
notice with exit code zero in each run. It continued after an empty
reply and a text cutoff. The other two previously incomplete scripts
recovered after an image rejection and a missing tool result. The
historical call received an error result without a new execution.

The reference ran on Linux and the candidate on macOS. The clock,
temporary paths, shell utilities and trust integration differed.
See `experiments/harness-fidelity/live/results.md` for build identities,
conditions, the earlier results and the limits of these checks.

## How to measure fidelity

For a strict comparison, use a recording provider that returns the same
scripted replies to each agent. Start each run with the same project,
home directory fixtures, trust state, provider protocol, model capabilities
and limits. Capture the serialized request before the provider responds,
then compare the effects and the next request. Include retries, summaries,
resumed sessions and unexpected extra calls.

Pin the scenario list and expected behavior independently of the TrogonAI
implementation. Each scenario gets one verdict. Match only when every
required observation agrees. Keep temporary roots, elapsed times and
generated IDs in the exact request comparison. If a separate diagnostic
maps these fields, report it separately and preserve repeated references
to the same value. Check that status fields appear in the right message. Keep prompt wording, message order,
tool arguments, defaults and missing fields observable.

| Measure | Calculation or observation | Why it matters |
| --- | --- | --- |
| Coverage | Cases with a stable paired result divided by all in-scope cases | Shows how much of the claim has evidence. |
| Strict match rate | Matching cases divided by all in-scope cases, by style and protocol | Missing, unstable and intentionally different cases earn no match. |
| Prompt and request equality | Compare exact text, roles, ordering, tool schemas, provider settings and number of requests. Report the first different field. | Exposes differences before a tool executes. |
| Tool behavior | Compare accepted and rejected inputs, result bytes, error flags, output recovery and filesystem changes. | Catches a correct-looking schema with different effects. |
| Recovery and completion | Compare summaries, retries, transcript state after restart, duplicate actions and stop reasons. | Catches failures that only appear after several calls. |
| Efficiency | Report input, cached and output tokens, model and tool calls, time to first tool, elapsed time, peak memory and cost when available. Missing token counts contribute zero. | Quantifies the cost of a behavior independently of its fidelity. |

The goal is **100% strict matches for each style and protocol**, with
complete coverage and every critical case passing. Critical
cases include required tool fields, instruction placement, permissions,
file changes, recovery and stopping. Report results by behavior family
alongside the total. An approved safety difference stays visible and still
counts as a difference. A missing measurement stays unmeasured.

With this inventory, even one
miss would leave FreeHand at 27/28 (96.4%) or Pi at 22/23 (95.7%).
Freeze the case list before collecting results and report each protocol
separately.

The probes measure scripted behavior. Complete scenario verification and
controlled performance measurements remain outstanding. A task-success benchmark
with a live model answers a separate question about how well the agent
solves tasks.
