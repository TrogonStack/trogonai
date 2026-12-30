use super::*;

fn pair(tool: &str, arguments: Value, outcome: &str, result: &str) -> [Value; 2] {
    let row = |event: Value| json!({"session":"example","turn":2,"app":"a\nb\nc\n","event":event});
    [
        row(
            json!({"type":"tool_started","tool_name":tool,"call_id":"c1","arguments_json":arguments.to_string()}),
        ),
        row(json!({"type":"tool_finished","call_id":"c1","outcome":outcome,"result":result})),
    ]
}

#[test]
fn file_diff_is_joined_to_the_call_and_compares_the_observed_bytes() -> Result<()> {
    let mut events = pair("edit", json!({"path":"app.conf"}), "completed", "edited");
    events[1]["app"] = "z\na\nc\n".into();
    let facts = project(&events, &[])?;
    assert_eq!(facts.len(), 4);
    assert_eq!(facts[3]["type"], "FileChanged");
    let change = proto::FileChanged::decode_from_slice(&hex::decode(
        facts[3]["wire"].as_str().context("no wire")?,
    )?)?;
    assert_eq!(change.session_id, "example");
    assert_eq!(change.turn_id, "2");
    assert_eq!(change.tool_call_id, "c1");
    assert_eq!(change.diff.removed_lines, Some(1));
    assert_eq!(change.diff.added_lines, Some(1));
    assert_eq!(
        change.after_ref.digest.value,
        Sha256::digest(b"z\na\nc\n").to_vec()
    );
    Ok(())
}

#[test]
fn nonzero_commands_preserve_raw_replay_separately_from_rendered_text() -> Result<()> {
    let events = pair(
        "bash",
        json!({"command":"grep pattern file"}),
        "failed",
        "short",
    );
    let captures = [
        json!({"command":"grep pattern file","stdout":"abcdefg","stderr":"message","writes":[],"exit_code":1}),
    ];
    let facts = project(&events, &captures)?;
    let row = &facts[2];
    assert_eq!(row["type"], "ToolCallCompleted");
    let done = proto::ToolCallCompleted::decode_from_slice(&hex::decode(
        row["wire"].as_str().context("no wire")?,
    )?)?;
    assert_eq!(
        done.result.status,
        proto::ToolCallResultStatus::ApplicationError
    );
    assert!(
        matches!(&done.result.kind,Some(proto::tool_call_result::Kind::Text(t)) if t.content=="short" && t.truncated==Some(true))
    );
    let blob = hex::decode(row["replay_hex"].as_str().context("no replay")?)?;
    assert_eq!(
        done.output_replay.artifact.digest.value,
        Sha256::digest(&blob).to_vec()
    );
    let index =
        replay::ReplayIndex::decode_from_slice(&blob[done.output_replay.index_offset as usize..])?;
    assert_eq!(index.frame_count, 2);
    assert_eq!(index.output_byte_count, 14);
    for (entry, expected) in index.entries.iter().zip(["abcdefg", "message"]) {
        let offset = entry.byte_offset as usize;
        let len = u32::from_le_bytes(blob[offset..offset + 4].try_into()?) as usize;
        let frame = replay::ReplayFrame::decode_from_slice(&blob[offset + 4..offset + 4 + len])?;
        assert_eq!(frame.payload.as_deref(), Some(expected.as_bytes()));
    }
    Ok(())
}

#[test]
fn refusals_never_start_execution_and_unknown_effects_are_never_guessed() -> Result<()> {
    let mut events = pair(
        "bash",
        json!({"command":"cat app.conf"}),
        "denied",
        "refused",
    );
    let facts = project(&events, &[])?;
    assert_eq!(facts.len(), 2);
    assert_eq!(facts[0]["type"], "ToolCallRequested");
    assert_eq!(facts[1]["type"], "ToolCallDenied");
    assert_eq!(facts[1]["event"]["reason"], "refused");
    events[1]["event"]["outcome"] = "failed".into();
    let failed = project(&events, &[])?;
    assert_eq!(failed[1]["type"], "ToolCallStarted");
    assert_eq!(failed[2]["type"], "ToolCallFailed");
    assert!(
        project(
            &events,
            &[json!({"command":"other","stdout":"","stderr":"","writes":[],"exit_code":0})]
        )
        .is_err()
    );
    events[1]["event"]["outcome"] = "completed".into();
    assert!(project(&events, &[]).is_err());
    events[1]["event"]["outcome"] = "denied".into();
    events[1]["turn"] = 3.into();
    assert!(project(&events, &[]).is_err());
    assert!(project(&events[1..], &[]).is_err());
    Ok(())
}
