# Harness survey: how coding agents handle per-model differences

Part of the model profiles research corpus. Evidence retrieved 2026-12-06
from product source code on GitHub, merged pull requests, and vendor
documentation. Documentation and default branches are mutable; anchors name
the pull requests, commits and paths checked. Claims that could not be
confirmed against a primary source are marked unverified.

The question asked of every product: when models differ (prompt wording,
tool shape, wire quirks, reasoning, limits), where does that difference
live, is it data or code, and what did the project learn by changing it?

## Summary table

| Harness | Prompt per model | Where differences live | Direction of travel |
|---|---|---|---|
| Codex CLI | Fragments in the catalog | `models.json` catalog, refreshed from a server | Scattered slug checks → one catalog |
| opencode | Baseline + per-model plugin that overrides or appends | Plugins + typed `model.compatibility` read by protocol adapters | Full per-model prompts → baseline + measured additions |
| pi | One prompt | Typed compatibility flags, user-overridable | Stayed flag-only |
| Cline | One prompt (act / yolo) | Capability flags | 12 prompt variants → none |
| Roo Code (archived) | Per-model data | `includedTools` / `excludedTools`, reasoning flags | Per-model tool lists partly removed |
| Aider | Nudges per model (`lazy`, `overeager`) | `model-settings.yml`, one row per model and router | Data only |
| OpenHands | Short per-family block appended | `ModelFeatures` + per-family tool presets | Baseline + small additions |
| Cursor | Per model and version | Closed; tool format matched to training | Per-model, A/B tested on live use |
| Goose, Continue, Zed | One prompt (plus a tool-emulation prompt) | Capability check for native tool calling | Capability-gated |

No surveyed harness puts per-model behaviour in a sandboxed plugin such as a
WebAssembly component. WebAssembly appears only at the wire layer, in LLM
gateways (see [Wire-layer plugins](#wire-layer-plugins)).

## Codex CLI (openai/codex)

- Per-model data is a catalog, `codex-rs/models-manager/models.json`, served
  again from a `/models` endpoint with ETag revalidation and a 300-second
  cache. Entries carry `minimal_client_version`, so a new model's settings
  ship without a client release.
- Fields per model include `apply_patch_tool_type` (freeform, function or
  none), `shell_type`, `tool_mode`, `supports_parallel_tool_calls`,
  `truncation_policy`, `context_window`, `auto_compact_token_limit`,
  reasoning levels, `default_verbosity`, and `model_messages` (the
  instruction template and per-mode prompt fragments).
- Unknown models fall back to a generic prompt, no apply_patch tool, byte
  truncation at 10k and a 272k context, with a warning.
- Why it moved:
  - [#1838](https://github.com/openai/codex/pull/1838): "hardcoded OpenAI
    model slug checks spread throughout the codebase, which makes it hard to
    audit" introduced `ModelFamily`.
  - [#7565](https://github.com/openai/codex/pull/7565): "one source of truth
    for models information and config: `ModelsManager`."
  - [#8763](https://github.com/openai/codex/pull/8763) merged `ModelFamily`
    into `ModelInfo`.
- OpenAI's
  [Codex prompting guide](https://developers.openai.com/cookbook/examples/gpt-5/codex_prompting_guide)
  says to use "our exact apply_patch implementation as the model has been
  trained to excel at this diff format".

## opencode (anomalyco/opencode)

- Before July 2026, `session/system.ts` picked a whole prompt by substring of
  the model id (beast, codex, gpt, gemini, anthropic, trinity, kimi or
  default), and `provider/transform.ts` held about 1,400 lines of
  `id.includes(...)` branches: sampling per family, cache-control placement,
  reasoning replay, JSON-schema rewrites.
- Now one baseline prompt plus per-model plugins
  (`packages/core/src/plugin/optimize.ts`) that override it or append to it.
  Wire quirks sit in protocol adapters driven by a typed `model.compatibility`
  object (`reasoningField`, `maxTokensField`, `requireAssistantAfterTool`,
  `zaiToolStream`), with provider, URL and id heuristics as the fallback.
  Model metadata comes from [models.dev](https://github.com/anomalyco/models.dev).
- Tool-call repair is its own plugin (`plugin/tool-input-repair.ts`): it
  coerces only where the schema is unambiguous, maps aliases, and adds a
  `<tool-repair>` note telling the model the right call next time.
- Why it moved, from the pull requests:
  - [#37181](https://github.com/anomalyco/opencode/pull/37181): "keep the
    runner default prompt model-agnostic", select vendor prompts "through
    granular built-in plugins", "remove Beast".
  - [#43752](https://github.com/anomalyco/opencode/pull/43752) (Gemini):
    "Kill the old system prompt, let's see how gemini behaves without it."
  - [#66538](https://github.com/anomalyco/opencode/pull/66538) (Kimi): the
    Kimi prompt was "an old copy of a general-purpose CLI prompt" that
    "skipped the shared harness sections". Terminal-Bench on Kimi K3.1, 77
    trials per side: default 38/77, Kimi prompt 42/77, a difference of −4.9
    points with a 95% interval of [−20.5, +10.4]. Edit errors: 3 with the
    default, 28 with the Kimi prompt. Verdict: "'no measurable effect,
    simpler', not an improvement."
  - [#66711](https://github.com/anomalyco/opencode/pull/66711) (Meta):
    replacing became appending, keeping "only lines that appear in Meta's
    current prompt". Swapping in the default "didn't move pass rate" but
    edit errors rose from 0.4% to about 2%, so the edit rules stayed.
  - [#46864](https://github.com/anomalyco/opencode/pull/46864) replaced a
    300-word autonomy section with two sentences; removed parts "can return
    individually if the corresponding behavior shows up."
  - [#46829](https://github.com/anomalyco/opencode/pull/46829): per-model
    text goes right after the baseline, which "keeps the stable prefix
    contiguous for prompt caching."
- The cost of forked prompts is written into the repository:
  `system-prompt/AGENTS.md` asks anyone editing shared rules to "update the
  other override prompts in this directory too".

## pi (badlogic/pi-mono)

- One system prompt for every model (`coding-agent/src/core/system-prompt.ts`).
- All differences are typed data in
  [`packages/ai/src/providers/compat-schema.ts`](https://github.com/badlogic/pi-mono/blob/main/packages/ai/src/providers/compat-schema.ts):
  `supportsDeveloperRole`, `maxTokensField`, `requiresToolResultName`,
  `requiresAssistantAfterToolResult`, `requiresThinkingAsText`,
  `thinkingFormat`, `cacheControlFormat`, `supportsStrictMode` and others,
  most auto-detected from the base URL.
- Users override any of them in their own `models.json`, including sampling
  parameters per thinking level.

## Cline

- [#5731](https://github.com/cline/cline/pull/5731) (August 2025) added a
  variant registry: generic, next-gen, native-next-gen, gpt-5, native-gpt-5,
  native-gpt-5-1, gemini-3, glm, hermes, devstral, trinity and xs. Each
  variant set a matcher, its prompt sections, its tool list and overrides.
  The PR gives no eval numbers.
- The maintenance cost is documented:
  - [#10200](https://github.com/cline/cline/pull/10200): the GLM, Hermes and
    XS variants had hand-written tool sections, so when `use_subagents` was
    added, GLM-5 "had no knowledge of `use_subagents` and fell back to
    calling `list_files`/`read_file` repeatedly"; "the hardcoded override
    templates must be manually updated whenever a new tool is introduced."
  - [#10270](https://github.com/cline/cline/pull/10270) added a test whose
    only job is catching variants that fell out of sync.
  - [#12209](https://github.com/cline/cline/pull/12209): with a hard-coded
    family allowlist, "newly added models … receive XML prompts until their
    names are manually added."
- By mid-2026 the variants were gone; the SDK prompt
  (`sdk/packages/shared/src/prompt/system/{act,yolo}.ts`) has no model
  checks, and per-model handling is capability flags. Unverified: no stated
  reason for the removal was found; commit 94f5a47a is a squashed "sdk
  migration".

## Roo Code (archived May 2026)

- Per-model data in `packages/types/src/model.ts`: `supportsTemperature`,
  `preserveReasoning`, `includedTools` / `excludedTools`, cache points.
- [#10592](https://github.com/RooCodeInc/Roo-Code/pull/10592) stopped setting
  per-model tool lists for Gemini "so tool selection can be driven by
  router/tool-preference logic."
- [#10284](https://github.com/RooCodeInc/Roo-Code/pull/10284) moved per-turn
  environment text out of user messages for MiniMax, because text after a
  tool result broke reasoning continuity for thinking models.

## Aider

- [`aider/resources/model-settings.yml`](https://github.com/Aider-AI/aider/blob/main/aider/resources/model-settings.yml):
  357 entries of pure data. Axes: `edit_format` (whole, diff, udiff,
  architect), editor and weak model names, `use_repo_map`,
  `use_temperature`, `reasoning_tag`, `extra_params`, `cache_control`,
  `system_prompt_prefix`, and the nudges `lazy` and `overeager`.
- Copy-heavy: the same block repeats for every router that serves a model.

## OpenHands (software-agent-sdk)

- `llm/utils/model_features.py`: a `ModelFeatures` dataclass filled from
  LiteLLM plus substring patterns.
- `context/prompts/sections/static.py` appends a short block per family
  ("avoid unnecessary defensive programming" for Claude, "8–12 word preamble
  before each tool call" for GPT-5).
- Tool presets per family (`preset/{default,gemini,gpt5}.py`): GPT-5 gets
  `apply_patch`.
- Models without native function calling get a text emulation
  (`llm/mixins/non_native_fc.py`).

## Cursor (closed source)

From [Continually improving our agent harness](https://cursor.com/blog/continually-improving-agent-harness)
(2026-04-30):

- "All of our harness abstractions are model agnostic and can be heavily
  customized for every model … custom prompting for different providers and
  even for different model versions."
- "we provision each model with the tool format it had during training":
  patch edits for OpenAI models, string replacement for Anthropic models.
- "When we get early access to a new model … we start from the closest
  existing model's harness and begin iterating."
- Harness variants are A/B tested on live use; baselines are computed
  "per-tool and per-model, because different models may mess up tool calls
  at different rates."

## Small-model modes

| Harness | Gate | Evidence |
|---|---|---|
| Cline `xs` | User opt-in ("compact" prompt) and a local provider | None published |
| Goose `tiny_model_system.md` | Chat template lacks native tool calls, or forced | None published |
| Continue system-message tools | `tool_use` capability | Conflicting docs on whether it is automatic |
| Zed | `supports_tools` flag | No small-model prompt |

None picks a mode from parameter count or model name; every gate is a
capability check, sometimes with a user opt-in.

## Wire-layer plugins

WebAssembly plugins do appear for model differences, but only where wire
formats are translated:

- [Higress ai-proxy](https://github.com/higress-group/higress/tree/main/plugins/wasm-go/extensions/ai-proxy)
  converts OpenAI and Claude requests to roughly 40 providers' formats as a
  Go WebAssembly plugin, including merging same-role messages and mapping
  the developer role to system for providers that need it.
- [Shepherd Model Gateway](https://lightseek.org/smg/main/concepts/extensibility/wasm-plugins)
  runs `on_request` / `on_response` WebAssembly plugins for transformation
  and error normalisation.
- Proxy-Wasm filters in Envoy and Kong are used the same way; reading a body
  copies it into the VM and back
  ([Solo.io](https://www.solo.io/blog/the-state-of-webassembly-in-envoy-proxy-f2b3f)).
- Unverified: Zed's extension manifest appears to have a language model
  provider entry (`LanguageModelProviderManifestEntry`), seen only in a
  third-party wiki.

## Vendor guidance: tuning for weaker models hurts stronger ones

- Anthropic,
  [prompting best practices](https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/claude-prompting-best-practices):
  "If your prompts were designed to reduce undertriggering on tools or
  skills, these models might now overtrigger. The fix is to soften any
  aggressive language." Also: "Instructions such as 'If in doubt, use
  [tool]' cause overtriggering."
- Anthropic,
  [Prompting Claude Fable 5.2](https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/prompting-claude-fable-5-2):
  "some instructions and interventions designed for earlier models raised
  cost, caused side effects, or no longer had an effect."
- OpenAI,
  [GPT-5 prompting guide](https://developers.openai.com/cookbook/examples/gpt-5/gpt-5_prompting_guide):
  a "Be THOROUGH" instruction that helped older models was "counterproductive
  with GPT-5"; "contradictory or vague instructions can be more damaging to
  GPT-5 than to other models."
- OpenAI,
  [Using GPT-5.6](https://developers.openai.com/api/docs/guides/latest-model?model=gpt-5.6):
  "state each rule once"; leaner system prompts raised internal coding-agent
  eval scores by about 10–15% and cut total tokens by 41–66%. Method: remove
  one group of instructions at a time and "rerun the same evals."
- Google,
  [prompting strategies](https://aistudio.google.com/docs/prompting-strategies):
  "Avoid unnecessary or overly persuasive language."
- Anthropic engineering,
  [harness design for long-running apps](https://www.anthropic.com/engineering/harness-design-long-running-apps):
  "every component in a harness encodes an assumption about what the model
  can't do on its own … they can quickly go stale as models improve"; when a
  new model lands, strip pieces "no longer load-bearing."

## Per-turn reminders are not a weak-model device

- Anthropic documents turn-scoped reminders for its strongest models
  ([change tools or instructions](https://platform.claude.com/docs/en/build-with-claude/preserved-thinking/change-tools-or-instructions)):
  a system message with `clear_at: "next_user_message"`.
- The caveat is per model: Claude Sonnet 5.5 "can do the same [ignore as a
  prompt injection] with your own instructions and reminders if they come
  after every tool result", so do not send one after every tool result on
  that model. Without a clear-at header, plain reminders "pile up."
- Codex sends AGENTS.md as user-role messages and sends environment context
  mid-turn only "when it changes"
  ([#29073](https://github.com/openai/codex/pull/29073)).
- Counter-example: Roo Code #10284 above, where per-turn text after tool
  results hurt MiniMax and GLM reasoning models.

## Harness effects depend on the model

- [What Does a Harness Buy? Tokens, Mostly](https://arxiv.org/abs/2610.04433)
  (October 2026): seven models in three harnesses; no harness leads on every
  model, most gaps are 2–5 points (about rerun noise), and one harness is −8
  on one model and +14 on another.
- Unverified: "Do Agent Optimizers Compound?"
  ([2607.14004](https://arxiv.org/abs/2607.14004)) reports an optimised
  system prompt growing from 5 to 195 lines of task-specific lessons that
  transfer badly; seen only through search summaries.
