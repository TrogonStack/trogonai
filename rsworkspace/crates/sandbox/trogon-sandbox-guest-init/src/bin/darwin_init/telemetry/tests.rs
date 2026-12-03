use super::*;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);
impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("diagnostic sink unavailable"))?
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn startup_failures_keep_the_original_console_message_and_failure_status() -> io::Result<()> {
    let buffer = Buffer::default();
    let captured = buffer.0.clone();
    tracing::subscriber::with_default(subscriber(move || buffer.clone()), || {
        assert_eq!(
            fail(format_args!(
                "managed guest filesystem setup failed: {}",
                "synthetic failure"
            )),
            ExitCode::FAILURE
        );
        assert_eq!(
            fail(format_args!("managed Darwin guest startup requires Darwin")),
            ExitCode::FAILURE
        );
    });
    let bytes = captured
        .lock()
        .map_err(|_| io::Error::other("diagnostic sink unavailable"))?;
    assert_eq!(
        bytes.as_slice(),
        b"managed guest filesystem setup failed: synthetic failure\nmanaged Darwin guest startup requires Darwin\n"
    );
    Ok(())
}

struct Broken;
impl Write for Broken {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

#[test]
fn a_broken_console_cannot_turn_startup_failure_into_success_or_a_panic() {
    tracing::subscriber::with_default(subscriber(|| Broken), || {
        assert_eq!(
            fail(format_args!("managed guest network setup failed: synthetic failure")),
            ExitCode::FAILURE
        );
    });
}
