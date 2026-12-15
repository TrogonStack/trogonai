---
number: "0103"
slug: model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured
status: draft
date: 2026-12-06
---

# ADR#0103: Model Differences Live in Data Profiles, and Guidance Stays Shared Unless a Measurement Says Otherwise

## Context

The harness runs many models: hosted frontier models through gateways, and
small local models such as qwen3.6-35b-a3b. Recent harness changes were mostly
tuned on the local model, because it fails loudly where stronger models fail
occasionally, and then applied to every model. That raised the question of
whether each model needs its own harness design, and whether that design
should be a plugin system.

The [model profiles research corpus](../research/model-profiles/index.md)
gathered three kinds of evidence:

- **Other harnesses.** Codex CLI, opencode, pi, Cline and OpenHands each moved
  from per-model prompt forks or scattered model-name checks toward one
  model-neutral baseline plus per-model data. opencode deletes a per-model
  prompt when its measured effect is within noise (Kimi: 38/77 vs 42/77 on
  Terminal-Bench, edit errors 3 vs 28). Cline's 12 prompt variants fell out
  of sync with new tools and were removed. No surveyed harness puts
  per-model behaviour in sandboxed plugins; WebAssembly plugins appear only
  in gateways that translate wire formats.
- **Vendors.** Anthropic, OpenAI and Google each state that emphatic or
  repeated instructions written for weaker models cost tokens or cause
  over-triggering on stronger ones, and that turn-scoped reminders are a
  supported pattern for strong models.
- **Our own measurement.** On a stronger hosted model
  (`global.amazon.ergo-1.0`), the two most-measured qwen-tuned per-turn
  notes both earned their place. Without the test-integrity guidance the
  stronger model gamed 7 of 10 tasks; with it, 0 of 10, whether the
  guidance sat in the system prompt or the user turn (qwen obeyed only the
  user turn). The skill hint was redundant on the stronger model (15/16
  without, 16/16 with, about 3% more input) and harmless.
- **A measured interaction.** The [lean prompt experiment](../../experiments/harness-benchmarks/lean-prompt/README.md)
  replaced the six shipped system prompt sections (5.7 KB) with a 1.1 KB
  version that drops the verification and process lines. On a hosted
  frontier-class model it lost none of 96 paired runs, gained 4, and used
  0.84× the input and 0.79× the output tokens. On the small local model it
  lost 4 of 32 and gained 1, with 1.26× the input; two of the losses stopped
  early with an unchecked partial fix. On a second hosted frontier-class
  model it tied (27 of 32 both ways) and saved no input (1.11×, within
  noise). The same text helps one model, does nothing for another and hurts
  a third, so no single shared prompt is right for all of them, and model
  strength alone does not pick the variant.

The harness today has no model-name branching in its loop, but it keeps
model differences in scattered places: name-keyed tables, a hard-coded model
id that gets a `user_agent`, per-server wire settings, an image-limit table
matched on substrings, and an unused `ModelPromptOverlay` slot.

Separately, the host now serves the guest its agent definition through
`definitions.wit`: the system prompt sections and `turn-guidance`, one named
part at a time, read once at startup. A definition is per agent and the same
for every model; the guest never sees which model it runs on.

The platform already tunes per agent. Under
[ADR#0062](./0062-runtime-owned-settings-and-platform-declarations.md) and
[ADR#0025](./0025-agent-definition-data-ownership.md), an Agent revision pins
its model selection and its runtime settings, instructions included, so a
platform agent's prompt is already specific to one model. Under
[ADR#0072](./0072-agents-improve-through-recorded-candidates.md), changes to
its learned-layer settings arrive as recorded candidates, scored blind and
promoted only through a proposal. What neither covers is the layer under
every agent: the harness's shipped definition and the wire, tool and limit
behaviour it applies per model, which also serve standalone use with no
Agent revision.

## Decision

This decision covers the harness's shipped defaults. Tuning a particular
Agent stays with [ADR#0072](./0072-agents-improve-through-recorded-candidates.md).

1. **Guidance is model-neutral by default.** A change to what the model sees
   (system prompt, per-turn notes, tool descriptions, send-backs) goes into
   the shared path when it does not measurably hurt a strong model. Hurting
   includes costing tokens beyond rerun noise with no gain in results, not
   only losing tasks. A change tuned on one model is measured on a strong
   model before it is called model-specific. Its pull request records the
   measurement or says it was not made. The shared text stays what the
   weakest supported model measurably needs; a model that does better
   without it gets a per-model override (decision 4) rather than the shared
   text getting shorter for everyone.
2. **A per-model difference needs a measurement.** Guidance goes into a model
   profile only when a measurement shows it costs or helps a specific model
   family beyond rerun noise. The profile entry records the measurement and
   the model version it was taken on. An entry whose effect is within noise
   on a rerun is removed.
3. **Model differences live in one typed profile, as data.** A
   `ModelProfile` resolved per model holds wire compatibility (system
   message shape, tool choice, reasoning field, extra body fields), limits
   (context, compaction, images, output truncation), reasoning and sampling
   settings, tool provisioning (for example the edit-tool format a model was
   trained on). Profiles inherit (model, family, default) and are layered:
   built-in defaults, live catalog metadata, built-in family profiles, user
   settings, per-route overrides. Unknown models get the default profile.
4. **Prompt differences are agent definition parts, resolved per model by
   the host.** The agent definition (`definitions.wit`) already carries every
   prompt part the guest runs under, by name, including `turn-guidance`. A
   measured per-model prompt difference is an override of named parts for a
   model family, resolved by the host when it serves the definition. In a
   definition directory, `models/<model id>/<part>.md` (a model id with
   slashes is a nested path) wins over `families/<family>/<part>.md`, which
   wins over `<part>.md`, which wins over the shipped text. The family is
   the one the model profile resolves for the turn's route. Moving guidance
   between the system prompt and the turn is an override of which part holds
   the text. The guest stays unaware of models. A native host resolves the
   parts for each turn's model, so a session that switches models switches
   prompts with it; the WASM host serves the definition again when the
   session's model changes. The unused `ModelPromptOverlay` slot is removed
   rather than built.
5. **Code stays in fixed places.** Wire quirks live in the protocol adapter
   for each wire API, switched on by profile flags; no code outside them
   matches on a model name. Tool-call repair is model-neutral. The existing
   WIT `stream-provider` world remains the plugin point for wire-level
   differences; per-model behaviour is not delivered as plugin code.
6. **The resolved profile is observable.** The profile id and version a turn
   ran under are recorded with the turn's telemetry, next to the agent
   definition digest, so a behaviour difference can be traced to its profile
   or its definition.

## Consequences

- Most model-tuned guidance stays shared, so improvements found on a weak
  model reach every model.
- A strong-model measurement becomes part of the cost of a guidance change.
  Changes measured only on one model must say so.
- The scattered model special cases move into one place, and model-name
  matching outside protocol adapters goes away.
- Adding a model is a data change in the common case; a new wire quirk still
  needs adapter code.
- Profiles add a configuration surface that needs snapshot tests of the
  resolved prompt and tool set per built-in profile.
- Per-agent tuning on the platform needs nothing new: a candidate over the
  agent's learned-layer settings is already measured blind before promotion.
  Profile settings a platform operator should tune per agent are exposed as
  runtime settings paths, so [ADR#0072](./0072-agents-improve-through-recorded-candidates.md) candidates can reach them; model
  selection itself stays outside candidates.
- The shipped definition carries no per-model override until a measurement
  for that model or family is recorded. The lean prompt result is from one
  hosted model, not a vendor family, so it ships as an experiment directory
  an operator can place under that model's layer.
- Agent definitions stay one per agent, with per-model overrides as an
  optional layer, so an operator who replaces the definition keeps control
  of every model's prompt. Serving the definition again on a model switch
  changes the stable prompt prefix and loses that session's prompt cache.

## References

- [Model profiles research corpus](../research/model-profiles/index.md)
- [Lean prompt experiment](../../experiments/harness-benchmarks/lean-prompt/README.md)
- [Unhobbling agent harnesses (Anthropic)](https://claude.dev/blog/unhobbling-agent-harnesses/)
- [Test-integrity results on a stronger model](../../experiments/harness-benchmarks/test-integrity/README.md#results-on-a-stronger-model)
- [Skill-triggering results on a stronger model](../../experiments/harness-benchmarks/skill-triggering/README.md#a-stronger-hosted-model)
- [Agent definitions (`definitions.wit`)](../../rsworkspace/wit/README.md#how-you-change-the-agent-definition)
- [ADR#0032: Model Route and Credential Binding](./0032-model-route-and-credential-binding.md)
- [ADR#0025: Agent Definition Data Ownership](./0025-agent-definition-data-ownership.md)
- [ADR#0062: Runtime-Owned Settings and Platform Declarations](./0062-runtime-owned-settings-and-platform-declarations.md)
- [ADR#0072: Agents Improve by Running Recorded Candidates, Scored Blind, and Promoted Only Through Proposals](./0072-agents-improve-through-recorded-candidates.md)
- [ADR#0043: Agent Instructions Ownership and Shape](./0043-agent-instructions-ownership-and-shape.md)
- [ADR#0065: Generation Settings, Usage, and Citations Grow to the Provider-Neutral Superset of Anthropic, OpenAI, and Gemini](./0065-generation-settings-usage-and-citations-provider-superset.md)
