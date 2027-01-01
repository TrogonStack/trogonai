# Harness WASM policy inventory

This page inventories harness behavior that is compiled into Rust and identifies
which behavior already has a typed WebAssembly contract. It does not claim that
a WIT world is active, linked, or production-ready. The
[component delivery](component-delivery.md) and
[component evidence](component-evidence.md) pages own that acceptance record.

## How to read this page

- **Typed control** means a first-party WIT interface lets a separately loaded
  component participate in a policy while the host keeps the authority named
  here.
- **Coarse replacement** means the policy changes only by replacing the whole
  `core`, `terminal`, or `hosted-acp` guest.
- **Host enforced** means the host owns the final decision, even when a guest
  supplies advice or implements a service.
- **High** means the gap affects request integrity, history, recovery, effect
  safety, or security. **Medium** means the gap affects product flexibility or
  operational policy. **Low** means a whole-guest replacement is already a
  reasonable boundary.

The request, gateway and permission controls below are Rust host APIs.
Only the interfaces named as WIT imports cross the component boundary.

## Product policies

| IDs | Current owner and source symbols | Typed control | Missing policy boundary | Priority |
| --- | --- | --- | --- | --- |
| P01, P02, P03 | `turn_loop::OpenedStep`, `attempt_loop::AttemptLoopTurn`, `finalization::TurnFinalizationGuard`, `runtime_config::TurnPolicy`, `review_turn::StepReviewTurn` | Coarse replacement through `core`, `terminal`, and `hosted-acp` | No selectable policy for step transitions, budgets, pacing, review, acceptance, or refusal | Medium |
| P04 | `model_call_hook::ModelCallHook`, `model_call_plugin::ModelCallPlugin`, `host_native::model_call_component::ModelCallComponent`, `host::model_call_plugin::ModelCallConnector` | `model-call-plugin` sees call identity, request shape, optional excerpts, and usage; it can keep, abort, or append bounded text. Native CLI child hooks receive no excerpts or parent approval state. | No credential, path, instruction, tool argument, attachment, or provider replay input; no arbitrary message rewrite | Low |
| P05 | `tooling::hooks`, `wasmtime_host::component_roles::hook`, `wasmtime_host::hosted::HostedHook` | `pure-hook` and `status-hook` provide lifecycle contracts. `hosted-hooks` exposes turn start, request preparation, pre-tool use, stop and post-turn end | No new event ordering or failure policy; hosted pre-tool-use cannot rewrite arguments | Low |
| P06, P07, P08 | `prompt_queue::QueuedPrompt`, `steering_guidance::SteeringBoundarySource`, `interruption::InterruptionRuntime`, `turn_pause::PausedTurn`, `acp::external_inbox::ExternalInbox` | Typed `agent` session commands cover prompt, steer, cancel, pending input, and replay; `invocation` exposes cancellation | No separate queue ordering, steering boundary, abandoned-turn, wakeup, or external-publication policy | Medium |
| P09 | `config::layers`, `config::settings_validation`, `tooling::builtin_modes`, `guest_runtime` startup selection | `config-store` and `capability-discovery` expose bounded state and a generation-bound catalog | No profile precedence, settings validation, mode selection, or tool visibility strategy | Medium |
| P10, P11, P12, P13 | `builtin_prompt::AgentDefinition`, `prompt_context::build_provider_prompt`, `request_shape::OutputBudget`, `tool_schema_advertisement`, gateway protocol encoders, `hosted::history::HistoryCall` | `definitions` serves named prompt parts; `prepare-request` replaces system prompt or turn guidance; `model-call-plugin` sees a request outline | Rust `RequestPolicy` sets prompt and schema order, dynamic limits, cache suppression and superseded context removal. Redaction, TTL and headers remain provider decisions. | High |
| P14 | `workspace-context::instruction-turn`, `workspace-context::instruction-selection`, agent project-context and runtime-context code | The host owns instruction discovery, limits, source labels, revisions, acknowledgments, and bounded turn facts | Rust `RuntimeContextPolicy` limits git metadata, additional directories and focused test hints. Guests cannot select native roots or instruction discovery order. | High |
| P15, P16, P17, P18, P19 | `prompt_context::history_context_budget_tokens`, `prompt_context::CompactionPlan`, `session_history`, `context_overflow_retry::ContextOverflowRetry`, `history_recovery::HistoryRecovery`, `model_call_hook::AdoptedTranscripts` | With `autoFitContext`, [hosted policy](hosted-acp.md#restrict-history-fitting-and-recovery-with-webassembly) can lower the history budget or veto an opening overflow retry. ACP keeps complete exchanges and requires fresh approval. Durable stores and session writers replace persistence. | `hosted-context-policy` selects complete exchanges and can summarize omitted history with separately granted excerpts. The runtime retains replay projection, transcript adoption, conflict checks and commit. | High |
| P20, P21 | `request_image_budget::RequestImageLimits`, `artifacts`, `images`, `skills::host_catalog::SkillCatalog`, `skills::host_catalog::HostSkill` | Scoped artifact and image services cover verification and capture; `skills-embed` supplies an immutable bounded catalog with per-read grant checks | No image allocation or vision fallback policy; no guest-controlled skill discovery, selection, activation, or installation | Medium |
| P22, P23, P24, P25 | `configured_route::ConfiguredCapabilities`, `gateway::CapabilityResolver`, `model_catalog::CatalogLoader`, protocol request builders, `sse::SseReader`, protocol reducers, `assistant_stream::AssistantStreamObserver` | `stream-provider` replaces a whole provider; `host-provider` gives active guests a host-owned model catalog and stream | No routing or fallback strategy, per-protocol encoder policy, stream decoder or reducer policy, or visible chunk, backpressure, and settlement policy | High |
| P26, P27, P28 | `gateway::retry::decide_setup`, `gateway::stall::StreamStallWatch`, `provider_stream_failure::ProviderStreamFailureKind`, `provider_admission::ProviderAdmission`, `journaled_provider::JournaledProvider`, `session_spend::SessionBudget` | `provider-admission` is a host-minted, single-use delivery authority; provider errors carry delivery ambiguity and retry-relevant causes. Hosted policy can stop recovery from a confirmed opening overflow. | Rust `Attempts::under(GatewayRetryPolicy)` bounds attempts, setup time, delays and stream silence. Delivery classification, renewal, journal ownership and metering stay with the host. | High |
| P29, P30 | `tooling::registry::Registry`, `tooling::advertisement::Advertisement`, `mcp::client` search and selection | Tool worlds export typed definitions and calls; the MCP broker exposes configured servers, paging, search, selection, validation, and calls | No registry composition, alias, normalization, relevance ranking, catalog freshness, or dynamic promotion strategy | Medium |
| P31 | `tool::types::host-execution-policy`, `parallel_execution::leading_parallel_group`, `parallel_execution::ParallelGroupRunner`, `step_dispatch::StepDispatch` | Tool definitions declare read-only or write effect, serial or bounded-read capacity from 1 through 64, and replay policy; the host keeps grouping, order, cancellation, and result order | No guest-selected scheduler strategy or capacity above the host ceiling | Low |
| P32, P33 | `tool_preparation::PreparedCalls`, `repeated_reads::collapse_repeated_reads`, `permissions::classification::ReviewRequest`, `permissions::rule_match::rule_decision_for`, `permissions::auto_review::AutomaticReviewer`, `agent::permission_ladder` | `invocation-context` and `interaction` provide host-minted call authority, single-use human requests, and typed answers | Rust `DuplicateReadPolicy` limits folding and classifier skips. `ApprovalDecisionPolicy` can revalidate or escalate an admission. Rule matching, grants and denials remain authoritative. | High |
| P34 | `workspace-files` staged resources, `host-mutations::staged-mutation`, `tool-roles::staged_mutation::StagedFileMutation`, `tooling::mutation_prepare`, `tooling::mutation_commit` | `workspace-mutation-tool` stages a change, obtains exact approval, and commits once through host authority | No guest-owned commit authority or host fallback; this boundary is intentionally closed | Low |
| P35 | `process-tool`, `check-tool`, `pty-tool`, `tooling::command_route::prepare_authorized_route`, `tooling::command_timeout::effective_command_timeout` | Typed process, check, and PTY worlds expose bounded execution while the host owns commands, allowlists, deadlines, cleanup, and process groups | No guest-selected command policy or sandbox backend | Low |
| P36 | `tooling::clamp_policy`, `tooling::stream_preview`, `host-tools::result-store`, `artifacts`, `tool_history_projection`, `tool_batch::OutputPreparation` | `host-tools`, `result-store`, and `artifacts` expose bounded calls, spills, reads, and search | No result truncation, preview, history projection, output accounting, or presentation strategy | Medium |
| P37, P38, P39 | `tooling::web_search_policy::WebSearchPolicy`, `web_search_normalize`, `web_fetch_cache::WebFetchCache`, `tools::url_policy`, devbox providers, `invocation::interaction` | `http-tool` serves host-granted fetch; the host provider advertises model-level web search capability; interaction requests are typed | No backend selection, URL, cache, HTML conversion, devbox, or complete dialogue-flow strategy | Medium |
| P40 | `script-sandbox`, `agent::script_run::ScriptRunTool`, `agent::script_refusal::ScriptRefusal`, `tooling::script_command` | The script engine sees only host-mediated tool calls and a bounded catalogue; command validation, allowlists, refusal, and effect tracking remain outside the engine | No script command or effect policy inside the sandbox | Low |
| P41 | `language-server`, `host-native::language_services::WasmLanguageServices`, `agent::language_diagnostics::LanguageSurface` | A language-server component offers diagnostics and navigation through host-owned process and workspace imports | No diagnostics timing, trigger, or integration policy | Medium |
| P42 | `mcp-client`, `mcp-client-management`, `mcp-server-next`, `wasmtime-host::mcp_host::McpResources`, `wasmtime-host::native_mcp` | The broker exposes configured servers, generations, selected tools, calls, features, subscriptions, and pending inputs; management is a separate grant | Transport, authentication, trust, retry, continuation, and external process custody stay host enforced | Low |
| P43, P44, P45 | `session::start::StartedSession`, `session::fork::SessionFork`, `session::projection`, `agent::kernel_checkpoint`, `durable-journal-v1`, `durable-worker-v1`, `scheduler-transactions`, `session-writers` | Session stores, journals, workers, writers, and transactions are typed host services | No typed session lifecycle, checkpoint timing, replay, snapshot, crash recovery, worker assignment, lease, queue admission, or transaction-ordering strategy | High |
| P46, P47, P48 | `subagent::admission::AdmissionInput`, `subagent::child_limit::ChildLimit`, `subagent::model_contract`, `subagent::communication_manager::Manager`, `background::notification_queue` | Child and parent turns run through the shared guest runtime; durable worker and journal imports cover persistence | No subagent admission, model contract, workspace isolation, visibility, messaging, approval, supervision, resume, notification, or stale-handle strategy | Medium |
| P49, P50, P51 | `acp::wire::AcpMethod`, `acp::server::Connection`, `commands`, `input::binding`, `render::transcript_painter`, `render::terminal_diff`, `term::rendering` | `core`, `terminal`, and `hosted-acp` replace the complete transport or UI surface; `host-environment` exposes selected terminal and desktop operations | No ACP routing, validation, error mapping, negotiation, command registration, key binding, editor, layout, theme, or rendering policy | Low |
| P52 | `agent::turn_telemetry`, `telemetry::record`, `usage::report`, `telemetry::sink`, `telemetry::exporter`, `host-native::otlp_export::OtlpExport` | Active guests submit finished-operation records to a host sink; an OTLP exporter component delivers a host-granted batch | No guest policy for event selection, span generation, aggregation, spend reporting, or data release | Medium |
| P53 | `upgrade::auto`, `upgrade::checksum`, `upgrade::install::UpgradeHost`, `upgrade::install::InstallRequest` | None | No upgrade selection, download, verification, installation, restart, or executable-replacement role | High |
| P54, P55, P56, P57 | `tools::github`, `tools::browser_shell`, `tools::browser_workspace`, `vision::tool::VisionProvider`, `vision::attempt`, `session::ranking_scan`, `session::summary_scan`, `session::prompt_history_runtime`, `guidance`, CLI doctor and replay | `artifacts` and `images` support vision capture and inspection; session stores expose bounded data; contract checker and approver are separate roles | No GitHub publication, browser filtering, vision retry, session ranking, summary, projection, usage menu, guidance repair, or replay-reporting strategy | Low to medium |

## Host invariants

These policies must remain host enforced. A guest may implement a service or
give advice, but it must not own the final grant, credential, effect, durable
write, or data-release decision.

| IDs | Invariant | Source symbols |
| --- | --- | --- |
| H01 | Engine choice, compilation, ABI checks, component trust, registration, resource ceilings, deadlines, trap isolation, and instance residency | `tool-roles::ResourceBudget`, `tool-roles::load_component`, `tool-roles::check_component_imports`, `wasmtime-host::HostedLimits`, `host-native::ModelCallComponent`, `wasmtime-host::ResidencyOwner` |
| H02 | Process startup, arguments, standard streams, platform environment, clocks, timers, entropy, signals, and shutdown | `host::Host`, `host::HostBuilder`, `host::Capabilities`, `wasmtime-host::main`, `wasmtime-host::stop_signal` |
| H03 | Workspace roots, descriptor safety, path confinement, locks, staged writes, search access, and final mutation authority | `tool-roles::WorkspaceFiles`, `tool-roles::WorkspaceFileLimits`, `tool-roles::StagedMutations`, `tool-roles::StagedFileMutation`, `host-native::NativeFileSystem` |
| H04 | Process creation, shell and PTY ownership, OS sandboxing, Docker isolation, process groups, cleanup, and resource enforcement | `host-native::NativeProcessSpawn`, `exec-docker::DockerBackend`, `host-native::Pty`, `host-native::NativeJobControl` |
| H05 | Network egress, DNS, TLS roots, proxy restrictions, HTTP transport, sockets, callback endpoints, and final allowlists | `tool-roles::NetworkGrant`, `wasmtime-host::DeniedHttp`, `host-native::NativeHttpTransport`, `host-native::LoopbackTransport`, `egress::EgressProxy`, `host-native::ExtraTlsRoots` |
| H06 | Credentials, keychain access, OAuth storage, browser sign-in, refresh authorization, and approved provider identity | `host-native::Keychain`, `wasmtime-host::NativeCredentialProvider`, `wasmtime-host::NativeOauthBackend`, `rap-host::RapHost` |
| H07 | Final capability grants, permission ceilings, human approval authenticity, revocation, tenant separation, and protected receipts | `wasmtime-host::ApplicationAuthority`, `wasmtime-host::PendingApproval`, `wasmtime-host::ApplicationClient`, `tool-roles::CapabilityAuthority`, `tool-roles::CapabilityEpoch` |
| H08 | Storage durability, journals, NATS connectivity, version checks, event publication, writer exclusion, leases, and fencing | `wasmtime-host::JournalGrant`, `wasmtime-host::WriterBackend`, `wasmtime-host::StartupBackend`, `wasmtime-host::TransactionBackend`, `wasmtime-host::NativeSessionBackend` |
| H09 | Artifact storage, result spills, snapshot bytes, images, clipboard, URL launching, terminal devices, window control, and desktop integration | `wasmtime-host::ArtifactService`, `wasmtime-host::NativeSessionBackend`, `host-native::NativeTerminalSessions`, `host-native::NativeTerminalWindow`, `host-environment` |
| H10 | MCP server transport and process custody, subscription connections, language-server grants, and external service lifetimes | `wasmtime-host::McpBrokerHandle`, `wasmtime-host::McpResources`, `wasmtime-host::StreamPermit`, `host-native::WasmLanguageServices`, `host-native::LspComponent` |
| H11 | Final telemetry destination, data-release policy, local usage ledger, package installation, and executable replacement | `host-native::CollectorGrant`, `usage-ledger::SignInLedger`, `upgrade::UpgradeHost`, `upgrade::InstallRequest` |

## Priority order

1. Close the high-priority gaps that affect one request and the next: prefix
   and history policy, compaction and overflow recovery, provider retry and
   ambiguous delivery, permission and idempotency policy, and durable checkpoint
   recovery.
2. Keep host invariants native. Add advice-only or service-only WIT when a
   policy needs customization, but never move H01 through H11 authority into a
   guest.
3. Treat the existing model-call, lifecycle, tool, skill, provider, MCP, LSP,
   durable, and telemetry worlds as the baseline. Extend them rather than
   introducing a second authority path.
4. Add low-priority product roles only when a whole-guest replacement is no
   longer sufficient for the product surface.

The hosted policy can shorten request history without changing the stored
transcript. A changed prefix invalidates dependent provider checkpoints. It cannot retry a timeout or an interrupted
stream. Those cases require a separate delivery decision to avoid duplicate
effects and uncontrolled cost.
