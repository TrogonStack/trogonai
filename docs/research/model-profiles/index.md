# Model profiles research corpus

Different models need different things from a coding-agent harness: prompt
wording, where guidance sits, which edit tool they were trained on, wire
quirks, limits. This corpus asks how the harness should hold those
differences, using three kinds of evidence: how other harnesses do it, where
the harness keeps model-specific behaviour today, and measurements of which
model-tuned changes a stronger model actually needs.

Evidence was gathered 2026-12-06. Where a conclusion here differs from an
accepted record in the [ADR index](../../adr/index.md), the ADR is
authoritative.

## Documents

- [Harness survey](./harness-survey.md): how Codex CLI, opencode, pi,
  Cline, Roo Code, Aider, OpenHands, Cursor and others split per-model
  differences between data and code, why several of them changed course,
  vendor guidance on prompts tuned for weaker models, and where WebAssembly
  plugins appear (only at the wire layer).
- [Current state](./current-state.md): every place the harness behaves
  differently by model today, and the unused per-model prompt slot.
- [Audit of single-model tuning](./qwen-audit.md): harness changes measured
  on one local model and applied to all, grouped by mechanism, with the
  measurements on a stronger model.

## Findings so far

1. The field converged on one model-neutral baseline plus small per-model
   additions, each kept only while a measurement shows it helps. Codex,
   opencode, pi, Cline and OpenHands all moved this way; opencode deletes
   an addition when its measured effect is within noise.
2. Per-model data covers almost every difference: wire compatibility flags,
   limits, reasoning and sampling, tool set and edit format, prompt
   additions and their placement, truncation policy. Code stays in one
   adapter per wire protocol and in model-neutral tool-call repair.
3. No surveyed harness puts per-model behaviour in sandboxed plugins.
   WebAssembly appears only in gateways that translate wire formats, which
   matches the harness's existing WIT `stream-provider` world.
4. Vendors (Anthropic, OpenAI, Google) state that emphatic or repeated
   instructions written for weaker models cost tokens or cause
   over-triggering on stronger ones. Sending guidance in the turn rather
   than the system prompt is documented for strong models too; the content
   and frequency are what need tuning per model.
5. The harness has no model-name branching, but its per-turn notes were
   measured on one local model only. Measured on a stronger hosted model,
   the two most important ones belong in the shared baseline: the
   test-integrity guidance is needed by both models (without it the
   stronger model gamed 7 of 10 runs), and the skill hint is harmless where
   it is redundant. Only the guidance's placement differed by model, and
   the per-turn note works for both. See the [audit](./qwen-audit.md).
6. A model profile layer is still worth building for the differences that
   are real per model (wire compatibility, limits, edit-tool format,
   truncation, reasoning), with prompt additions admitted only when a
   measurement shows a cost or gain on a specific model.
