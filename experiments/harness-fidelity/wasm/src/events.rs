//! Project one serial turn. A command capture carries no call ID, so require
//! a matching command and a single in-flight call before attributing effects.
include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail, ensure};
use buffa::{Message, MessageName};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use trogonai_harness_output::session_event::SessionEvent;
use trogonai_harness_types::ToolOutcomeKind;
use wire::trogonai::session::sessions::{replay::v1alpha1 as replay, v1alpha1 as proto};

#[derive(Deserialize)]
struct Observation {
    session: String,
    turn: u64,
    event: SessionEvent,
    app: String,
}

struct Call {
    started: proto::ToolCallStarted,
    tool: String,
    arguments: Value,
    before: String,
}

#[derive(Deserialize)]
struct Capture<'a> {
    command: &'a str,
    stdout: &'a str,
    stderr: &'a str,
    exit_code: Option<i32>,
    error: Option<&'a str>,
    writes: Vec<&'a str>,
}

fn record<T: Message + MessageName + Serialize>(event: &T) -> Result<Value> {
    let bytes = event.encode_to_vec();
    let decoded = T::decode_from_slice(&bytes)?;
    ensure!(&decoded == event, "protobuf projection lost event data");
    Ok(json!({"type":T::NAME, "wire":hex::encode(bytes), "event": decoded}))
}

fn artifact(bytes: &[u8], mime: &str) -> proto::ArtifactRef {
    let hash = Sha256::digest(bytes);
    proto::ArtifactRef {
        artifact_id: format!("sha256:{}", hex::encode(hash)),
        digest: proto::Digest {
            algorithm: "sha256".into(),
            value: hash.to_vec(),
        }
        .into(),
        size_bytes: bytes.len() as u64,
        mime: mime.into(),
        ..Default::default()
    }
}

fn replay(capture: &Capture<'_>) -> Result<(proto::CommandOutputReplayRef, Vec<u8>)> {
    let mut bytes = Vec::new();
    let mut index = replay::ReplayIndex::default();
    for (stream, text) in [
        (replay::ReplayStream::Stdout, capture.stdout),
        (replay::ReplayStream::Stderr, capture.stderr),
    ] {
        if text.is_empty() {
            continue;
        }
        index.entries.push(replay::ReplayIndexEntry {
            byte_offset: bytes.len() as u64,
            frame_sequence: index.frame_count,
            output_byte_offset: index.output_byte_count,
            ..Default::default()
        });
        let frame = replay::ReplayFrame {
            sequence: index.frame_count,
            stream: stream.into(),
            payload: Some(text.as_bytes().to_vec()),
            ..Default::default()
        }
        .encode_to_vec();
        bytes.extend(u32::try_from(frame.len())?.to_le_bytes());
        bytes.extend(frame);
        index.frame_count += 1;
        index.output_byte_count += text.len() as u64;
    }
    let index_offset = bytes.len() as u64;
    bytes.extend(index.encode_to_vec());
    Ok((
        proto::CommandOutputReplayRef {
            artifact: artifact(&bytes, "application/octet-stream").into(),
            format_version: 1,
            capture_mode: proto::CaptureMode::SeparatePipes.into(),
            timing: proto::TimingFidelity::OrderOnly.into(),
            completeness: proto::ReplayCompleteness {
                shape: proto::TruncationShape::Complete.into(),
                ..Default::default()
            }
            .into(),
            frame_count: index.frame_count,
            output_byte_count: index.output_byte_count,
            index_offset,
            index_length: bytes.len() as u64 - index_offset,
        },
        bytes,
    ))
}

fn file_change(call: &Call, after: &str) -> Result<Value> {
    let old = call.before.split_inclusive('\n').collect::<Vec<_>>();
    let new = after.split_inclusive('\n').collect::<Vec<_>>();
    ensure!(
        old.len().max(new.len()) <= 256,
        "trial file exceeds diff limit"
    );
    // Longest common subsequence counts unchanged lines even across insertions.
    let mut matches = vec![0; new.len() + 1];
    for a in &old {
        let mut previous = 0;
        for (i, b) in new.iter().enumerate() {
            let next = if a == b {
                previous + 1
            } else {
                matches[i].max(matches[i + 1])
            };
            previous = std::mem::replace(&mut matches[i + 1], next);
        }
    }
    let kept = matches[new.len()];
    record(&proto::FileChanged {
        session_id: call.started.session_id.clone(),
        turn_id: call.started.turn_id.clone(),
        tool_call_id: call.started.tool_call_id.clone(),
        path: "app.conf".into(),
        change_kind: proto::FileChangeKind::Modified.into(),
        before_ref: artifact(call.before.as_bytes(), "text/plain").into(),
        after_ref: artifact(after.as_bytes(), "text/plain").into(),
        diff: proto::DiffSummary {
            added_lines: Some((new.len() - kept) as u64),
            removed_lines: Some((old.len() - kept) as u64),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    })
}

fn terminal(
    call: &Call,
    outcome: ToolOutcomeKind,
    result: Option<String>,
    capture: Option<&Capture<'_>>,
) -> Result<Value> {
    let start = &call.started;
    let exit = capture.and_then(|c| c.exit_code);
    let command_error = exit.is_some_and(|code| code != 0);
    if outcome != ToolOutcomeKind::Completed
        && !(outcome == ToolOutcomeKind::Failed && command_error)
    {
        let reason = match outcome {
            ToolOutcomeKind::Cancelled => proto::ToolCallFailureReason::Cancelled,
            ToolOutcomeKind::Failed => proto::ToolCallFailureReason::Error,
            _ => bail!("no authoritative tool outcome"),
        };
        return record(&proto::ToolCallFailed {
            session_id: start.session_id.clone(),
            turn_id: start.turn_id.clone(),
            tool_call_id: start.tool_call_id.clone(),
            tool_execution_id: start.tool_execution_id.clone(),
            reason: reason.into(),
            error: result.unwrap_or_else(|| format!("{outcome:?}")),
        });
    }
    let text = result.context("completed tool has no observed result")?;
    let mut completed = proto::ToolCallCompleted {
        session_id: start.session_id.clone(),
        turn_id: start.turn_id.clone(),
        tool_call_id: start.tool_call_id.clone(),
        tool_execution_id: start.tool_execution_id.clone(),
        ..Default::default()
    };
    let status = if command_error {
        proto::ToolCallResultStatus::ApplicationError
    } else {
        proto::ToolCallResultStatus::Success
    };
    let mut blob = None;
    let mut truncated = None;
    if let Some(c) = capture {
        completed.termination = proto::CommandTermination {
            outcome: Some(proto::command_termination::Outcome::ExitCode(
                exit.context("missing command status")?,
            )),
        }
        .into();
        if !c.stdout.is_empty() || !c.stderr.is_empty() {
            let (reference, bytes) = replay(c)?;
            completed.output_replay = reference.into();
            blob = Some(hex::encode(bytes));
            if c.stdout.len() + c.stderr.len() > text.len() {
                truncated = Some(true);
            }
        }
    }
    if !call.before.is_empty()
        && text.contains(&call.before)
        && (call.arguments["path"] == "app.conf"
            || capture.is_some_and(|c| c.command == "cat app.conf"))
    {
        completed.observed.push(proto::ResourceObservation {
            uri: format!("memory://{}", crate::workspace::APP),
            complete: Some(true),
            outcome: Some(proto::resource_observation::Outcome::ContentDigest(
                Box::new(proto::Digest {
                    algorithm: "sha256".into(),
                    value: Sha256::digest(call.before.as_bytes()).to_vec(),
                }),
            )),
            ..Default::default()
        });
    }
    completed.result = proto::ToolCallResult {
        status: status.into(),
        kind: Some(proto::tool_call_result::Kind::Text(Box::new(
            proto::TextToolResult {
                content: text,
                truncated,
            },
        ))),
    }
    .into();
    let mut row = record(&completed)?;
    if let Some(bytes) = blob {
        row["replay_hex"] = bytes.into();
    }
    Ok(row)
}

pub fn project(events: &[Value], captures: &[Value]) -> Result<Vec<Value>> {
    let mut projected = Vec::new();
    let mut active: Option<Call> = None;
    let mut seen = BTreeSet::new();
    let mut cursor = 0;
    let mut previous = None;
    for row in events {
        let Observation {
            session,
            turn,
            event,
            app,
        } = Observation::deserialize(row)?;
        ensure!(!session.is_empty(), "missing session identity");
        if let Some((prior_session, prior_turn, prior_app)) = previous {
            ensure!(
                session == prior_session && turn == prior_turn,
                "expected one session and turn"
            );
            ensure!(
                active.is_some() || app == prior_app,
                "workspace changed outside a call"
            );
        }
        previous = Some((session.clone(), turn, app.clone()));
        match event {
            SessionEvent::ToolStarted {
                call_id,
                tool_name,
                arguments_json,
            } => {
                ensure!(
                    active.is_none(),
                    "concurrent trial calls cannot be attributed"
                );
                let started = proto::ToolCallStarted {
                    session_id: session,
                    turn_id: turn.to_string(),
                    tool_call_id: call_id.to_string(),
                    tool_execution_id: format!("{turn}/{}", call_id.as_str()),
                };
                ensure!(
                    seen.insert(started.tool_execution_id.clone()),
                    "repeated execution"
                );
                let input_json = arguments_json.context("missing tool arguments")?;
                let arguments = serde_json::from_str(&input_json)?;
                projected.push(record(&proto::ToolCallRequested {
                    session_id: started.session_id.clone(),
                    tool_call_id: started.tool_call_id.clone(),
                    tool_execution_id: started.tool_execution_id.clone(),
                    turn_id: started.turn_id.clone(),
                    tool_name: tool_name.to_string(),
                    input_json,
                    ..Default::default()
                })?);
                active = Some(Call {
                    started,
                    tool: tool_name.to_string(),
                    arguments,
                    before: app,
                });
            }
            SessionEvent::ToolFinished {
                call_id,
                outcome,
                result,
            } => {
                let call = active
                    .take()
                    .context("terminal event has no matching call")?;
                ensure!(
                    call.started.session_id == session
                        && call.started.turn_id == turn.to_string()
                        && call.started.tool_call_id == call_id.as_str(),
                    "mismatched tool identity"
                );
                // ACP announces a tool before permission. Session facts distinguish
                // that intent from the start of an authorized execution.
                if outcome == ToolOutcomeKind::Denied {
                    ensure!(call.before == app, "denied operation changed the workspace");
                    projected.push(record(&proto::ToolCallDenied {
                        session_id: session,
                        tool_call_id: call.started.tool_call_id,
                        tool_execution_id: call.started.tool_execution_id,
                        turn_id: Some(call.started.turn_id),
                        reason: result,
                    })?);
                    continue;
                }
                projected.push(record(&call.started)?);
                let mut capture = None;
                if matches!(call.tool.as_str(), "bash" | "shell") {
                    if let Some(value) = captures.get(cursor) {
                        let next = Capture::deserialize(value)?;
                        if call.arguments["command"] == next.command {
                            ensure!(
                                next.error.is_some() != next.exit_code.is_some(),
                                "ambiguous command result"
                            );
                            capture = Some(next);
                        }
                    }
                    ensure!(
                        capture.is_some() || outcome != ToolOutcomeKind::Completed,
                        "unobserved shell execution"
                    );
                }
                let mut fact = terminal(&call, outcome, result, capture.as_ref())?;
                if let Some(c) = &capture {
                    fact["capture_index"] = cursor.into();
                    cursor += 1;
                    ensure!(
                        c.writes.iter().all(|path| *path == "app.conf"),
                        "unexpected command mutation"
                    );
                }
                projected.push(fact);
                if call.before != app {
                    ensure!(
                        (matches!(call.tool.as_str(), "edit" | "write")
                            && call.arguments["path"] == "app.conf")
                            || capture.is_some_and(|c| c.writes.contains(&"app.conf")),
                        "unattributed file change"
                    );
                    projected.push(file_change(&call, &app)?);
                }
            }
            _ => {}
        }
    }
    ensure!(
        active.is_none() && cursor == captures.len(),
        "incomplete call or unmatched command capture"
    );
    Ok(projected)
}

/// Verify the previous turn's protobuf receipt before restoring the workspace.
pub fn verify_change(wire: &str, session: &str, app: &str) -> Result<()> {
    let change = proto::FileChanged::decode_from_slice(&hex::decode(wire)?)?;
    ensure!(
        change.session_id == session
            && change.turn_id == "1"
            && change.tool_call_id == "action-1"
            && change.path == "app.conf"
            && change.diff.added_lines == Some(2)
            && change.diff.removed_lines == Some(2)
            && change.before_ref.as_option()
                == Some(&artifact(crate::workspace::BEFORE.as_bytes(), "text/plain"))
            && change.after_ref.as_option() == Some(&artifact(app.as_bytes(), "text/plain")),
        "previous file change does not match the session and workspace"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
