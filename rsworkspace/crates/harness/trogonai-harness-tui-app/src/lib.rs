#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! The interactive terminal application, built as the `trogonai-tui` binary.
//!
//! The application links `trogonai-harness-cli` as a library and hands its
//! runner to the CLI's entry point, so `trogonai-tui` accepts every command
//! `trogonai-agent` does and adds the interactive mode. The CLI itself never
//! depends on the terminal UI crates.
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "inside `interactive` the turn runtime holds the durable turn queue and runs direct commands, while `native_turn_queue` adds methods to the runtime and `owned_direct_command` runs against it (`native_turn_queue` -> `owned_turn_runtime` -> `native_turn_queue` and `owned_direct_command` -> `owned_turn_runtime` -> `owned_direct_command`), so the coupling runs both ways by design"
    )
)]

pub mod interactive;
pub mod interactive_entry;
mod shutdown_report;
pub mod wasm_terminal;

/// Puts the terminal's modes back if the process panics.
///
/// The interactive application switches the terminal into raw mode and the
/// alternate screen; a panic that skipped this would leave the person's shell
/// unusable. Call it once, before anything changes the terminal.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The panic hook is installed once at process start, before any injected environment exists, and needs to know whether tmux hosts the terminal to pick the restore sequence."
    )
)]
pub fn install_terminal_restore() {
    trogonai_harness_host_native::panic_terminal::install_panic_terminal_restore(
        trogonai_harness_render::terminal::abnormal_exit_restore_sequence(
            std::env::var_os("TMUX").as_ref().map(|_| ""),
        ),
    );
}
