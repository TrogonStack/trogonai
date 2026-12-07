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

The harness today has no model-name branching in its loop, but it keeps
model differences in scattered places: name-keyed tables, a hard-coded model
id that gets a `user_agent`, per-server wire settings, an image-limit table
matched on substrings, and an unused `ModelPromptOverlay` slot.

## Decision

1. **Guidance is model-neutral by default.** A change to what the model sees
   (system prompt, per-turn notes, tool descriptions, send-backs) goes into
   the shared path when it does not measurably hurt a strong model. A change
   tuned on one model is measured on a strong model before it is called
   model-specific. Its pull request records the measurement or says it was
   not made.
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
   trained on), and measured prompt additions with their placement.
   Profiles inherit (model, family, default) and are layered: built-in
   defaults, live catalog metadata, built-in family profiles, user settings,
   per-route overrides. Unknown models get the default profile.
4. **Code stays in fixed places.** Wire quirks live in the protocol adapter
   for each wire API, switched on by profile flags; no code outside them
   matches on a model name. Tool-call repair is model-neutral. The existing
   WIT `stream-provider` world remains the plugin point for wire-level
   differences; per-model behaviour is not delivered as plugin code.
5. **The resolved profile is observable.** The profile id and version a turn
   ran under are recorded with the turn's telemetry, so a behaviour
   difference can be traced to its profile.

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

## References

- [Model profiles research corpus](../research/model-profiles/index.md)
- [Test-integrity results on a stronger model](../../experiments/harness-benchmarks/test-integrity/README.md#results-on-a-stronger-model)
- [Skill-triggering results on a stronger model](../../experiments/harness-benchmarks/skill-triggering/README.md#a-stronger-hosted-model)
- [ADR#0032: Model Route and Credential Binding](./0032-model-route-and-credential-binding.md)
- [ADR#0043: Agent Instructions Ownership and Shape](./0043-agent-instructions-ownership-and-shape.md)
- [ADR#0065: Generation Settings, Usage, and Citations Grow to the Provider-Neutral Superset of Anthropic, OpenAI, and Gemini](./0065-generation-settings-usage-and-citations-provider-superset.md)
