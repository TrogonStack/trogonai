# Current state: model-specific behaviour in the harness

Part of the model profiles research corpus. Read from `main` at
`a08aa50af` on 2026-12-06. Paths are relative to
`rsworkspace/crates/harness/` unless they start with `rsworkspace/` or
`docs/`. Line numbers drift; the function and constant names are the anchors.

## Summary

No runtime code branches on a model family name. Model differences sit in
five places: catalog tables keyed by name, a few hard-coded model ids,
per-server wire settings on configured providers, a `Capabilities` struct
filled from live catalogs, and a prompt overlay trait that nothing
implements. Behaviour tuned on one model is applied to every model.

## Provider and capability structure

- `StreamProvider` (`trogonai-harness-contracts/src/provider.rs`) streams a
  turn and lists models. `ProviderId` (`trogonai-harness-types/src/provider.rs`)
  is `Gateway`, `Codex`, `Grok` or `Configured(identity)`.
- Wire protocols are per route, not per model:
  `Protocol::{OpenaiChatCompletions, AnthropicMessages, OpenaiResponses}` in
  `trogonai-harness-config/src/configured_provider.rs`, encoded in
  `trogonai-harness-gateway/src/{chat_completions_protocol,anthropic_messages_protocol,openai_responses}.rs`.
- `Capabilities` and `CapabilityResolver`
  (`trogonai-harness-gateway/src/capabilities.rs`) are filled from live
  catalogs (`model_catalog.rs`, `anthropic_models.rs`,
  `chat_completions_models.rs`, `openai_codex_models.rs`,
  `xai_grok_models.rs`) or from `model_metadata` in settings.
  `Capabilities::for_model` is the name-only fallback; its only name-derived
  fact is the `-fast` suffix.
- The WIT provider package
  (`rsworkspace/wit/deps/trogonstack-trogonai-provider-0.1.0/`) admits a
  `stream-provider` world; a provider component is granted exactly one model
  (`trogonai-harness-wasmtime-host/src/component_roles/provider.rs`). This is
  already the plugin slot for wire-level differences.

## Model-specific code today

| Kind | Where | What |
|---|---|---|
| Name-keyed tables | `trogonai-harness-gateway/src/vercel_model_policy.rs` | Context windows per family, `xai/` parallel tool calls. `context_window_size`, `capabilities_for_model` and `resolve_gateway_provider_options` have no non-test callers |
| Name-keyed tables | `trogonai-harness-gateway/src/model_catalog.rs` | Picker ranking and family grouping (opus, sonnet, gpt-5, codex, deepseek, minimax) |
| Resolved profile | `trogonai-harness-types/src/model_profile.rs` (`ModelProfile::for_model`, `ModelProfile::for_route`) | Image limits per `ModelFamily`, read from the model slug (and, for the request image count, the route when the slug names no family) by substring: claude, openai, gemini, grok, zai. The one place image limits and the request user agent read a model name |
| Profile flag | `trogonai-harness-gateway/src/agent_request.rs` | Adds a `user_agent` to the body when `ModelProfile::sends_request_user_agent` is set; only the `model/zai/glm-5.2` profile sets it (exact match) |
| Hard-coded id | `trogonai-harness-gateway/src/premium_latency.rs` | Ultrafast tier allowlist |
| Hard-coded id | `trogonai-harness-agent/src/vision/constants.rs` | One image model for every conversation model |
| Per-server wire setting | `configured_provider.rs` `SystemMessages::Single` | Merge instructions into one leading system message (Qwen's chat template) |
| Per-server wire setting | `chat_completions.rs` `with_setting_hint` | Suggests `system_messages: single` on Qwen's template error text |
| Per-server wire setting | `configured_provider.rs` `ToolChoiceMode`, `ThinkingBinding` | Tool choice sent or omitted; Anthropic thinking-block handling |
| Per-route wire setting | `responses_request.rs` | Grok and Codex differ on the tool gate and parallel calls |
| Capability-driven | `trogonai-harness-images/src/vision_policy.rs`, `trogonai-harness-agent/src/request_shape.rs` | Native images vs the vision tool; effort and fast mode |
| Tuned on one model, applied to all | `trogonai-harness-agent/src/constants.rs` `TURN_GUIDANCE` and the per-turn notes | Measured on qwen3.6-35b-a3b; see [the audit](./qwen-audit.md) |
| Dormant | `trogonai-harness-config/src/prompt.rs` `ModelPromptOverlay` | A per-model prompt slot in the stable prefix; only a test fixture implements it |
| Per agent, with optional per-model layers | `rsworkspace/wit/definitions.wit`, `TROGONAI_AGENT_DEFINITIONS` | The host serves the system prompt sections and `turn-guidance` by name, read once at startup; the native agent's directory may add `families/<family>/` and `models/<model id>/` layers, resolved per turn |

## Not present

- One edit format for every model: `edit_file` with `old_string` /
  `new_string` (`trogonai-harness-tooling/src/mutation_arguments.rs`). No
  `apply_patch` for models trained on it.
- No parsing of tool calls from plain text; malformed arguments go back to
  the model as an error (`trogonai-harness-tooling/src/dispatch.rs`).
- No `temperature`, `top_p` or `top_k` anywhere in the harness.

## Related records

- [ADR#0032](../../adr/0032-model-route-and-credential-binding.md) (draft):
  native model choices stay in runtime-native settings.
- [ADR#0065](../../adr/0065-generation-settings-usage-and-citations-provider-superset.md)
  (draft): a provider-neutral superset of generation settings.
- [ADR#0101](../../adr/0101-shared-context-is-checked-before-a-turn-finishes.md)
  (draft): per-turn guidance notes, measured on two local models.
