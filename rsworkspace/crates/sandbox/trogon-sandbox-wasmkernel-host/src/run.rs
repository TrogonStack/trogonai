use std::task::{Context, Poll};
use std::thread;

use trogon_sandbox_contract::OutputStream;
use trogon_sandbox_wasmkernel_protocol::{Capacities, Exit, Exited, HostMessage, RunRequest, Who};
use wasmkernel_sandbox::{Cmd, Limits, Sandbox};

use crate::constants::OUTPUT_CHUNK_BYTES;
use crate::output_forwarder::OutputForwarder;
use crate::request_error::RequestError;
use crate::run_script::run_script;
use crate::switch::{Switch, unpark_this_thread};
use crate::worker_link::WorkerLink;

/// Runs a command to its end on this thread, passing its output on as it comes.
pub(crate) fn run(
    sandbox: &Sandbox,
    request: RunRequest,
    stdin: Vec<u8>,
    capacities: &Capacities,
    kill: &Switch,
    link: &WorkerLink,
) -> Result<Exited, RequestError> {
    let limit = request.max_output_bytes.unwrap_or(capacities.max_output_bytes);
    if limit > capacities.max_output_bytes {
        return Err(RequestError::LimitReached("max-output-bytes"));
    }
    let mut cmd = Cmd::new(run_script(&request)?).fresh().stdin(stdin);
    if request.who == Who::Root {
        cmd = cmd.root();
    }
    if let Some(cwd) = &request.cwd {
        cmd = cmd.cwd(cwd.as_operand());
    }
    let mut running = sandbox.spawn(cmd, Limits::time(request.time_limit_ms.as_duration()))?;
    let id = request.id;
    link.send(HostMessage::Started { id, pid: running.pid() });
    let mut stdout = OutputForwarder::new(id, OutputStream::Stdout, running.take_stdout(), limit);
    let mut stderr = OutputForwarder::new(id, OutputStream::Stderr, running.take_stderr(), limit);

    let waker = unpark_this_thread();
    let mut cx = Context::from_waker(&waker);
    let mut chunk = vec![0; OUTPUT_CHUNK_BYTES];
    loop {
        if kill.is_turned() {
            running.kill();
        }
        let moved = [&mut stdout, &mut stderr].map(|stream| stream.poll(&mut cx, &mut chunk, link).is_ready());
        match running.poll_wait(&mut cx) {
            Poll::Ready(exit) if stdout.has_ended() && stderr.has_ended() => {
                return Ok(Exited {
                    id,
                    exit: exit_of(exit?),
                    stdout_truncated: stdout.truncated(),
                    stderr_truncated: stderr.truncated(),
                });
            }
            _ if moved.contains(&true) => {}
            _ => thread::park(),
        }
    }
}

fn exit_of(exit: wasmkernel_sandbox::Exit) -> Exit {
    match exit {
        wasmkernel_sandbox::Exit::Status(status) => Exit::Status(status),
        wasmkernel_sandbox::Exit::Signal(signal) => Exit::Signal(signal),
        wasmkernel_sandbox::Exit::TimedOut => Exit::TimedOut,
        wasmkernel_sandbox::Exit::Interrupted => Exit::Interrupted,
    }
}
