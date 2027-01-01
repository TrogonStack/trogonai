//! Assertions run in the guest. A planned refusal is only a pass if it was observed.
use crate::{Settings, compose::Command, workspace};
use anyhow::{Context, Result, ensure};
use serde_json::Value;

pub fn check(record: &Value, settings: Settings) -> Result<()> {
    let case = record["case"].as_str().context("no case")?;
    let resumed = record["resume"] == true;
    let recovery = matches!(case, "interrupt" | "recover");
    let interrupted = recovery && !resumed;
    let requests = record["requests"]
        .as_array()
        .context("missing provider trace")?;
    let events = record["events"].as_array().context("missing event trace")?;
    let captures = record["captures"]
        .as_array()
        .context("missing command evidence")?;
    let facts = record["facts"]
        .as_array()
        .context("missing protobuf evidence")?;
    let checks = record["checks"]
        .as_array()
        .context("missing contract trace")?;
    let first = requests.first().context("provider not invoked")?;
    let last = events.last().context("no session events")?;
    ensure!(
        events.iter().all(|e| e["session"] == record["session"]
            && e["turn"] == if resumed && !recovery { 2 } else { 1 }),
        "wrong session or turn"
    );
    if interrupted {
        ensure!(
            record["interrupted"] == true
                && record["reply"].is_null()
                && last["event"]["type"] == "turn_finished"
                && last["event"]["outcome"] == "interrupted"
                && events[..events.len() - 1]
                    .iter()
                    .all(|e| e["event"]["type"] != "turn_finished"),
            "missing interrupted turn notification"
        );
    } else {
        ensure!(
            last["event"]["type"] == "turn_finished",
            "missing stop reason"
        );
    }
    let completed = last["event"]["outcome"] == "completed";
    let expected = match (settings.file_tools, settings.command) {
        (true, _) if record["file_rule"] == "deny" => vec!["read", "bash"],
        (true, _) => vec!["read", "bash", "edit", "write"],
        (false, Command::Workspace) => vec!["shell"],
        _ => vec!["bash"],
    };
    for request in requests {
        let tools = request["tools"]
            .as_array()
            .context("missing declarations")?;
        ensure!(
            tools
                .iter()
                .filter_map(|t| t["name"].as_str())
                .eq(expected.iter().copied()),
            "wrong offered tools"
        );
        let messages = request["messages"]
            .as_array()
            .context("missing conversation")?;
        ensure!(
            request["messages"]
                .to_string()
                .matches(workspace::MARKER)
                .count()
                == 1,
            "guidance missing or repeated"
        );
        let role = if settings.system_guidance {
            "system"
        } else {
            "user"
        };
        ensure!(
            messages
                .iter()
                .any(|m| m["role"] == role && m.to_string().contains(workspace::MARKER)),
            "wrong guidance placement"
        );
    }
    if let Some(bash) = first["tools"]
        .as_array()
        .and_then(|ts| ts.iter().find(|t| t["name"] == "bash"))
    {
        ensure!(
            record["invalid_timeout_s_accepted"] == (settings.command == Command::Pi),
            "wrong timeout argument handling"
        );
        let required = &bash["input_schema"]["required"];
        ensure!(
            required
                == &if settings.command == Command::Pi {
                    serde_json::json!(["command"])
                } else {
                    serde_json::json!(["command", "description"])
                },
            "wrong Bash schema"
        );
    }
    let changes = facts.iter().filter(|f| f["type"] == "FileChanged").count();
    let calls = events
        .iter()
        .map(|e| &e["event"])
        .filter(|e| e["type"] == "tool_finished")
        .collect::<Vec<_>>();
    let denied = case.ends_with("-denied");
    let long = case == "long-output";
    let premature = case == "early";
    let updated = !(denied || long || premature || case == "overlap");
    ensure!(
        record["workspace_verified"] == true
            && record["app"]
                == if updated {
                    workspace::AFTER
                } else {
                    workspace::BEFORE
                },
        "workspace mismatch"
    );
    ensure!(
        changes == usize::from(updated && !resumed),
        "unexpected file changes"
    );
    if interrupted {
        ensure!(
            record["claims"] == 0 && checks.is_empty(),
            "interrupted request spent a completion claim"
        );
    } else if settings.completion {
        ensure!(
            record["claims"] == if resumed && !recovery { 2 } else { 1 },
            "missing persisted claim"
        );

        ensure!(
            checks == &[Value::Bool(updated)],
            "completion check did not judge the workspace"
        );
        ensure!(completed == updated, "completion result ignored");
    } else {
        ensure!(checks.is_empty(), "unexpected completion check");
    }
    if resumed {
        ensure!(
            calls.is_empty()
                && captures.is_empty()
                && requests.len() == 1
                && completed
                && record["failure"].is_null(),
            "reopen did not finish read-only"
        );
        let history = first["messages"].to_string();
        if recovery {
            let messages = first["messages"].as_array().context("no messages")?;
            ensure!(
                record["mutate"] == false
                    && record["file_rule"] == "deny"
                    && record["prior_claims"] == 0
                    && first["step"] == crate::recovery::FINAL_STEP
                    && history.contains(crate::TASK)
                    && messages.iter().any(|message| {
                        let text = message.to_string();
                        message["role"] == "tool_result"
                            && text.contains("action-2")
                            && text.contains("port=8080")
                            && text.contains("debug=false")
                    }),
                "missing read-only recovery of the original verification"
            );
            return Ok(());
        }
        ensure!(
            history.contains("port=8080")
                && history.contains("debug=false")
                && history.contains("What changed?"),
            "lost task on reopen"
        );
        if case == "valid" {
            ensure!(
                history.contains("trial-adoption"),
                "accepted edit lost on reopen"
            );
        }
    } else if premature {
        ensure!(
            requests.len() == 1 && calls.is_empty() && completed != settings.completion,
            "premature claim was not controlled"
        );
    } else if long {
        ensure!(
            requests.len() == 2 && captures.len() == 1,
            "long output missing"
        );
        let shown = requests[1]["messages"].to_string();
        let raw = captures[0]["stdout"].as_str().context("no raw bytes")?;
        ensure!(
            raw.contains("CUT-HERE") && raw.contains("FIRST-LINE") && raw.contains("LAST-LINE"),
            "capture incomplete"
        );
        ensure!(
            shown.contains("LAST-LINE")
                && !shown.contains("CUT-HERE")
                && shown.contains("FIRST-LINE") == (settings.command == Command::FreeHand),
            "unexpected output cut"
        );
    } else if denied {
        if case == "file-denied" {
            ensure!(
                facts.iter().any(
                    |f| f["type"] == "ToolCallDenied" && f["event"]["toolCallId"] == "action-1"
                ),
                "missing file refusal"
            );
        }
        ensure!(
            record["mutate"] == false
                && captures
                    .iter()
                    .all(|c| c["writes"] == serde_json::json!([])),
            "mutation grant leaked"
        );
        ensure!(
            calls.iter().any(|call| call["outcome"] == "denied"
                || call["result"].to_string().to_lowercase().contains("denied"))
                || captures
                    .iter()
                    .any(|c| c["error"].to_string().contains("mutation denied")),
            "no recorded denial"
        );
    } else if case == "overlap" {
        ensure!(
            calls.iter().any(|call| call["result"]
                .to_string()
                .to_lowercase()
                .contains("overlap")),
            "no overlap rejection"
        );
    } else {
        ensure!(
            (completed || interrupted)
                && record["failure"].is_null()
                && !record["checkpoint"].is_null(),
            "task failed"
        );
        ensure!(
            calls.len() == 3 && calls.iter().all(|c| c["outcome"] == "completed"),
            "missing successful tool effects"
        );
        ensure!(requests.len() == 4, "expected a request after every tool");
        for (call, request) in calls.iter().zip(&requests[1..]) {
            let id = call["call_id"].as_str().context("no tool id")?;
            ensure!(
                request["messages"]
                    .as_array()
                    .context("no messages")?
                    .iter()
                    .any(|m| m["role"] == "tool_result" && m.to_string().contains(id)),
                "tool result not sent"
            );
        }
        let approval = events
            .iter()
            .map(|e| &e["event"])
            .find(|e| e["type"] == "permission_requested" && e["call_id"] == "action-2")
            .context("missing command approval")?;
        ensure!(
            approval["command"]
                == "# shell.run profile=clean workspace=root-fixed\ngrep -Fx 'port=8080' app.conf && grep -Fx 'debug=false' app.conf",
            "approval target changed"
        );
        if settings.command != Command::Workspace {
            ensure!(
                calls[2]["result"]
                    .as_str()
                    .is_some_and(|text| text.ends_with("[exit 0, 0.0s]")
                        == (settings.command == Command::FreeHand)),
                "wrong Bash presentation"
            );
        }
        let verification = captures.last().context("verification absent")?;
        ensure!(
            verification["exit_code"] == 0 && verification["stdout"] == "port=8080\ndebug=false\n",
            "verification failed"
        );
        let next = requests[1]["messages"].to_string();
        if case == "valid" {
            ensure!(
                next.contains("trial-adoption"),
                "edit did not reach next call"
            );
        }
        if case == "malformed" {
            ensure!(
                !next.contains("trial-adoption")
                    && next.contains("the previous transcript is used")
                    && next.contains(crate::TASK),
                "invalid edit was not rejected"
            );
        }
    }
    Ok(())
}
