# Harness WebAssembly capability coverage

This reference records actual WebAssembly component support, intentional
profile restrictions, missing wiring, and verification sources across the
harness surfaces: native and hosted ACP, interactive terminal, typed embedding
and direct Rust SDK, subagents, and standalone component roles.

See [component delivery](component-delivery.md) for versions and build tasks,
[component evidence](component-evidence.md) for what each gate proves,
[hosted ACP in a component](hosted-wasm.md) for the single-turn hosted guest,
and [typed session embedding](embedding.md) for the `embed` ABI.

## Execution surfaces

| Surface | World or runtime | Model transport | Tools and file roles | Subagents | Skills | Hooks and plugins |
| --- | --- | --- | --- | --- | --- | --- |
| Native CLI (`trogonai-agent acp`, `ask`) | Native Rust process | Native HTTP gateway and configured providers | 10 WASM file roles (`read_file`, `list_files`, `grep_files`, `glob_files`, `write_file`, `edit_file`, `create_folder`, `delete_file`, `rename_file`, `copy_file`), native shell, built-in Rust tools, MCP, LSP, `run_script` (`djs` or QuickJS WASM) | Full native subagents, optional git worktree isolation | Native roots (`skill` tool) | `pure-hook`, `status-hook`, `model-call-plugin` (parent and child turns), `contract-checker`, `contract-approver`, `otlp-exporter` |
| Headless ACP guest | `core` (`trogonai-core.wasm`) | `host-provider` import (or `stream-provider` role via `--provider-component`) | Admitted host tools and tool-role components; optional `workspace_execute`, MCP client broker, LSP, QuickJS `run_script` | Wired via `WasmBackendFactory` and WIT manager/scheduler imports; no git worktrees | Not declared | Host-selected lifecycle hooks, model-call plugin and bound contract checker via `HostState` |
| Hosted ACP (native and WASM) | Native `hosted-acp` or `hosted-acp` world (`trogonai-hosted-acp.wasm`) | Loopback proxy (native) or `hosted-model` import (WASM); one POST per client approval | Client-owned ACP host tools only (including bounded concurrent reads) | Intentionally absent | Intentionally absent | Opt-in isolated lifecycle hook (`TROGONAI_HOSTED_HOOK_COMPONENT`) for 5 turn events; no argument rewrite, no approval, no multiplexer grant. Optional `hosted-policy` for context fitting and overflow recovery. |
| Interactive terminal guest | `terminal` (`trogonai-term.wasm`) | `host-provider` import (optional `--provider-component`) | Admitted host tools and tool-role components; streaming workspace command via `terminal-host.run-command`, MCP client broker, LSP, QuickJS `run_script` | Wired via `TerminalChildTurn` when `authority-reads` opens; no git worktrees; verified for completion, host-approved reads, denial and cancellation | Not declared (`/skills` refused) | Host-selected lifecycle hooks, model-call plugin and bound contract checker via `HostState` |
| Typed WASM embed | `embed`, `durable-embed`, `durable-bound-embed`, `skills-embed` | `host-provider` import; `durable-bound-embed` requires `host-provider-binding` (`ManagedUserText` pins one prompt) | Same host tools, tool roles, MCP, LSP, and `run_script` path as `core` | Wired via `WasmBackendFactory`; no git worktrees | Opt-in in `skills-embed` only (`host-skills` + `Capability::SkillService`) | Same as `core` |
| Direct Rust SDK | Native Rust facade (`trogonai-harness-sdk`, `trogonai-harness-sdk-native`) | Caller-supplied `StreamProvider` | 4 WASM read/search file roles (`read_file`, `list_files`, `grep_files`, `glob_files`) by default. Opt in to staged `write_file`, MCP, LSP and script execution | Host-issued backend family | Opt-in bounded `SkillCatalog` (`LocalHost::with_skills`) | Opt-in lifecycle hooks, model-call policy and contract checker. `sdk-native` loads explicitly selected components. |

## Capability matrix

Status legend: **Supported** (wired and active), **Opt-in** (requires explicit
host grant, flag, or additive world), **Restricted** (narrowed by design),
**Not wired** (component or contract exists elsewhere, or seam is unset).

| Capability | Native CLI | `core` / `embed` | `hosted-acp` (native & WASM) | `terminal` | Direct Rust SDK | Notes |
| --- | --- | --- | --- | --- | --- | --- |
| Bounded parallel read-only tool groups | Supported | Supported | Supported | Supported | Supported | `step_run` uses `run_bounded_read_only_calls` (`buffer_unordered`) on both native and `wasm32`, including bounded host reads in Ask mode and hosted ACP v1/v2; host executors can still serialize work. |
| File read, list, search, and mutation roles | Supported (10 roles) | Opt-in (`--allow-workspace-files` / `--tool-component`) | Restricted (client-owned) | Opt-in (`--allow-workspace-files` / `--tool-component`) | 4 read/search roles and opt-in staged write | `trogonai-harness-cli` serves all 10 file tools from WASM components (`native` selection refused). `sdk-native` serves `read_file`, `list_files`, `grep_files`, and `glob_files` by default. A host can add `write_file`. |
| Workspace search queries | Glob, grep, candidates | Glob, grep, candidates | Client-owned | Glob, grep, candidates | Glob, grep | `workspace_search` implements `Glob`, `Grep`, and `Candidates` (`trogonai-candidates-tool.wasm`); `SearchQuery::Semantic` returns `Unsupported`. |
| Command, PTY, check, desktop, HTTP tool roles | Native shell and built-in tools | Opt-in (`process-tool`, `pty-tool`, `check-tool`, `desktop-tool`, `http-tool`, or native `workspace_execute`) | Client-owned | Opt-in (same roles + `terminal-host.run-command` streaming) | Not wired (read-only profile) | Native Unix `ShellTool` terminal ownership, process adapters, and startup snapshots are excluded on `wasm32`. Host refuses any tool component duplicating native `workspace_execute`. |
| MCP client broker and `/mcp` | Supported (native MCP + management) | Opt-in (`trogonstack:trogonai-mcp/client@0.2.0`) | Not wired | Opt-in (`client@0.2.0`; `/mcp`, `list`, `resource`, `prompt`) | Opt-in broker for tools | Root worlds import `client`, never `management`. Terminal rejects `add`, `remove`, `auth`, `logout`, `path`, and `reload` as host-only. Runner `--mcp-stdio-config` serves tools only across `core`, `terminal`, and `headless`. |
| Code mode (`run_script`) | Opt-in (`djs` or QuickJS WASM) | Opt-in (`script-runs` + MCP or LSP) | Not wired | Opt-in (`script-runs` + MCP or LSP) | Opt-in `with_script_sandbox` | A sandbox alone does not add `run_script`. The runner accepts `--script-sandbox` on `core`, `terminal` and `headless` with `--native`. |
| Language services (`lsp`) | Opt-in (`trogonai-lsp.wasm`) | Opt-in (`language-sessions`) | Not wired | Opt-in (`language-sessions`) | Opt-in `with_language_services` | The runner accepts `--lsp-component` on `core`, `terminal` and `headless` with `--native`. `load_role_component` keeps `ComponentRole::LanguageServer` contract-only; hosts load `LspComponent` directly. |
| Skills | Supported (native roots) | Opt-in in `skills-embed` only | Not wired | Restricted (`/skills` refused) | Opt-in (`with_skills`) | `WASM_SKILL_ROOT_POLICY` has no ambient roots. `skills-embed` enforces `Capability::SkillService` and `host-skills` on every read; `core`, `embed`, `durable-embed`, `durable-bound-embed`, and `terminal` never declare it. |
| Lifecycle hooks (`hook@0.3.0`) | Opt-in (`pure-hook`, `status-hook`) | Opt-in `host-lifecycle-hooks` | Opt-in (`hosted-hooks`, 5 events) | Opt-in `host-lifecycle-hooks` | Opt-in (`with_lifecycle_hooks`, `LocalHooks`) | `http-hook` is unsupported. Hosted hooks run in an isolated store with no multiplexer grant and cannot rewrite tool arguments or approve calls. |
| [Hosted history and recovery policy](hosted-wasm.md) | Outside hosted mode | Not wired | Opt-in (`hosted-policy-plugin` or `hosted-context-policy-plugin`) | Not wired | Not wired | With `autoFitContext`, `hosted-policy-plugin` sets a numeric history budget and advises whether to retry after overflow. `hosted-context-policy-plugin` can also select complete exchanges and summarize omitted history. Both can veto the single shorter retry. |
| Per-model-call plugin (`model-call@0.1.0`) | Opt-in (parent and child turns) | Opt-in `host-model-call` | Not wired | Opt-in `host-model-call` | Opt-in (`with_model_call_plugin`, `LocalModelCall`) | `TROGONAI_AGENT_MODEL_CALL_COMPONENT` selects the plugin for native CLI `acp` and `ask`. Each child sees only its own request outline. |
| Task contract checker and approver | Opt-in / embedded | Host-bound contract only | Not wired | Host-bound contract only | Opt-in checker (`LocalContractChecker`) | The guest can submit only the exact contract bound by the host. A different workspace, added check, changed baseline or exhausted attempt budget stops evaluation. The SDK requires a checker for a task contract and refuses canonical reopen with an active contract. |
| Journal and durable recovery | Native session log / NATS journal | Opt-in (`guest-journal`; `durable-journal-v1` + `durable-worker-v1` in durable worlds) | Restricted (volatile turn) | Opt-in (`guest-journal` via `--terminal-journal`) | Opt-in (`LocalJournal` / canonical sessions) | Terminal checks journal history before each prompt and requires host recovery on mismatch or unfinished turns; it does not resume in-flight tool calls from the journal. |
| Telemetry and usage | OTLP exporter + local ledger | `telemetry/sink`; no local `usage_ledger` | No telemetry sink | `telemetry/sink`, turn `network` and `/usage`; `TurnAccounting.observation` and `telemetry` unset | No telemetry sink | `ServerHost.usage_ledger` and `ServerHost.home` are `None` in WASM guests. |
| Auth, provider switching, and model catalog | Full native auth and provider switching | Host-managed provider only | Host-pinned loopback route only | Host-managed provider only | Caller-supplied provider | Active guests never import `oauth-store` or `authentication`. On `wasm32`: auth file presence returns missing, auth worker spawn fails, Grok and subscription logins are omitted, saved-provider restore is skipped, ACP provider switching is rejected, `describe_configured_model` and automatic ACP title generation are skipped, and catalog refresh is limited to `CatalogAccess::HostManaged`. |
| Project instructions and web search | Disk `AGENTS.md` + native search | `workspace-context` import; provider-declared web search only | Client-supplied instructions; `NoSearch` | `workspace-context` import; provider-declared web search only | Opt-in `with_context_provider` and `with_search_provider` | `loads_project_instruction_files()` is `false` on `wasm32`. SDK profiles default to empty context and `NoSearch`. |

## Subagent coverage

| Surface | Status | Backend and isolation | Current gaps and limits |
| --- | --- | --- | --- |
| Native CLI (`acp`, `ask`) | Supported | Native session store and scheduler; optional git worktree isolation when git/process is available | Children get an isolated plugin hook without excerpts, session hooks or the parent’s approval state. |
| `core`, `embed`, `durable-embed`, `durable-bound-embed`, `skills-embed` | Supported | `WasmBackendFactory` over WIT `authority-reads`, `scheduler-transactions`, `relationship-records`, `manager-services`, and `session-writers` | `workspace_root` is `None` (no git worktree isolation inside components). |
| `terminal` | Completion and approval verified | `Children::load` and `TerminalChildTurn` (`WasmBackendFactory` + `ParentRead`) gated on `authority-reads::open`; forwards approvals to `Interaction::approve_child` | The embedding client must answer the exact pending approval before it delivers the key to the guest. A key alone grants nothing. Cancellation retires the offer and a new child needs a fresh decision. |
| Direct Rust SDK | Opt-in | `with_subagent_backend` requests a family for the parent session | A refused backend leaves the child tool unavailable. The embedding application owns storage. |
| `hosted-acp` (native & WASM) | Intentionally absent | Single volatile turn with `with_composed_tools_only(true)` | Tools and orchestration remain client-owned. |

## Component profile contracts and role loaders

`CapabilityAuthority` in `trogonai-harness-tool-roles` enforces default-deny
per `ComponentProfile`: every grant starts absent, granting or toggling an
undeclared capability fails with `CapabilityError::Undeclared`, and marking an
ungranted capability available fails with `CapabilityError::NotGranted`.

| Profile | Declared capabilities | Exclusive or omitted boundaries |
| --- | --- | --- |
| `Core`, `Embed` | `ConfigStore`, `PromptHistory`, `SessionStore`, `ResultStore`, `ToolCatalog`, `ToolCall`, `WorkspaceInfo`, `WorkspaceExecute`, `ClipboardRead`, `ClipboardWrite`, `UrlOpen`, `OutboundHttp`, `WorkspaceContext`, `Instructions`, `McpClient` | Identical 15-capability set; omits `Terminal`, `SkillService`, `ProviderTurn`. |
| `SkillsEmbed` | Everything in `Embed` plus `SkillService` (16 total) | Only profile that declares `SkillService`. |
| `Terminal` | Everything in `Core` plus `Terminal` (16 total) | Only profile that declares `Terminal`; omits `SkillService`, `wasi:cli/environment`. |
| `Tool` | `ToolCall` | Standalone tool roles (`pure-tool`, `workspace-read-tool`, `workspace-mutation-tool`, `search-tool`, `process-tool`, `pty-tool`, `http-tool`, `desktop-tool`, `check-tool`). |
| `Provider` | `ProviderTurn` | Only profile that declares `ProviderTurn`; no tool-call or secret grant. |
| `hosted-acp` (standalone world) | Outside `CapabilityAuthority`: links only WASI stdio/clocks/random, `hosted-model`, `hosted-hooks`, `hosted-policy`, `hosted-context-policy` and `hosted-policy-config` | Refuses any other import; enforces linear memory (1 GiB), request body (8 MiB), fuel, and deadline budgets. |

Capabilities never declared on any active `ComponentProfile`: `OauthStore`,
`Interaction`, `MemoryService`, `WebSearch`, and `WebFetch`.

### Role loaders and standalone runner flags

- **Admitted role worlds:** `pure-hook` and `status-hook` (`component_roles::hook`), `stream-provider` (`component_roles::provider`), `mcp-server-next` (`component_roles::mcp`), and the tool-role worlds (`tool_role`).
- **Contract-only or unsupported worlds:** `http-hook`, `http-provider`, legacy `mcp-server`, `authentication.wit`, and `agent-invocation-client` (root worlds import `capability-discovery` only). `ComponentRole::LanguageServer` returns `RegistrationError::ContractOnly` in `load_role_component` while native hosts load `LspComponent` directly.
- **Durable bound profile:** `durable-bound-embed` enforces `BoundRequestProfile::ManagedUserText`, pinning one approved user text prompt and rejecting images, tools, dynamic selections, response formats, and required vision.
- **Runner (`trogonai-harness-wasmtime-host`) flag scope:**
  - `--script-sandbox`, `--lsp-component` and `--mcp-stdio-config` require `--native` on `core`, `terminal` and `headless`.
  - `--terminal-journal`: `terminal` only (refused on `core` and `headless`).
  - `--provider-component` requires `model` on `terminal` and `defaultModel` on `core` and `headless`. It can run without `--native`.
  - `--tool-component` and `--allow-workspace-files`: require `--native`; refuse duplicate tool names including collisions with native `workspace_execute`.

## Intentional restrictions vs missing wiring

### Intentional restrictions

- No product guest imports `wasi:filesystem` or `oauth-store`; `load_component` rejects forbidden imports at load time.
- WASM guests have no ambient filesystem instruction probes, no native shell terminal ownership, no OS sandbox or login shell (`Capabilities` sets `os_sandbox`, `background_processes`, and `terminal` off on `core`/`embed`), no empty-manifest fallback to native tools, and no ambient skill roots.
- WASM ACP omits provider switching, saved-provider restore, automatic title generation, configured-model HTTP probing, Grok, and subscription login actions; catalog refreshes are bounded to `CatalogAccess::HostManaged`.
- WASM subagents run with `workspace_root: None` (no git worktree isolation).
- Hosted ACP hooks cannot rewrite tool arguments, approve calls, or access a terminal multiplexer.
- `durable-bound-embed` narrows requests to `BoundRequestProfile::ManagedUserText`.
- MCP server management remains host-only across root worlds; tool components cannot shadow an already-advertised native tool name.

### Missing wiring and verification gaps

- **Contract checker and approver:** Hosted ACP leaves contract checks to the client. The SDK accepts a checker and has no approver.
- **Model-call plugin:** Hosted ACP leaves per-call policy to the client. Hosted history advice has a separate contract.
- The host must select policy components explicitly. A new guest needs a host that links its policy imports.
- The terminal guest leaves `deferred`, `authority`, `skill_preparer`, `steering`, `semantic`, `checkpoints`, `session_writer`, `TurnAccounting.observation`, and `TurnAccounting.telemetry` unset.
- **Semantic search and remaining native built-in tools:** `SearchQuery::Semantic` returns `Unsupported` in `workspace_search`; native CLI `file_info`, `memory`, `semantic_search`, and `read_tool_result` have no independent tool-role components (`open_file` has `desktop-tool`, and `skill` has `skills-embed` / SDK `HostSkillTool`).
- **Direct Rust SDK scope:** The SDK exposes [explicit service grants](../../../rsworkspace/wit/README.md#host-policies-and-sdk-grants). Policy components grant no file writes. Native server discovery, shell access and MCP management remain outside this profile.

## Verification sources

| Area | Verification command or test target |
| --- | --- |
| WIT declarations and import guard | `mise run harness:wit-check`, `cargo test -p trogonai-harness-wasmtime-host --test import_guard` |
| Profile capability contracts and auth boundaries | `cargo test -p trogonai-harness-wasmtime-host --test profile_capability_contract`, `cargo test -p trogonai-harness-wasmtime-host --test auth_contract`, `cargo test -p trogonai-harness-tool-roles --lib boundary::tests` |
| Role registration and runner CLI flags | `cargo test -p trogonai-harness-wasmtime-host --test role_registration`, `cargo test -p trogonai-harness-wasmtime-host --bin trogonai-harness-wasmtime-host` |
| Hosted ACP (native and WASM, v1/v2, parallel reads, hooks, history policy) | `mise run github:workflows:ci-cargo:hosted-acp-tests`, `cargo test -p trogonai-harness-wasmtime-host --test hosted_acp` |
| Core ACP and typed embed (including subagents and durability) | `cargo test -p trogonai-harness-wasmtime-host --test acp_component --test typed_embedding --test typed_embedding_permissions --test durable_component_lifecycle --test host_provider_binding_lifecycle` |
| Direct SDK policy capabilities | `cargo test -p trogonai-harness-sdk --test policy_capabilities`, `cargo test -p trogonai-harness-sdk-native --test policy_components` |
| Opt-in skills (`skills-embed` and Rust SDK) | `cargo test -p trogonai-harness-wasmtime-host --test skills_embed`, `cargo test -p trogonai-harness-sdk --test host_skills`, `cargo test -p trogonai-harness-sdk-native --test host_skills` |
| Terminal guest (tools, MCP, history, usage, journal) | `cargo test -p trogonai-harness-wasmtime-host --test terminal_component_pty --test terminal_tools_acceptance --test terminal_mcp_component --test terminal_history_component --test terminal_usage_component --test guest_services_component` |
| Tool roles (file, search/candidates, process, PTY, desktop, HTTP) | `cargo test -p trogonai-harness-wasmtime-host --test workspace_read_tool --test list_files_tool --test search_tool --test search_tool_component --test mutation_tool --test mutation_tool_component --test process_tool_component --test pty_tool_component --test desktop_tool_component --test http_tool` |
| Native CLI tool roles and model-call plugin | `cargo test -p trogonai-harness-cli --test native_tool_components --test model_call_component` |
| Additional component tests (LSP needs Python and rust-analyzer, Herdr needs the hook guest) | `cargo test -p trogonai-harness-wasmtime-host --test language_services_component -- --ignored`, `cargo test -p trogonai-harness-wasmtime-host --test hook_component -- --ignored` |
