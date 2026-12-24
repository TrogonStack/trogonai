//! The agent command a sandboxed task's `acp-host` runs: the worker binary
//! re-executed as `--stdio-to-tcp <host:port>`, joining its stdin and stdout
//! to the agent the lease program serves in the task's sandbox.

#[cfg(test)]
mod tests;

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::Instant;

use crate::constants::{BRIDGE_CONNECT_RETRY, BRIDGE_CONNECT_TIMEOUT, COPY_BUFFER, STDIO_BRIDGE_FLAG};

/// Whether `args` (with the program name first) ask for the bridge.
pub fn is_bridge_invocation(args: &[String]) -> bool {
    args.get(1).is_some_and(|arg| arg == STDIO_BRIDGE_FLAG)
}

/// The bridge's entry point. Returns the process exit code.
pub fn run_bridge(args: &[String]) -> i32 {
    let Some(endpoint) = args.get(2) else {
        let _ = writeln!(io::stderr().lock(), "usage: {STDIO_BRIDGE_FLAG} <host:port>");
        return 2;
    };
    let stream = match connect(endpoint) {
        Ok(stream) => stream,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "connect to the agent at {endpoint}: {error}");
            return 1;
        }
    };
    match bridge(stream, io::stdin(), &mut io::stdout().lock()) {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "agent connection failed: {error}");
            1
        }
    }
}

/// Connect to `endpoint`, retrying while the sandbox's forward is not up yet.
fn connect(endpoint: &str) -> io::Result<TcpStream> {
    let deadline = Instant::now() + BRIDGE_CONNECT_TIMEOUT;
    loop {
        match TcpStream::connect(endpoint) {
            Ok(stream) => {
                stream.set_nodelay(true)?;
                return Ok(stream);
            }
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => std::thread::sleep(BRIDGE_CONNECT_RETRY),
        }
    }
}

/// Copy `input` to `stream` and `stream` to `output` until the agent closes
/// the connection. The end of `input` half-closes it, so the agent's last
/// replies still arrive.
pub(crate) fn bridge(stream: TcpStream, input: impl Read + Send + 'static, output: &mut impl Write) -> io::Result<()> {
    let mut upstream = stream.try_clone()?;
    std::thread::spawn(move || {
        let mut input = input;
        let _ = io::copy(&mut input, &mut upstream);
        let _ = upstream.shutdown(Shutdown::Write);
    });
    let mut downstream = stream;
    let mut buffer = vec![0; COPY_BUFFER];
    loop {
        let count = match downstream.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 {
            return output.flush();
        }
        // Each chunk is flushed at once: ACP messages are lines, and a
        // buffered reply would stall the turn.
        output.write_all(&buffer[..count])?;
        output.flush()?;
    }
}
