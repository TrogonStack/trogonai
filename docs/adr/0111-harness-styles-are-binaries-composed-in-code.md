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
environment variables or flags for it, and a style binary reads none of its
own. Provider, model and credentials come from the existing configuration
loader, unchanged. Everything that makes the style what it is lives in its
code.

The first style resembles FreeHand: one blocking `bash` tool, command output
cut in the middle by characters, no step pacing, the whole conversation sent
on every call, no runtime-injected context, the workspace's guidance file in
the first user message, and a transcript the person can edit between model
calls. The second style resembles Pi: four tools (`read`, `bash`, `edit` and
`write`), output cut at the tail, a short system prompt that ends with the
workspace's guidance, no step limit, and the older history summarized once a
turn ends with its last request within a token reserve of the window.

A style is not a Cargo feature of a shared crate. Under
[ADR#0002](./0002-rust-crate-boundaries.md), options that bring different
binaries, runtime behavior and telemetry identity are separate crates, and
Cargo's feature unification cannot model mutually exclusive roles.

### 2. Reusable pieces live in `trogonai-harness-style`, and each style is its own crate

`rsworkspace/crates/harness/trogonai-harness-style` is a library. It holds the
pieces more than one style can use:

- `BashTool`: runs a command to completion in its own process group, kills the
  group when the timeout passes, and returns the combined output with an exit
  and elapsed-time footer.
- `ReadTool`, `EditTool` and `WriteTool`: read lines of a text file, replace
  one exact piece of text in it, and write it whole. Each takes a path that
  must resolve inside the workspace root, and `ReadTool` shapes what it
  returns with the style's `OutputShape`.
- `OutputShape`: `Middle`, which keeps the head and tail of the output up to a
  character limit, and `Tail`, which keeps the last lines up to a line and
  byte limit.
- The instruction loader (`load_instructions`, `Instructions`): finds the
  first guidance file a style lists that exists at the workspace root and
  reads it whole.
- `Meter` and `MeterLine`: one line per model call with the call number,
  context and total tokens, cost and elapsed time.
- `Style`: a plain value naming a style's agent definition, tools, output
  shape, guidance files and where they go, history strategy, step pacing,
  step limit, permission mode, whether the finish-time notes check runs, an
  optional model-call hook, and whether the session makes the side call that
  names it.
- `compose`: turns a `Style` and the production inputs into a
  `LaunchConfig`, the same way the SDK's `prepare` builds one. It registers
  only the style's tools, blanks the context registry, turns off project
  notes, the session history note, the cache keepalive and, when the style
  says so, the notes review, and sets pacing, history and permission mode.
- `StyleSession`: runs prompts through the session runtime, puts the guidance
  where the style places it, installs the style's prompt and hook once the
  session directory is known, and collects the answer and the notices.
- `TranscriptFile` and `SessionFiles`: the transcript hook described in
  Decision 6, and where it keeps the transcript and its log inside the
  session's directory.

None of these reads settings, environment variables or flags.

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
| `HistoryStrategy` on `RuntimeConfig` | `LaunchConfig::with_history_strategy` | `Shed`, `Whole`, `ReserveTokens(n)`, `Summarize { reserve }` | `Shed` |
| `ModelCallHook` | `LaunchConfig::with_model_call_hook`, or `SessionRuntime::use_model_call_hook` on an open session | a hook, or none | none |

- **`StepPacing`.** `Silent` tells the model nothing about its remaining
  steps. The turn still stops at its limit.
- **`HistoryStrategy`.** `Shed` is today's opening budget and shedding.
  `Whole` sends the whole conversation and never drops any of it.
  `ReserveTokens(n)` sends the conversation while the request leaves `n`
  tokens of the window free, and drops older turns once when it does not.
  `Summarize { reserve }` sends the whole conversation like `Whole`. Once a
  turn ends on its own (not cancelled, not failed) and its last request
  reported at least the window less `reserve` input tokens, the session
  summarizes every turn before the last one through the existing compaction
  and commits it the way a compaction the person asks for is committed and
  journaled. The summary runs after the turn ends and before its answer is
  returned, so it never interrupts a turn and the next turn starts from it.
  A model whose window the catalog does not name is never summarized, and a
  first turn has nothing older to summarize.
  Every strategy still refuses a request that cannot fit at all, before it is
  sent, and gives the person their prompt back.
- **`ModelCallHook`.** It runs around each model call of a turn, retries
  included:
  - `before_call` returns `CallMessages::Keep` or `CallMessages::Replace` with
    the messages the call goes out with instead.
  - `rejected` hears that the provider refused a call that went out with
    replaced messages. A note it returns sends the call once more with the
    last messages the provider accepted, and adds the note to what the turn
    carries forward.
  - `after_call` receives a `ModelCallReport` (usage, timing, whether the
    messages were replaced, what was sent and what came back) and may return a
    line for the host to show.

  Every method's default changes nothing.

Rules for these and any later seam:

- A seam is a Rust value. It is never read from settings or the environment.
- Its default is today's behavior, and with the default the request a turn
  sends stays byte-identical to the request it sent before the seam existed.
- A seam is added only when a style needs a behavior no existing value
  expresses. The Pi style's summary trigger, `HistoryStrategy::Summarize`,
  was added under these rules.

### 5. A style's prompt is built from agent definition parts

A style builds its system prompt as an `AgentDefinition`
(`AgentDefinition::empty()` with the parts it wants), never as a string
assembled outside the definition. The definition digest is then computed and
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

The Pi style reads the same files in the same order and appends the text to
its system prompt, under a `# Project context` heading that names the file
(`InstructionPlacement::InSystemPrompt`). The guidance is folded into the
session's prompt policy, so the definition digest every turn records covers
it and says which guidance the model ran under. This trades the cached prefix
for that provenance: the system prompt, and so the cached prefix, now differs
between workspaces and whenever the file changes, though it stays the same
for the life of a session, which reads the file once when it opens. A
style's policy is built from one definition, so it has no per-model prompt
variants to keep. Placing the guidance in the system prompt means it carries
the authority of the system prompt rather than the person's message, and no
user message carries it.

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
- `HistoryStrategy::Summarize` checks the reserve only between turns, so one
  long turn can still outgrow the window and be refused before a request is
  sent. It needs the model's window from the catalog; without it the
  conversation is sent whole for the whole session, as under `Whole`. A
  summary costs one extra model call, and a summary that fails is traced and
  leaves the history whole.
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
