//! Native process identity and signaling for the shell tool.

#[cfg(all(unix, not(target_arch = "wasm32")))]
mod native;

#[cfg(all(unix, not(target_arch = "wasm32")))]
pub use native::NativeShellProcesses;
