//! `sandbox_terminal_*` tools: interactive PTY terminals over the socket.
//!
//! The gateway, not the client, picks the terminal id, and only after it has subscribed to that id's output. A client
//! therefore cannot name another tenant's terminal to listen in on it, and never misses the first prompt. Input,
//! resize and close require the writer attachment; the broker authenticates every frame again
//! against the lease's tenant. Disconnect closes terminals unless the opener opts into persistence.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_client::ClientError;
use trogon_sandbox_contract::{
    LeaseId, TerminalArgument, TerminalDimension, TerminalError, TerminalId, TerminalInput, TerminalOp,
    TerminalResponse,
};

use crate::TerminalDrainError;
use crate::constants::{MAX_TERMINALS_PER_SOCKET, TERMINAL_CLEANUP_TIMEOUT, TERMINAL_ID_BYTES};
use crate::encode::encode;
use crate::from_payload::from_payload;
use crate::random_hex::random_hex;
use crate::response_bodies::OutcomeBody;
use crate::terminal_close_state::TerminalCloseState;
use crate::terminal_directory::{Access, OpenTerminal};
use crate::{DispatchError, TerminalSessions, ToolContext};

#[derive(Deserialize)]
struct OpenPayload {
    lease_id: LeaseId,
    #[serde(default)]
    persistent: bool,
    cols: TerminalDimension,
    rows: TerminalDimension,
    #[serde(default)]
    cmd: Vec<TerminalArgument>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachPayload {
    terminal_id: TerminalId,
    lease_id: LeaseId,
    resume_from: Option<u64>,
    #[serde(default)]
    read_only: bool,
}

#[derive(Deserialize)]
struct InputPayload {
    terminal_id: TerminalId,
    data: TerminalInput,
}

#[derive(Deserialize)]
struct ResizePayload {
    terminal_id: TerminalId,
    cols: TerminalDimension,
    rows: TerminalDimension,
}

#[derive(Deserialize)]
struct ClosePayload {
    terminal_id: TerminalId,
}

#[derive(Debug, serde::Serialize)]
struct OpenedBody {
    outcome: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    read_only: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    persistent: bool,
    terminal_id: TerminalId,
}

/// Runs a terminal tool. `Ok(None)` when `tool` is not one.
pub(crate) async fn call(
    ctx: &ToolContext,
    terminals: &mut TerminalSessions,
    tool: &str,
    payload: &Value,
) -> Result<Option<Value>, DispatchError> {
    let value = match tool {
        "sandbox_terminal_open" => open(ctx, terminals, from_payload(payload)?).await?,
        "sandbox_terminal_attach" => attach(ctx, terminals, from_payload(payload)?).await?,
        "sandbox_terminal_detach" => {
            let handle: ClosePayload = from_payload(payload)?;
            let terminal = terminals.get(&handle.terminal_id).ok_or(TerminalError::NotFound)?;
            if matches!(terminal.access, Access::Socket) {
                return Err(TerminalError::NotFound.into());
            }
            terminal.stop.cancel();
            terminals.remove(&handle.terminal_id);
            encode(OutcomeBody { outcome: "done" })?
        }
        "sandbox_terminal_input" => {
            let input: InputPayload = from_payload(payload)?;
            forward(
                ctx,
                terminals,
                &input.terminal_id,
                TerminalOp::Input { data: input.data },
            )
            .await?
        }
        "sandbox_terminal_resize" => {
            let resize: ResizePayload = from_payload(payload)?;
            let op = TerminalOp::Resize {
                cols: resize.cols,
                rows: resize.rows,
            };
            forward(ctx, terminals, &resize.terminal_id, op).await?
        }
        "sandbox_terminal_close" => close(ctx, terminals, from_payload(payload)?).await?,
        _ => return Ok(None),
    };
    Ok(Some(value))
}

/// Turns a broker reply for a non-open operation into the result.
fn reply(result: Result<TerminalResponse, ClientError>) -> Result<Value, DispatchError> {
    match result {
        Ok(TerminalResponse::Done | TerminalResponse::Opened { .. }) => encode(OutcomeBody { outcome: "done" }),
        Ok(TerminalResponse::Failed(error)) => Err(error.into()),
        Ok(TerminalResponse::Unsupported) => Err(DispatchError::TerminalUnsupported),
        Ok(TerminalResponse::Denied(error)) => Err(ClientError::Denied(error).into()),
        Err(error) => Err(error.into()),
    }
}

async fn open(ctx: &ToolContext, terminals: &mut TerminalSessions, open: OpenPayload) -> Result<Value, DispatchError> {
    if terminals.len() >= MAX_TERMINALS_PER_SOCKET {
        return Err(TerminalError::TooManyTerminals {
            max: MAX_TERMINALS_PER_SOCKET as u32,
        }
        .into());
    }
    let terminal_id = TerminalId::new(format!("t{}", random_hex(TERMINAL_ID_BYTES)?))?;
    let op = TerminalOp::Open {
        cols: open.cols,
        rows: open.rows,
        cmd: open.cmd,
        env: open.env,
        cwd: open.cwd,
        resume_from: None,
    };
    let persistent = if open.persistent {
        if ctx.session.is_expired().unwrap_or(true) {
            return Err(TerminalError::NotFound.into());
        }
        Some(ctx.directory.as_ref().ok_or(DispatchError::TerminalUnsupported)?)
    } else {
        None
    };
    let stop = CancellationToken::new();
    let (events, incoming) = tokio::sync::mpsc::channel(crate::constants::OUTBOUND_QUEUE_CAPACITY);
    let target = if persistent.is_some() {
        events
    } else {
        ctx.events.clone()
    };
    let output = ctx
        .backend
        .subscribe_terminal(terminal_id.clone(), target, stop.clone())
        .await?;
    let result = ctx
        .backend
        .terminal(ctx.api_key(), &open.lease_id, terminal_id.clone(), op)
        .await;
    if let Ok(TerminalResponse::Opened { .. }) = result {
        let terminal = if let Some(directory) = persistent {
            match directory
                .register(
                    &ctx.terminal_context(),
                    terminal_id.clone(),
                    open.lease_id.clone(),
                    incoming,
                    stop.clone(),
                )
                .await
            {
                Ok(terminal) => terminal,
                Err(error) => {
                    stop.cancel();
                    let close = ctx
                        .backend
                        .terminal(ctx.api_key(), &open.lease_id, terminal_id, TerminalOp::Close);
                    let _ = tokio::time::timeout(TERMINAL_CLEANUP_TIMEOUT, close).await;
                    return Err(error.into());
                }
            }
        } else {
            OpenTerminal {
                lease_id: open.lease_id,
                access: Access::Socket,
                stop,
                output,
                close_state: TerminalCloseState::Open,
            }
        };
        terminals.insert(terminal_id.clone(), terminal);
        return encode(OpenedBody {
            outcome: "opened",
            persistent: open.persistent,
            read_only: false,
            terminal_id,
        });
    }
    stop.cancel();
    // A timeout or lost connection may still have opened it: do not leak a PTY.
    if matches!(result, Err(ClientError::Timeout(_) | ClientError::Transport(_))) {
        let close = ctx
            .backend
            .terminal(ctx.api_key(), &open.lease_id, terminal_id, TerminalOp::Close);
        let _ = tokio::time::timeout(TERMINAL_CLEANUP_TIMEOUT, close).await;
    }
    reply(result)
}

async fn attach(
    ctx: &ToolContext,
    terminals: &mut TerminalSessions,
    request: AttachPayload,
) -> Result<Value, DispatchError> {
    if terminals.contains(&request.terminal_id) {
        return Err(TerminalError::IdInUse.into());
    }
    if terminals.len() >= MAX_TERMINALS_PER_SOCKET {
        return Err(TerminalError::TooManyTerminals {
            max: MAX_TERMINALS_PER_SOCKET as u32,
        }
        .into());
    }
    let directory = ctx.directory.as_ref().ok_or(DispatchError::TerminalUnsupported)?;
    let terminal = directory
        .attach(
            &ctx.terminal_context(),
            &request.terminal_id,
            &request.lease_id,
            request.resume_from,
            request.read_only,
        )
        .await?;
    terminals.insert(request.terminal_id.clone(), terminal);
    encode(OpenedBody {
        outcome: "opened",
        terminal_id: request.terminal_id,
        persistent: true,
        read_only: request.read_only,
    })
}

async fn forward(
    ctx: &ToolContext,
    terminals: &TerminalSessions,
    terminal_id: &TerminalId,
    op: TerminalOp,
) -> Result<Value, DispatchError> {
    let Some(open) = terminals.get(terminal_id) else {
        return Err(TerminalError::NotFound.into());
    };
    require_control(ctx, open)?;
    reply(
        ctx.backend
            .terminal(ctx.api_key(), &open.lease_id, terminal_id.clone(), op)
            .await,
    )
}

fn require_control(ctx: &ToolContext, open: &OpenTerminal) -> Result<(), TerminalError> {
    match &open.access {
        Access::Socket => Ok(()),
        Access::Writer { guard } if guard.valid() && !ctx.session.is_expired().unwrap_or(true) => Ok(()),
        _ => Err(TerminalError::NotFound),
    }
}

async fn close(
    ctx: &ToolContext,
    terminals: &mut TerminalSessions,
    close: ClosePayload,
) -> Result<Value, DispatchError> {
    let Some(open) = terminals.get_mut(&close.terminal_id) else {
        return encode(OutcomeBody { outcome: "done" });
    };
    require_control(ctx, open)?;
    if open.close_state != TerminalCloseState::BackendClosed {
        open.close_state = TerminalCloseState::Closing;
        let result = reply(
            ctx.backend
                .terminal(
                    ctx.api_key(),
                    &open.lease_id,
                    close.terminal_id.clone(),
                    TerminalOp::Close,
                )
                .await,
        );
        result?;
        if let Access::Writer { guard } = &open.access {
            guard.closing();
        }
        open.close_state = TerminalCloseState::BackendClosed;
    }
    match tokio::time::timeout(TERMINAL_CLEANUP_TIMEOUT, open.output.wait_for_exit()).await {
        Ok(Ok(())) => {
            open.stop.cancel();
            terminals.remove(&close.terminal_id);
            encode(OutcomeBody { outcome: "done" })
        }
        Ok(Err(error)) => {
            open.stop.cancel();
            Err(error.into())
        }
        Err(_) => Err(TerminalDrainError::TimedOut.into()),
    }
}
