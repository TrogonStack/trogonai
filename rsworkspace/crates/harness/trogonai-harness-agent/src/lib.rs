#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! The agent turn loop.
//!
//! The loop owns no I/O of its own. It drives a
//! [`trogonai_harness_contracts::StreamProvider`] and a [`trogonai_harness_tooling::Dispatcher`], both
//! injected, which is what lets it be tested against a scripted provider with no
//! network and no filesystem.
//!
//! # Tests
//!
//! The tests that run a file tool load its component, so they are ignored until
//! `mise run harness:components` has built them.

#![forbid(unsafe_code)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the turn loop, its checkpoints, the runtime dependencies and the child-session adapters each name the others' types, so the coupling runs both ways by design"
    )
)]

pub mod answer_accepted;
pub mod app_auth_runtime;
pub mod app_lifecycle;
pub mod app_mcp_runtime;
pub mod app_process_runtime;
pub mod app_worker_runtime;
pub mod assistant_stream;
pub mod attempt_disposition;
pub mod attempt_failure;
pub mod attempt_loop;
pub mod attempt_outcome;
pub mod attempt_request;
pub mod builtin_prompt;
pub mod cancelled_rows;
pub mod change_admission;
pub mod checkpoint;
pub mod command_result_mapping;
pub mod compaction_metrics;
pub mod compaction_policy;
pub mod compaction_quality_fixtures;
pub mod compaction_trace;
pub mod configured_route;
mod constants;
pub mod context_compaction;
pub mod context_compaction_commit;
pub mod context_compaction_plan;
pub mod context_compaction_state;
pub mod context_compaction_transaction;
pub mod context_contract;
pub mod context_gate;
pub mod context_overflow_retry;
pub mod context_rule_report;
pub mod contract_gate;
pub mod credential_renewal;
pub mod diagnostics;
pub mod executed_call;
pub mod execution_memory;
pub mod external_subscription;
pub mod external_work;
pub mod failure_diagnostic;
pub mod file_change;
pub mod file_mutation_execution;
pub mod finalization;
pub mod gateway_step;
pub mod history_recovery;
pub mod http_error_ending;
pub mod image_location_notes;
pub mod input_interrupt_runtime;
pub mod input_question_runtime;
pub mod input_queue_runtime;
pub mod interrupted_repeat;
pub mod interruption;
pub mod journaled_provider;
pub mod kernel_checkpoint;
pub mod kernel_snapshot;
pub mod language_diagnostics;
pub mod launch_config;
pub mod lifecycle;
pub mod live_authority;
pub mod local_usage;
pub mod loop_;
pub mod loop_state;
pub mod model_cache_runtime;
pub mod model_call_hook;
pub mod model_call_plugin;
pub mod model_catalog_metrics;
pub mod network_record;
pub mod notes_review;
pub mod observation;
pub mod parallel_execution;
pub mod permission_ladder;
pub mod permission_recovery;
pub mod permission_review;
pub mod portable_journal;
pub mod project_context;
pub mod project_notes;
pub mod prompt_context;
pub mod prompt_queue;
pub mod prompt_recovery;
pub mod provider_admission;
pub mod provider_calls;
pub mod provider_failure_ending;
pub mod provider_stream_failure;
pub mod question_answer;
pub mod question_prompt;
pub mod question_tool;
pub mod recovery;
pub mod recovery_pause;
pub mod render_metrics;
pub mod repeated_reads;
pub mod replay_ownership;
pub mod request_image_budget;
pub mod request_shape;
pub mod retry_delay;
pub mod review_turn;
pub mod route_recovery_line;
pub mod route_recovery_record;
pub mod route_status;
pub mod run_clock;
pub mod run_command_tool;
pub mod runtime_config;
pub mod runtime_context;
pub mod runtime_deps;
pub mod runtime_execution_memory;
pub mod runtime_preparation;
pub mod script_change;
pub mod script_progress;
pub mod script_refusal;
pub mod script_run;
pub mod search_worker;
pub mod session_events;
pub mod session_history;
pub mod session_spend;
pub mod skill_call_preparation;
pub mod snapshot_ownership;
pub mod startup_skills;
pub mod startup_state;
pub mod steering_guidance;
pub mod step_dispatch;
pub mod step_epilogue;
pub mod step_gate;
pub mod step_journal;
mod step_pace;
pub mod step_run;
pub mod stop_policy;
pub mod stream_settled;
pub mod subagent;
pub mod subagent_adapter;
pub mod subagent_execution;
pub mod subagent_progress;
pub mod telemetry;
pub mod terminal_input;
pub mod tool_admission;
pub mod tool_batch;
pub mod tool_contracts;
pub mod tool_history_projection;
pub mod tool_preparation;
pub mod tool_presentation;
pub mod tool_progress;
pub mod tool_request_normalization;
pub mod tool_runtime;
pub mod tool_schema_advertisement;
pub mod turn_call_ids;
pub mod turn_context;
pub mod turn_driver;
pub mod turn_execution;
pub mod turn_failed;
pub mod turn_interrupted;
pub mod turn_loop;
pub mod turn_opening;
pub mod turn_pause;
pub mod turn_telemetry;
pub mod vision;
pub mod worker_event;
pub mod worker_history;
pub mod worker_history_publication;
pub mod worker_runtime;
pub mod worker_state;
pub mod worker_work;
pub mod workspace_tools;

pub use checkpoint::{
    AGENT_TRACE_SCOPE, CheckpointNotWritten, CheckpointNotWrittenError, InterruptedTurn, ROUTE_FAILURE_DETAIL_BYTES,
    RecoveryAttempts, RecoveryDecision, RecoveryRoute, RecoveryState, StreamProgress, checkpoint_action,
    effective_recovery_tool_evidence, is_retryable_model_status, is_terminal_provider_executed_completion,
    network_recovery_instruction, paused_required_action, persist_recovery_checkpoint, provider_failure_replay_safe,
    recovery_tool_evidence, route_failure_detail, semantic_attempt_limit,
};
pub use compaction_metrics::{Event as CompactionEvent, RING_CAPACITY as COMPACTION_RING_CAPACITY};
pub use compaction_trace::{
    CompactionJournal, SessionTraceJournal, safe_provider_error_detail, trace_compaction_event,
    trace_compaction_failure, trace_compaction_log,
};
pub use diagnostics::SessionDiagnostics;
pub use lifecycle::{
    AttentionRequiredCheckpoint, BlockedSettlement, LifecycleContext, PostTurnEndCheckpoint, PreToolUseCheckpoint,
    PreparedToolBlockKind, PreparedToolCall, StopCheckpoint, TurnCancelledError,
    dispatch_attention_required_checkpoint, dispatch_post_turn_end_checkpoint, dispatch_prepare_request_checkpoint,
    dispatch_session_end, dispatch_session_start, dispatch_stop_checkpoint, dispatch_turn_start_checkpoint,
    prepare_tool_call,
};
pub use loop_::{Agent, AgentError, AgentEvent, TurnLimit, TurnReport};
pub use recovery::{
    AttemptState, ContinuationProbe, ContinuationProbeOutcome, Decision, Delivery, Evidence, FailureCause,
    MAX_PROVIDER_ATTEMPTS, MAX_RATE_LIMIT_WAIT, MAX_RETRY_AFTER, OutputEvidence, PAUSE_RETRY_AFTER, RequiredAction,
    RetryPacing, Strategy, ToolEvidence, decide, exact_continuation_overlap, probe_continuation_extension, retry_delay,
    should_disable_fast_route,
};
pub use render_metrics::{Event as RenderEvent, Kind as RenderKind, RING_CAPACITY, RenderTrace};
