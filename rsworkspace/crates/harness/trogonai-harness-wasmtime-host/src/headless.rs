//! One prompt through the `embed` world, reported the way
//! `trogonai-agent ask` reports one.
//!
//! The guest runs the whole turn; the host opens a session, sends the
//! prompt, and turns the events the guest streams into stdout: the
//! assistant's text, one result object, or one envelope per line ending with
//! that object. With nobody to ask, every permission the guest still requests
//! is refused, the same as `ask` without a terminal; the run's
//! `--allow`/`--deny` rules travel to the guest as `permissionRules`, so its
//! own gate applies them against each call's resolved target.

pub mod events;
mod managed;
pub use managed::{ManagedComponent, ManagedTurn, run_managed_component};
pub mod options;
pub mod result;

use std::io::Write;
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use trogonai_harness_output::session_event::{SessionEvent, TextOrigin};
use wasmtime::component::{Component, Source, StreamConsumer, StreamResult};
use wasmtime::{Engine, StoreContextMut};

use crate::ComponentProfile;
use crate::embed::exports::trogonstack::trogonai::agent::{self as wit, Disposition, Observation, PermissionChoice};
use crate::{EPOCH_TICK, EpochTicker, HostState, embed, embed_linker, engine, load_component, store};

pub use options::{HeadlessFlags, OutputFormat, UsageError, requested_format};
pub use result::{HeadlessExit, RunSummary, result_line};

mod constants;
use constants::{CANCEL_GRACE, PROMPT_REQUEST};

/// A signal that asks the run to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopSignal {
    /// SIGINT: report as interrupted, exit 130.
    Interrupt,
    /// SIGTERM: report as interrupted, exit 143.
    Terminate,
}

/// Everything one headless run needs besides the host state.
#[derive(Debug, Clone, Default)]
pub struct HeadlessRun {
    /// What stdout carries.
    pub output: OutputFormat,
    /// The session configuration the guest opens with, `permissionRules` included.
    pub configuration: Option<Vec<u8>>,
    /// The model the configuration names, as the result reports it.
    pub model: String,
    /// The prompt.
    pub prompt: String,
    /// How long the whole run may take.
    pub max_duration: Option<Duration>,
}

/// The permission mode `state`'s configuration store has saved, when it has
/// one a guest could be told to enforce.
///
/// The guest never reads that store's mode itself, so a run that should
/// follow it carries it in its configuration; see
/// [`options::with_permission_mode`].
pub async fn saved_permission_mode(state: &HostState) -> Option<trogonai_harness_contracts::PermissionMode> {
    let saved = state.config_get("mode".to_owned()).await.ok()??;
    trogonai_harness_contracts::PermissionMode::parse(std::str::from_utf8(&saved).ok()?)
}

/// Reports a run that ended before its turn began: the message on `err`,
/// and a result object under a JSON format, the way a run that started
/// would have ended.
pub fn report_failure(
    output: OutputFormat,
    model: &str,
    exit: HeadlessExit,
    message: &str,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> HeadlessExit {
    let _ = writeln!(err, "error: {message}");
    if output.writes_result() {
        let mut summary = RunSummary::default();
        summary.fail(message);
        write_result(output, &summary, exit, model, out);
    }
    let _ = out.flush();
    exit
}

/// Runs `run` against the `embed` component at `component`, writing to
/// `out` and `err`, and returns how the run ended.
///
/// `stop` resolves when a signal asks the run to end; pass
/// [`std::future::pending`] when nothing will.
pub async fn run_headless(
    component: impl AsRef<Path>,
    state: HostState,
    run: HeadlessRun,
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
    stop: impl Future<Output = StopSignal> + Send,
) -> HeadlessExit {
    let loaded = engine().and_then(|engine| {
        let component = load_component(&engine, component)?;
        Ok((engine, component))
    });
    match loaded {
        Ok((engine, component)) => run_headless_component(&engine, &component, state, run, out, err, stop).await,
        Err(error) => {
            let mut summary = RunSummary::default();
            summary.fail(format!("{error:#}"));
            finish(&run, &summary, HeadlessExit::Failed, out, err);
            HeadlessExit::Failed
        }
    }
}

/// [`run_headless`] over a component already compiled for `engine`, so a
/// caller making several runs compiles it once.
pub async fn run_headless_component(
    engine: &Engine,
    component: &Component,
    state: HostState,
    run: HeadlessRun,
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
    stop: impl Future<Output = StopSignal> + Send,
) -> HeadlessExit {
    run_linked(embed_linker(engine), component, state, run, out, err, stop).await
}

async fn run_linked(
    linker: anyhow::Result<wasmtime::component::Linker<HostState>>,
    component: &Component,
    mut state: HostState,
    run: HeadlessRun,
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
    stop: impl Future<Output = StopSignal> + Send,
) -> HeadlessExit {
    state.activate_profile(ComponentProfile::Embed);
    let mut summary = RunSummary::default();
    let exit = match drive(linker, component, state, &run, &mut summary, out, stop).await {
        Ok(Some(stopped)) => stopped,
        Ok(None) => summary.exit(),
        Err(error) => {
            summary.fail(format!("{error:#}"));
            HeadlessExit::Failed
        }
    };
    finish(&run, &summary, exit, out, err);
    exit
}

/// The run's last words: the result object under a JSON format, or a line
/// ending the text and any error on `err`.
fn finish(run: &HeadlessRun, summary: &RunSummary, exit: HeadlessExit, out: &mut dyn Write, err: &mut dyn Write) {
    if run.output.writes_result() {
        write_result(run.output, summary, exit, &run.model, out);
    } else {
        let output = summary.output();
        if !output.is_empty() && !output.ends_with('\n') {
            let _ = writeln!(out);
        }
        if exit != HeadlessExit::Success {
            let message = summary
                .error()
                .or_else(|| exit.error_name())
                .unwrap_or("the run did not complete");
            let _ = writeln!(err, "error: {message}");
        }
    }
    let _ = out.flush();
    let _ = err.flush();
}

/// Writes the result object as the line a JSON format ends with.
fn write_result(output: OutputFormat, summary: &RunSummary, exit: HeadlessExit, model: &str, out: &mut dyn Write) {
    let line = result_line(summary.to_json(exit, model), output == OutputFormat::StreamJson);
    let _ = out.write_all(line.as_bytes());
}

/// Opens the session, sends the prompt and follows the turn to its end.
///
/// Returns the ending a deadline, a signal or a refused rule imposed, or
/// `None` when the turn ended on its own and `summary` says how.
async fn drive(
    linker: anyhow::Result<wasmtime::component::Linker<HostState>>,
    component: &Component,
    state: HostState,
    run: &HeadlessRun,
    summary: &mut RunSummary,
    out: &mut (dyn Write + Send),
    stop: impl Future<Output = StopSignal> + Send,
) -> anyhow::Result<Option<HeadlessExit>> {
    let linker = linker?;
    let engine = linker.engine();
    let mut store = store(engine, state);
    let _ticker = EpochTicker::start(engine, EPOCH_TICK);
    let instance = embed::Embed::instantiate_async(&mut store, component, &linker).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let configuration = run.configuration.clone();
    let session = store
        .run_concurrent(async |accessor| agent.call_open(accessor, configuration).await)
        .await??;
    let session = match session {
        Ok(session) => session,
        Err(error) => {
            let reason = session_error(&error);
            // The guest refuses rules it could not enforce as given before it
            // opens anything, which is `ask`'s usage error, not a failed run.
            if trogonai_harness_permissions::RunRulesRefused::named_in(&reason).is_some() {
                summary.fail(format!("the run's permission rules were refused: {reason}"));
                return Ok(Some(HeadlessExit::Usage));
            }
            anyhow::bail!("the guest could not open a session: {reason}");
        }
    };
    let id = store
        .run_concurrent(async |accessor| agent.session().call_id(accessor, session).await)
        .await??;
    summary.set_session_id(&id);
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    PROMPT_REQUEST.to_owned(),
                    run.prompt.clone(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    if matches!(receipt.disposition, Disposition::Rejected | Disposition::Unknown) {
        anyhow::bail!(
            "the guest refused the prompt: {}",
            receipt.message.as_deref().unwrap_or("no reason given")
        );
    }
    let stream = store
        .run_concurrent(async |accessor| agent.session().call_events(accessor, session, None).await)
        .await??
        .map_err(|error| anyhow::anyhow!("the guest could not stream events: {}", session_error(&error)))?;
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    stream.pipe(
        &mut store,
        Forward {
            send,
            buffer: Vec::with_capacity(64),
        },
    )?;
    let output = run.output;
    let max_duration = run.max_duration;
    store
        .run_concurrent(async |accessor| {
            let deadline = async {
                match max_duration {
                    Some(limit) => tokio::time::sleep(limit).await,
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(deadline);
            tokio::pin!(stop);
            let grace = tokio::time::sleep(Duration::MAX);
            tokio::pin!(grace);
            let mut stopped: Option<HeadlessExit> = None;
            let mut denials = 0_u64;
            loop {
                let reason = tokio::select! {
                    biased;
                    event = receive.recv() => {
                        let Some(event) = event else { break };
                        if let Observation::PermissionRequested(request) = &event.event {
                            denials += 1;
                            agent
                                .session()
                                .call_respond_permission(
                                    accessor,
                                    session,
                                    format!("headless-deny-{denials}"),
                                    request.request_id,
                                    PermissionChoice::RejectOnce,
                                )
                                .await?;
                        }
                        let envelope = events::envelope(event)?;
                        write_event(output, &envelope, out)?;
                        summary.record(&envelope);
                        if summary.finished() {
                            break;
                        }
                        continue;
                    }
                    () = &mut deadline, if stopped.is_none() => HeadlessExit::TimedOut,
                    signal = &mut stop, if stopped.is_none() => match signal {
                        StopSignal::Interrupt => HeadlessExit::Interrupted,
                        StopSignal::Terminate => HeadlessExit::Terminated,
                    },
                    () = &mut grace, if stopped.is_some() => break,
                };
                stopped = Some(reason);
                grace.as_mut().reset(tokio::time::Instant::now() + CANCEL_GRACE);
                agent
                    .session()
                    .call_cancel(accessor, session, "headless-cancel".to_owned())
                    .await?;
            }
            if stopped.is_none() && !summary.finished() {
                let status = agent
                    .session()
                    .call_command_status(accessor, session, PROMPT_REQUEST.to_owned())
                    .await?;
                summary.fail(
                    status
                        .message
                        .unwrap_or_else(|| "the guest closed the event stream before the turn finished".to_owned()),
                );
            }
            Ok::<_, anyhow::Error>(stopped)
        })
        .await?
}

/// Writes one event as the output format shows it.
fn write_event(
    output: OutputFormat,
    envelope: &trogonai_harness_output::session_event::EventEnvelope,
    out: &mut (dyn Write + Send),
) -> std::io::Result<()> {
    match output {
        OutputFormat::Text => {
            if let SessionEvent::TextChunk {
                origin: TextOrigin::Assistant,
                text,
            } = &envelope.event
            {
                out.write_all(text.as_bytes())?;
                out.flush()?;
            }
        }
        OutputFormat::StreamJson => {
            let mut line = serde_json::to_string(envelope).map_err(std::io::Error::other)?;
            line.push('\n');
            out.write_all(line.as_bytes())?;
            out.flush()?;
        }
        OutputFormat::Json => {}
    }
    Ok(())
}

fn session_error(error: &wit::SessionError) -> String {
    match error {
        wit::SessionError::Failed(message) => message.clone(),
        wit::SessionError::InvalidCursor => "invalid event cursor".to_owned(),
        wit::SessionError::RetentionLimit => "event retention limit reached".to_owned(),
        wit::SessionError::Closed => "the session is closed".to_owned(),
    }
}

/// Hands each event the guest streams to the run loop.
struct Forward {
    send: tokio::sync::mpsc::UnboundedSender<wit::SessionEvent>,
    /// Kept between polls so a stream of single events does not allocate
    /// a batch for each one.
    buffer: Vec<wit::SessionEvent>,
}

impl StreamConsumer<HostState> for Forward {
    type Item = wit::SessionEvent;

    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, Self::Item>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let Self { send, buffer } = self.get_mut();
        source.read(store, buffer)?;
        for event in buffer.drain(..) {
            if send.send(event).is_err() {
                return Poll::Ready(Ok(StreamResult::Dropped));
            }
        }
        Poll::Ready(Ok(StreamResult::Completed))
    }
}
