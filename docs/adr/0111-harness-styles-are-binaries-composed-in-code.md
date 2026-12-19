---
number: "0111"
slug: harness-styles-are-binaries-composed-in-code
status: draft
date: 2026-12-10
---

# ADR#0111: A Harness Style Is a Separate Binary That Composes the Harness Crates in Code, and Adds No Configuration

## Context

Public coding-agent harnesses such as FreeHand, Pi, Codex and OpenCode differ
in shape more than in capability. They advertise different tools, cut command
output differently, tell the model different things between steps, and keep
the conversation inside the context window in different ways. One shows the
model only its own conversation and a single blocking shell tool. Another
gives it a small set of file tools and summarizes old turns once the window
runs low.

We want to show that one stack can take each of these shapes, reusing what
the harness already does well (the journal, recovery, permission gates and
telemetry), without growing the configuration surface of the TrogonAI CLI.

A shape can come from configuration or from composition:

- **Configure.** Each difference becomes a settings key, an environment
  variable or a CLI flag. The surface grows with every shape, most
  combinations are never tested, and a user can assemble a mix nobody
  designed. It also undercuts
  [ADR#0103](./0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md):
  shared guidance that any user can switch off with a key is no longer shared.
- **Compose.** Each shape is Rust code that picks crates and values and builds
  the agent from them. The shape is fixed when the code is built and tested as
  a whole.

Most of what a shape needs can already be expressed as a Rust value:

- `EmptyContextProvider` in the swappable context registry blanks the
  runtime's context block.
- `RuntimeConfig::new` leaves the finish review, the notes source, the
  session history note and the run clock unset.
- An empty skills section blanks the skills hint.
- `StepBudget.notice` replaces the step-limit notice.
- `LaunchConfig.permission_override` sets the permission mode.

These behaviors had no such value:

- Step pacing: any bounded step budget tells the model how many steps are
  left. Only an unbounded budget silences it.
- History: a turn opens with as much history as a quarter of the usable input
  holds, sheds older turns before a send at four fifths of it, and sheds again
  after the provider refuses a request as too long. None of this can be turned
  off, so "send the whole conversation" cannot be expressed.
- Per-call control: nothing runs around each model call. A hook component
  runs once per turn (`PrepareRequest`), so it cannot replace the messages of
  one call, hear that the provider refused them, or meter that call.

## Decision

### 1. A style is a binary, chosen by which binary runs

A harness style is a separate binary that composes the existing harness crates
in Rust to make the agent behave a specific way. A style is chosen at compile
time: running the style means running its binary.

A style adds no configuration. The TrogonAI CLI gains no settings keys,
environment variables or flags for it. The style binaries accept
`--print-session-id`, `--resume ID` and `--` for session selection and
literal prompts. A private record binds a new CLI session to its
style and workspace in the selected profile. The CLI checks that binding
before loading. Provider, model and credentials come from the existing configuration
loader, unchanged. Everything that makes the style what it is lives in its
code.

The FreeHand binary offers one blocking `bash` tool, keeps both ends of
long output, and uses fallback compaction for long conversations. It prepends
the working directory, guidance and skills to the first user message. It
accepts transcript edits between model calls and reports completed steps
to the model. It requests high reasoning and allows 1,000 steps
without announcing the remaining budget.

The Pi binary offers `read`, `bash`, `edit` and `write`. It keeps the tail of
command output and the head of file reads. It requests medium reasoning
and sets no style step limit. Its system prompt includes workspace guidance,
skills and the working directory.
It can summarize completed steps during a turn and compact older turns.

These choices describe the local binaries. The pinned FreeHand reference
supplies additional environment facts. It reads user
guidance from `~/.freehand/AGENTS.md` and can collect instructions from
a trusted repository root down to the working directory. See the
[style comparison](../architecture/harness/styles.md) for the remaining
differences and how to measure them.

A style is not a Cargo feature of a shared crate. Under
[ADR#0002](./0002-rust-crate-boundaries.md), options that bring different
binaries, runtime behavior and telemetry identity are separate crates, and
Cargo's feature unification cannot model mutually exclusive roles.

### 2. Reusable pieces live in `trogonai-harness-style`, and each style is its own crate

`rsworkspace/crates/harness/trogonai-harness-style` is a library. It holds the
pieces more than one style can use:

- `BashTool` runs an admitted shell command. `BashPresentation` selects
  the declared schema, argument checks, shell invocation and result format.
  The host retains control of authorization and cancellation.
- `ReadTool` reads a range or image. A read that reaches its output
  limit names the next offset independently of shell trimming.
- `EditTool` accepts one exact replacement by default. The Pi
  composition selects `EditPresentation::Pi` to validate a batch against
  one snapshot before writing once. Both presentations keep the same
  operation name, path checks and permission target.
- `ToolWording` can replace a function description and existing parameter
  descriptions. It cannot alter argument types, identity or permissions.
  The style libraries expose `tools_with_wording` and `launch_with_tools`
  so another composition can reuse the same tools and session lifecycle.
  A host can pass a factory that captures launch facts to
  `compose_with_tools`. FreeHand uses the host's login label in its
  Bash description. Tool execution MUST use the host's actual authority
  regardless of any label shown to the model.
- `WriteTool` writes a whole file. `WritePresentation` selects whether
  the declaration closes the object to additional keys.
  A write receipt function renders the requested path and byte count
  after the filesystem operation succeeds. It cannot change authorization
  or the recorded target.
- `OutputShape`: `Middle`, which keeps the head and tail of the output up to a
  character limit, and `Tail`, which keeps the last lines up to a line and
  byte limit.
- `InstructionDiscovery` selects guidance according to an explicit grant,
  a trust decision, a directory walk and an ordered list of file names.
  Without a trust decision the binaries retain workspace-only discovery.
- `Opening` selects first-user placement or system sections, host facts,
  skill roots, name precedence and optional prompt files. Discovery grants
  still bound access. A style can supply a renderer over the selected
  inputs. A resumed session skips the first-user prefix.
- `Meter` and `MeterLine`: one line per model call with the call number,
  context and total tokens, cost and elapsed time.
- `Style`: a plain value naming a style's agent definition, tools, output
  shape, guidance files and where they go, history strategy, step pacing,
  step limit, turn policy, reasoning preference, permission mode, whether the finish-time
  notes check runs, an optional model-call hook, and whether the session
  makes the side call that names it.
- `compose`: turns a `Style` and the production inputs into a
  `LaunchConfig`, the same way the SDK's `prepare` builds one. It registers
  only the style's tools, in the order returned by its factory. The
  default registry continues to order tools by name. The composed launch
  keeps bounded tool output inline so a model without a result retrieval
  tool can see it. The durable copy remains available for replay and the
  configured byte limit still applies. The launch blanks the context
  registry, turns off project
  notes, the session history note, the cache keepalive and, when the style
  says so, the notes review, and sets pacing, history and permission mode.
  A named reasoning preference sets the launch effort override. An automatic
  preference leaves the saved choice in place. The model's capabilities
  determine whether the request includes the requested effort.
- `StyleSession`: runs prompts through the session runtime, puts the guidance
  where the style places it, installs the style's prompt and hook once the
  session directory is known, and collects the answer and the notices.
- `TranscriptFile` and `SessionFiles`: the transcript hook described in
  Decision 6, and where it keeps the transcript and its log inside the
  session's directory.

None of these reads settings, environment variables or flags.

A configured Responses route can select instruction placement, item
representation, tool defaults, reasoning summaries, output limits and a
session cache partition independently. The encoder MUST preserve explicit
tool choices and reduced output bounds. Only same-route replay may carry
provider item identities. A replay identity MUST NOT introduce another
tool call or supply its arguments. The default policy keeps the ordinary
gateway behavior. A style can opt into a distinct summary request budget
without increasing the accepted handoff size. A standalone summary prompt
uses the quoted transcript without replaying a tool-bearing cached prefix.

A style MAY opt into developer-role status messages on configured Responses
routes. The encoder MUST require a matching runtime-authored note. An
imported transcript or user message MUST NOT gain authority by matching
a status prefix or a context tag.

The file tools are new rather than the harness's `read_file`, `edit_file` and
`write_file` under other names. Those are WASM components, and their names
are what admission, the permission rules, mutation journaling and the session's
read tracking key on, so a renamed copy would pass none of those checks as the
original does. A style's own tools pass the gates every tool passes, under the
permission mode the style sets.

Each style is its own crate with its own binary:
`trogonai-harness-freehand` builds `trogonai-freehand`, and
`trogonai-harness-pi` builds `trogonai-pi`. A style crate's library
exposes its style value so tests can drive it without the binary. Names
follow [ADR#0002](./0002-rust-crate-boundaries.md) and placement follows
[ADR#0034](./0034-rust-crate-domain-grouping.md). Dependencies point one way:
style crates depend on the harness crates, and nothing in the default harness
depends on a style.

### 3. A style runs the production turn loop

A style builds a `LaunchConfig` and runs it through the ACP `SessionRuntime`
(`trogonai_harness_acp::embedding::SessionRuntime`). That path already wires
every turn seam into `run_prompt`, so a style gets the session journal,
recovery, admission, permission gates and telemetry of the default harness.
There is no second loop.

Tool calls a style's model makes pass the same step gate and permission review
as the default harness's. A style that runs without approvals says so by
setting the permission mode in code, through `LaunchConfig.permission_override`.

The CLI crate hands a style what `trogonai-agent acp` runs on:
`EntryDeps::embedded_launch` gives the production gateway, secret store,
default model and workspace to compose a launch on, and
`EntryDeps::open_embedded_session` opens the profile's session store for one
session over the native host and returns the future that starts it. Opening
the store blocks, so it happens before any executor runs. The provider, model and credential still
come from the person's existing configuration when the session initializes.

Four small seams make this possible, each off by default:

- `LaunchConfig::with_composed_tools_only` offers the tools the launch
  registered and nothing beside them: no workspace tools, no session tools
  and no host tools a client declares.
- `SessionRuntime::use_prompt_policy` replaces the session's prompt policy.
  A style's system prompt names files inside the session's directory, which
  exists only once the session is open.
- `SessionRuntime::use_model_call_hook` installs a `ModelCallHook` on an open
  session, for the same reason.
- `SessionRuntime::skip_title_call` turns off the side call that names a
  session from its first prompt, which the profile's `session_titles` setting
  would otherwise make. A style whose `title_call` is false sends the provider
  only the conversation's own requests.

### 4. The agent crate gains seams that are Rust values, and each default is today's behavior

| Seam | Set through | Values | Default |
| --- | --- | --- | --- |
| `StepPacing` on `StepBudget` | `LaunchConfig::with_step_pacing` | `Announced`, `Silent` | `Announced` |
| `TurnPolicy` | `LaunchConfig::turn_policy` | Configured Responses presentation and summary options, tool error text, empty reply retries, cutoff continuation, stall allowance and step-limit outcome | Prefixed errors, ordinary reply and progress handling, failure at the limit |
| `HistoryStrategy` on `RuntimeConfig` | `LaunchConfig::with_history_strategy` | `Shed`, `Whole`, `ReserveTokens(n)`, `Summarize { reserve, keep_recent }`, `Fallback { reserve, keep_recent }` | `Shed` |
| `ModelCallHook` | `LaunchConfig::with_model_call_hook`, or `SessionRuntime::use_model_call_hook` on an open session | a hook, or none | none |

- **`StepPacing`.** `Silent` tells the model nothing about its remaining
  steps. The turn still stops at its limit.
- **`HistoryStrategy`.** `Shed` is today's opening budget and shedding.
  `Whole` sends the whole conversation and never drops any of it.
  `ReserveTokens(n)` sends the conversation while the request leaves `n`
  tokens of the window free, and drops older turns once when it does not.
  `Summarize` and `Fallback` open with the full conversation. Both styles
  reserve 16,384 tokens and aim to keep the most recent 20,000. A known
  window enables a strict greater-than threshold at window minus reserve.
  Before another call, fallback adds an estimate of the new assistant
  text to reported input. It can reduce the generation cap to fit the
  measured input, provided a positive output budget remains.
  The session can commit a summary of older completed turns after a
  successful turn. Before the next call within a turn, `HistoryRecovery`
  can also summarize completed exchanges. The agent projects that summary
  into later requests while keeping the original execution record and
  checkpoints. The provider receives no tools on the summary call.
  An eligible overflow can trigger one compact-and-retry for that step.
  Cancellation, an unsafe replay or a second rejection precludes the retry.
  Every strategy still refuses a request that cannot fit at all, before it is
  sent, and gives the person their prompt back.
- **`ModelCallHook`.** It runs around each model call of a turn, retries
  included:
  - `before_call` returns `CallMessages::Keep` or `CallMessages::Replace` with
    the messages the call goes out with instead.
  - `rejected` hears an eligible refusal only when the hook changed the
    messages the call would have sent and replay is safe. The transcript
    hook acts only on a pending, parseable edit. Returning a note sends
    the call once more with the last accepted messages and carries the
    note forward. A refusal of unchanged history leaves the file alone.
  - `after_call` receives a `ModelCallReport` (usage, timing, whether the
    messages were replaced, what was sent and what came back) and may return a
    line for the host to show.
  - `after_step` receives a `ModelStepReport` once a step has completed.
    Its optional note travels separately from tool output and host notices.
    The session keeps the distinction between a note after tools and a
    note after the final answer so replay preserves the prior request.
    Both timestamps come from the host clock.

  Every method's default changes nothing.

Rules for these and any later seam:

- A seam is a Rust value. It is never read from settings or the environment.
- Its default is today's behavior, and with the default the request a turn
  sends stays byte-identical to the request it sent before the seam existed.
- A seam is added only when a style needs a behavior no existing value
  expresses. The host supplies `HistoryRecovery` to a turn. The agent can ask for a
  handoff without owning the provider configuration or the session store.

### 5. A style's prompt is built from agent definition parts

A style builds its system prompt as an `AgentDefinition`
using `AgentDefinition::empty()` with selected parts or
`AgentDefinition::verbatim_system_prompt` for a complete rendered identity
whose final newline matters. Adding another system part restores normal
section joining. The definition digest is then computed and
recorded the same way as the default harness's, and the turn's telemetry
carries it next to the resolved model profile
([ADR#0103](./0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md)
Decision 6). A style that wants no turn guidance or finish review leaves those
parts empty; it does not remove the code that would read them.

### 6. How styles relate to the other harness decisions

#### [ADR#0043](./0043-agent-instructions-ownership-and-shape.md): instruction placement

[ADR#0043](./0043-agent-instructions-ownership-and-shape.md) makes instruction
content and its injection mechanics runtime-owned, carried in the runtime's
settings, with no platform instruction field. It does not fix where a runtime
places instructions. It says that placement belongs to the runtime and lives
in its settings.

The FreeHand style reads `AGENTS.md` at the workspace root, falling back to
`CLAUDE.md` (the order `FREEHAND_INSTRUCTION_FILES` lists), and puts its text
at the start of the first user message it submits. The default harness's
placement, through its project context provider, is not used.

The Pi style prefers `AGENTS.override.md`, then `AGENTS.md` or `AGENTS.MD`,
then `CLAUDE.md` or `CLAUDE.MD`. It strips a leading byte-order mark and
includes the selected file and path in the system prompt. An opening
built with Pi's `OpeningKind::RenderedSystem` uses a `<project_context>`
section. Discovery-only callers retain the `# Project context` heading.
The session prompt policy includes the guidance. Its cached prefix can
therefore differ between workspaces and stays fixed during a session.
The guidance carries the authority of the system prompt.

This is a style-scoped exception to one part of [ADR#0043](./0043-agent-instructions-ownership-and-shape.md): a style's injection
mechanics are fixed in its code and pinned by its binary release, not carried
in settings, because a style has no settings. The ownership rule stands. The
content is still the workspace's own file, and no platform instruction field
is added. The default harness keeps its placement. Placing the guidance in
FreeHand's first user message means:

- The guidance becomes part of the conversation record, journaled with the
  first user turn, and carries the authority of the person's message.
- The system prompt stays identical across workspaces, so its cached prefix
  holds.

#### [ADR#0101](./0101-shared-context-is-checked-before-a-turn-finishes.md): the finish-time check

The FreeHand and Pi styles opt out of
[ADR#0101](./0101-shared-context-is-checked-before-a-turn-finishes.md). They set
no notes source and no finish review, so a turn is never sent back because
shared notes changed, and command effects are not staged. A turn can therefore
finish on notes another writer changed while it ran. Each style accepts this
because its model is meant to see only its own conversation. The opt-out is
scoped to the style: the default harness, and any style that does not say
otherwise, keep [ADR#0101](./0101-shared-context-is-checked-before-a-turn-finishes.md). A style records the checks it drops in its crate
documentation.

#### [ADR#0103](./0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md): styles and profiles

A profile and a style vary different things:

- A **profile** is a per-model difference inside one harness. It is data,
  resolved for each turn from its model route, and it adapts the harness to
  the model.
- A **style** is a whole-harness composition. It is code, chosen at build
  time, and it decides which harness runs, whatever the model.

Both exist because a harness needs both adjustments. A style runs on any
model and still resolves model profiles for wire compatibility and limits.
It never matches on a model name
([ADR#0103](./0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md)
Decision 5). A per-model difference inside a style is a profile entry, not a
branch in the style's code.

A style's prompt changes are not default changes. They change no shipped
definition text and no request the default harness sends, so [ADR#0103](./0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md)'s rule
that guidance stays shared unless a measurement says otherwise still governs
the default harness. A style's results are evidence. Moving anything from a
style into the default goes through the measurement [ADR#0103](./0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md) Decision 1
requires. The drift [ADR#0103](./0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md) warns about, prompt variants falling out of sync
with new tools, is bounded here: a style advertises only its own tools, and
its integration test asserts its exact tool list and system message.

#### [ADR#0104](./0104-recorded-steps-replace-model-calls-only-as-measured-candidates.md) and [ADR#0105](./0105-programs-call-the-model-through-child-sessions-and-keep-session-scoped-values.md): replay and provenance

A `ModelCallHook` that replaces the messages of a call makes the model see a
conversation the journal does not hold.
[ADR#0025](./0025-agent-definition-data-ownership.md) requires a session to
record enough to reconstruct what the model saw.
[ADR#0104](./0104-recorded-steps-replace-model-calls-only-as-measured-candidates.md)
requires the record to say who chose a step.
[ADR#0105](./0105-programs-call-the-model-through-child-sessions-and-keep-session-scoped-values.md)
keeps what a rerun needs in the journal, as content pinned by digest, so a
rerun answers from the record instead of asking again.

What is journaled now:

- The session journal has a `TranscriptAdopted` event. It names the adopted
  conversation by a content reference pinned by its SHA-256 digest, its size,
  and how many model replies it holds. The content is kept beside the log, in
  the session's tool-results store under a name made from the digest, and is
  read back only when its bytes still hash to that digest.
- The event is written when the provider accepts a call that went out with
  messages the hook replaced, and those messages differ from the ones the
  turn would have sent. The conversation kept is what that call sent plus the
  reply the provider gave. A call the provider rejects writes nothing, and a
  turn without a hook writes nothing.
- The event is an ordinary journal commit through the session's writer. A
  session that can no longer be written ends the turn there, before the hook
  hears the answer. When the content cannot be kept for any other reason, the
  turn goes on and the person is told that a reload starts from the turns as
  recorded.
- On reload, the turn's history starts from the latest adopted conversation
  and adds every message the journal recorded after it. Adopted content is
  matched to the journal by its reply count: the conversation is used only
  when the journal still holds the reply it ends on, with the same calls in
  the same order. The adopted system message is kept, so an edit to it
  survives the reload.
- Journals written before the event existed load as before, and a session
  without a hook never writes it, so its requests stay byte-identical.

What is still open:

- The journal does not yet mark the call itself as replaced, as [ADR#0104](./0104-recorded-steps-replace-model-calls-only-as-measured-candidates.md)
  Decision 4 marks a replayed one. The event records what was adopted and
  when, not which step chose it.
- Only a session with a native writable log keeps adoptions. A session whose
  log is portable or absent runs the hook without journaling what it adopts.
- The adopted conversation replaces the history only while a hook is
  installed. A session reopened without one shows the journal's own turns.
- When compaction or shedding has dropped the reply an adoption ends on, the
  session falls back to the journal's own turns. It does the same, and says
  so in its trace, when the adopted content cannot be read back.
- A recovery copy of a session does not yet carry the adopted content beside
  its log.
- Readers older than the event refuse a journal that holds it.

Until the open points above are settled, every style is an experiment. It is
built and run locally and in benchmarks. It is not offered as a platform
runtime and no Agent revision runs on it.

Tool calls the model makes from an adopted transcript are its own calls. They
pass every gate a call from the journaled conversation passes, as
[ADR#0104](./0104-recorded-steps-replace-model-calls-only-as-measured-candidates.md) Decision 3 requires of replayed steps.

## Alternatives Rejected

### Settings keys, environment variables or CLI flags

Rejected. Every shape would add to the CLI's configuration surface, the
combinations would go untested, and any user could switch off guidance that
[ADR#0103](./0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md)
keeps shared.

### Cargo features on one crate

Rejected. Styles are mutually exclusive roles with their own binaries.
[ADR#0002](./0002-rust-crate-boundaries.md) gives those separate crates,
because Cargo unifies features across the dependency graph.

### The SDK facade

Rejected for now. `trogonai-harness-sdk` is read-only by design: it registers
file tools only, in a mode with no process or network access. Adding style
hooks and process tools there widens an experimental public surface that
exists to stay narrow. A builder on the facade can later wrap the same seams.

### WASM hook components

Rejected. A hook component runs once per turn, through `PrepareRequest`. It
cannot reach the history budget, the shedding in the attempt loop, or the
request of a single call. Adopting a transcript needs host file access and a
journal commit. Hook components still suit prompt and
tool changes that hold for a whole turn.

### A second, minimal loop

Rejected. The small loop in the agent crate injects nothing and never
compacts, which is close to the FreeHand shape, but it skips the journal,
recovery, permission gates and replay, so it cannot honor [ADR#0104](./0104-recorded-steps-replace-model-calls-only-as-measured-candidates.md)
Decision 3, which holds every step to the gates a chosen call passes. It stays a loop tests can
compare against, not a place to ship a style.

## Consequences

- Each transcript adoption is a cache miss. A replaced conversation changes
  the messages after the system prompt, so the provider's cached prefix ends
  at the first changed message. A meter line never goes into the system
  prompt.
- Recovery keeps an adopted conversation through the journal, not through the
  hook. The recovery checkpoint stores only the within-turn suffix, and a
  reloaded session rebuilds the rest from the latest `TranscriptAdopted`
  event and the turns journaled after it, even when the style's transcript
  file has changed or is gone. Two gaps remain: a session reopened without a
  hook shows the journal's own turns, and once compaction or shedding drops
  the reply an adoption ends on, the session falls back to those turns.
- Each adoption stores a copy of the whole adopted conversation beside the
  log, so a session that adopts often grows by one conversation per adoption.
  A copy is capped at the tool-results limit; a larger one is not kept, and
  the person is told.
- New seams widen the agent crate's public API. `StepPacing`,
  `HistoryStrategy`, `ModelCallHook` with its call and report types, and their
  `LaunchConfig` builders become promises the loop must keep honoring.
- Styles must keep the default path byte-identical. Every change that opens a
  seam shows that the default harness sends the same requests as before:
  existing prompt-context, turn-opening and pacing tests stay unchanged, and a
  turn without a hook sends what it sent before.
- `HistoryStrategy::Whole` makes requests grow for the whole session, and a
  conversation that outgrows the window is refused before it is sent instead
  of being shed.
- An unknown window disables threshold checks. A reported overflow
  can still trigger recovery. Summary generation costs another model
  call. Failed summaries leave the source history available. A summary
  of open steps is local to the turn. Reopening a session can therefore
  reconstruct a different prefix from its journal.
- Each style's integration test asserts every request it records: the tool
  list, the system message, the absence of runtime-injected context, and the
  first user message. A change in a shared crate that leaks into a style
  fails there.
- The CLI's configuration surface does not grow. Choosing a style means
  choosing a binary, so styles cannot be mixed at run time.
- Each style is another binary to build and release, and another Bazel crate
  target.

## Open Questions

- Whether a style is ever offered as a platform runtime, and if so whether it
  is its own `AgentImplementation` kind under
  [ADR#0025](./0025-agent-definition-data-ownership.md), versioned by its
  binary release.
- Settled: `TranscriptAdopted` carries a content reference pinned by its
  digest, not the content inline. The content lives in the session's
  tool-results store, so the event stays small and the log stays readable
  while the adopted conversation grows.
- Where a style keeps its transcript file: under the session's directory or in
  the workspace.

## References

- [ADR#0002: Rust Crate Boundaries](./0002-rust-crate-boundaries.md)
- [ADR#0025: Agent Definition Data Ownership](./0025-agent-definition-data-ownership.md)
- [ADR#0034: Rust Crate Domain Grouping](./0034-rust-crate-domain-grouping.md)
- [ADR#0043: Agent Instructions Ownership and Shape](./0043-agent-instructions-ownership-and-shape.md)
- [ADR#0101: Shared Context Is Checked Before a Turn Finishes, and Its Effects Wait for the Check](./0101-shared-context-is-checked-before-a-turn-finishes.md)
- [ADR#0103: Model Differences Live in Data Profiles, and Guidance Stays Shared Unless a Measurement Says Otherwise](./0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md)
- [ADR#0104: A Recorded Step Replaces a Model Call Only as a Measured Candidate, and Passes Every Gate a Chosen Call Does](./0104-recorded-steps-replace-model-calls-only-as-measured-candidates.md)
- [ADR#0105: A Code-Mode Program Calls the Model Only Through a Child Session, and Keeps Values Only Within Its Own Session](./0105-programs-call-the-model-through-child-sessions-and-keep-session-scoped-values.md)
