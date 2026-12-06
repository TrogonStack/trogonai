use std::io::{Read, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::thread;
use std::time::{Duration, Instant};

use futures_channel::mpsc::{Receiver, Sender, channel};
use futures_core::Stream;
use futures_executor::block_on;
use futures_util::SinkExt;
use trogonai_harness_host::{CancelToken, Pipeline, PipelineEvent, PipelineEvents, PipelineStream, ProcessError};

use crate::constants::{ATTEMPT_LABEL, MAX_OUTPUT_BYTES, OWNER_LABEL};
use crate::control::{Cancellation, POLL_INTERVAL, control, io_error, process, remove};

mod constants;

use constants::RELAY_FAILURE_GRACE;

type Event = Result<PipelineEvent, ProcessError>;

pub(super) struct Container {
    docker: PathBuf,
    name: String,
    owner: crate::OwnerId,
    confirmed: bool,
    cleanup: bool,
}

impl Container {
    pub(super) fn pending(docker: PathBuf, name: String, owner: crate::OwnerId) -> Self {
        Self {
            docker,
            name,
            owner,
            confirmed: false,
            cleanup: true,
        }
    }

    pub(super) fn confirm_created(&mut self) {
        self.confirmed = true;
    }

    fn matches_attempt(&self) -> bool {
        let format = format!(
            "--format={{{{index .Config.Labels \"{}\"}}}} {{{{index .Config.Labels \"{}\"}}}}",
            OWNER_LABEL, ATTEMPT_LABEL
        );
        control(&self.docker, &["inspect".into(), format, self.name.clone()]).is_ok_and(|reply| {
            reply.status.success()
                && String::from_utf8_lossy(&reply.stdout).trim() == format!("{} {}", self.owner.as_str(), self.name)
        })
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        if self.cleanup && (self.confirmed || self.matches_attempt()) {
            let _ = remove(&self.docker, &self.name);
        }
    }
}

fn reader(
    mut source: impl Read + Send + 'static,
    stream: PipelineStream,
    mut sender: Sender<Event>,
    bytes: Arc<AtomicUsize>,
    over_limit: CancelToken,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut buffer = [0_u8; 4096];
        loop {
            match source.read(&mut buffer) {
                Ok(0) => return,
                Ok(count) => {
                    if bytes.fetch_add(count, Ordering::Relaxed).saturating_add(count) > MAX_OUTPUT_BYTES {
                        over_limit.cancel();
                        return;
                    }
                    if block_on(sender.send(Ok(PipelineEvent::Wrote {
                        stage: 0,
                        stream,
                        bytes: buffer[..count].to_vec(),
                    })))
                    .is_err()
                    {
                        return;
                    }
                }
                Err(error) => {
                    let _ = block_on(sender.send(Err(io_error(error))));
                    return;
                }
            }
        }
    })
}

fn await_completion(
    relay_failure_grace: Duration,
    mut interrupted: impl FnMut() -> Option<ProcessError>,
    mut try_wait: impl FnMut() -> std::io::Result<bool>,
    mut relay_failed: impl FnMut() -> bool,
    mut command_completed: impl FnMut() -> bool,
    mut sleep: impl FnMut(),
) -> Option<ProcessError> {
    let mut relay_failed_since: Option<Instant> = None;
    loop {
        if let Some(error) = interrupted() {
            return Some(error);
        }
        match try_wait() {
            Ok(true) => return None,
            Err(error) => return Some(io_error(error)),
            Ok(false) => {}
        }
        if relay_failed() {
            let failed_since = *relay_failed_since.get_or_insert_with(Instant::now);
            if failed_since.elapsed() >= relay_failure_grace {
                return if command_completed() {
                    None
                } else {
                    Some(ProcessError::SpawnFailed(
                        "egress relay stopped before the command completed".into(),
                    ))
                };
            }
        } else {
            relay_failed_since = None;
        }
        sleep();
    }
}

pub(super) fn start(
    mut container: Container,
    pipeline: Pipeline,
    egress: Option<Arc<dyn crate::EgressBroker>>,
) -> Result<PipelineEvents, ProcessError> {
    let cancellation = Cancellation::for_pipeline(&pipeline);
    cancellation.check()?;
    let mut launch = process(
        &container.docker,
        &[
            "start".into(),
            "--attach".into(),
            "--interactive".into(),
            container.name.clone(),
        ],
    );
    launch.stdin(Stdio::piped());
    let mut child = launch
        .spawn()
        .map_err(|error| ProcessError::SpawnFailed(format!("Docker start delivery is unknown: {error}")))?;
    let relay = match egress
        .as_ref()
        .map(|broker| crate::relay::Relay::start(&container.docker, &container.name, broker.as_ref(), &cancellation))
        .transpose()
    {
        Ok(relay) => relay,
        Err(error) => {
            let _ = remove(&container.docker, &container.name);
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    };
    let input = pipeline.input;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let writer = thread::spawn(move || {
        if let Some(input) = input {
            let _ = stdin.write_all(&input);
        }
    });
    let (sender, events) = channel(16);
    let bytes = Arc::new(AtomicUsize::new(0));
    let over_limit = CancelToken::new();
    let out = reader(
        child.stdout.take().expect("piped stdout"),
        PipelineStream::Stdout,
        sender.clone(),
        Arc::clone(&bytes),
        over_limit.clone(),
    );
    let err = reader(
        child.stderr.take().expect("piped stderr"),
        PipelineStream::Stderr,
        sender.clone(),
        bytes,
        over_limit.clone(),
    );
    let dropped = CancelToken::new();
    let owner_dropped = dropped.clone();
    let worker = thread::spawn(move || {
        let mut sender = sender;
        let started = Instant::now();
        let interrupted = await_completion(
            RELAY_FAILURE_GRACE,
            || {
                if owner_dropped.is_cancelled() || pipeline.cancel.is_cancelled() || pipeline.force.is_cancelled() {
                    return Some(ProcessError::Cancelled);
                }
                if over_limit.is_cancelled() {
                    return Some(ProcessError::SpawnFailed(
                        "Docker command exceeded its output byte limit".into(),
                    ));
                }
                pipeline
                    .deadline
                    .filter(|limit| started.elapsed() >= *limit)
                    .map(ProcessError::Timeout)
            },
            || child.try_wait().map(|status| status.is_some()),
            || relay.as_ref().is_some_and(crate::relay::Relay::failed),
            || inspect_result(&container).is_ok(),
            || thread::sleep(POLL_INTERVAL),
        );
        if interrupted.is_some() {
            let _ = remove(&container.docker, &container.name);
            let _ = child.kill();
        }
        let _ = child.wait();
        let _ = writer.join();
        let _ = out.join();
        let _ = err.join();
        let result = match interrupted {
            Some(error) => Err(error),
            None => inspect_result(&container),
        };
        drop(relay);
        drop(egress);
        let cleanup = remove(&container.docker, &container.name);
        let final_result = match (result, cleanup) {
            (Ok(_), Err(error)) => Err(error),
            (result, _) => result,
        };
        let _ = block_on(sender.send(final_result));
        // Cleanup has already been attempted synchronously. Retain the owner
        // label on failure so a later orphan pass can recover the container.
        container.cleanup = false;
        drop(container);
    });
    Ok(Box::pin(Running {
        events: Some(events),
        dropped,
        worker: Some(worker),
    }))
}

fn inspect_result(container: &Container) -> Event {
    let reply = control(
        &container.docker,
        &[
            "inspect".into(),
            "--format={{json .State}}".into(),
            container.name.clone(),
        ],
    )?;
    if !reply.status.success() {
        return Err(ProcessError::SpawnFailed(
            "Docker command delivery is unknown: state could not be inspected".into(),
        ));
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct State {
        running: bool,
        exit_code: i32,
        #[serde(rename = "OOMKilled")]
        oom_killed: bool,
        status: String,
    }
    let state: State = serde_json::from_slice(&reply.stdout)
        .map_err(|_| ProcessError::SpawnFailed("Docker command delivery is unknown: invalid state reply".into()))?;
    if state.running || state.status != "exited" {
        return Err(ProcessError::SpawnFailed(
            "Docker command delivery is unknown: no completed execution".into(),
        ));
    }
    if state.oom_killed {
        return Err(ProcessError::SpawnFailed(
            "Docker command was killed after exceeding its memory limit".into(),
        ));
    }
    Ok(PipelineEvent::Ended {
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
        status: trogonai_harness_host::ExitStatus::Code(state.exit_code),
    })
}

struct Running {
    events: Option<Receiver<Event>>,
    dropped: CancelToken,
    worker: Option<thread::JoinHandle<()>>,
}

impl Stream for Running {
    type Item = Event;
    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Event>> {
        Pin::new(self.events.as_mut().expect("live event receiver")).poll_next(context)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.dropped.cancel();
        self.events.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests;
