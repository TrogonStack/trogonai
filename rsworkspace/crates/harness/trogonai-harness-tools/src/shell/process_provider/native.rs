use trogonai_harness_host::Tracer;
use trogonai_harness_host::background_process::{BackgroundProcessError, BackgroundProcesses};
use trogonai_harness_host_native::background_process::NativeBackgroundProcesses;
use trogonai_harness_types::process_token::ProcessInstanceToken;

/// The shell tool's native process provider.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeShellProcesses;

impl BackgroundProcesses for NativeShellProcesses {
    fn capture_token(&self, pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        NativeBackgroundProcesses::new(Tracer::disabled()).capture_token(pid)
    }

    fn signal_process(&self, pid: &str, expected: &ProcessInstanceToken) -> Result<(), BackgroundProcessError> {
        NativeBackgroundProcesses::new(Tracer::disabled()).signal_process_requiring_inspection(pid, expected)
    }
}

#[cfg(test)]
mod tests;
