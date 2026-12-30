#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! The `trogonai` command line: the non-interactive command surface, the headless
//! `trogonai-agent ask` runner, and the entry point that dispatches the launcher, capture,
//! control, and explicit `trogonai-agent tui` modes before the command surface runs.

#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the `ask`, `entry` and `surface` modules name one another's seams and value types (`ask` -> `entry` -> `surface` -> `ask`), and inside `ask` the run, bridge, MCP, subagent and presenter modules share the run context and call back into one another, so the coupling runs both ways by design"
    )
)]

/// The component `$name` this binary carries, `$wasm`, with the code a release
/// precompiled from it, `<stem>.cwasm`, when the build was given that code
/// (see `build.rs`).
#[cfg(all(
    any(
        trogonai_embedded_tool_components,
        trogonai_embedded_check_tool,
        trogonai_embedded_contract_checker,
        trogonai_embedded_contract_approver,
        trogonai_embedded_herdr_hook,
        trogonai_embedded_hosted_acp,
        trogonai_embedded_otlp_exporter
    ),
    not(trogonai_embedded_precompiled_tool_components)
))]
macro_rules! embedded_component {
    ($name:expr, $wasm:expr, $stem:literal) => {
        ::trogonai_harness_host_native::EmbeddedComponent::new($name, $wasm)
    };
}

/// The component `$name` this binary carries, `$wasm`, with the code a release
/// precompiled from it, `<stem>.cwasm`, when the build was given that code
/// (see `build.rs`).
#[cfg(trogonai_embedded_precompiled_tool_components)]
macro_rules! embedded_component {
    ($name:expr, $wasm:expr, $stem:literal) => {
        // SAFETY: the release that built this binary compiled this code from
        // the component embedded beside it, for the shared component engine (see
        // `build.rs` and `mise run harness:release`).
        unsafe {
            ::trogonai_harness_host_native::EmbeddedComponent::new($name, $wasm).with_precompiled(include_bytes!(
                concat!(
                    env!("TROGONAI_EMBEDDED_PRECOMPILED_TOOL_COMPONENTS"),
                    "/",
                    $stem,
                    ".cwasm"
                )
            ))
        }
    };
}

pub mod ask;
pub mod builtins;
pub mod check_component;
pub mod command_shell;
mod constants;
mod contract_approver_selection;
mod contract_checker_selection;
pub mod definitions_selection;
pub mod doctor;
pub mod entry;
mod execution_backend;
pub mod hook_component_selection;
pub mod host_budget;
pub mod host_context;
pub mod http_capture;
mod json_object;
pub mod lsp_component_selection;
pub mod otlp_export_selection;
pub mod replay;
pub mod script_sandbox_selection;
pub(crate) mod session_journal_selection;
pub mod session_seams;
pub mod surface;
mod tls_roots_selection;
pub mod tool_component_selection;
