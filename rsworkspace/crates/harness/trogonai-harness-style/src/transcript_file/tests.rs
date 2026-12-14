use std::num::{NonZeroU32, NonZeroU64};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures_executor::block_on;
use trogonai_harness_agent::model_call_hook::{CallMessages, ModelCallHook, ModelCallIndex, ModelCallReport};
use trogonai_harness_contracts::ProviderError;
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{
    Message, ModelId, ProviderId, ProviderReplay, ProviderSelection, ProviderUsage, StepId, ToolCallId, ToolName,
    ToolStatus,
};

use super::TranscriptFile;
use crate::session_files::SessionFiles;

const SESSION: &str = "/home/ada/.trogonai/sessions/s-1";

fn index(call: u64) -> ModelCallIndex {
    ModelCallIndex {
        turn: NonZeroU64::MIN,
        step: StepId::new(call),
        call: NonZeroU64::new(call).unwrap(),
        attempt: NonZeroU32::MIN,
    }
}

fn hook() -> (Arc<MemoryFileSystem>, TranscriptFile) {
    let files = Arc::new(MemoryFileSystem::new());
    let hook = TranscriptFile::new(files.clone(), SessionFiles::in_directory(Path::new(SESSION)));
    (files, hook)
}

fn reply(text: &str) -> ProviderCompletion {
    ProviderCompletion {
        content: Some(text.to_owned()),
        ..ProviderCompletion::default()
    }
}

fn usage(input: u64, output: u64) -> ProviderUsage {
    ProviderUsage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        ..ProviderUsage::default()
    }
}

fn answer(hook: &TranscriptFile, call: u64, sent: &[Message], text: &str, replaced: bool) -> Option<String> {
    let model = ModelId::from_static("m");
    let reply = reply(text);
    block_on(hook.after_call(&ModelCallReport {
        call: index(call),
        model: &model,
        usage: usage(100, 10),
        started_at: SystemTime::UNIX_EPOCH,
        elapsed: Duration::from_millis(1_500),
        replaced,
        sent,
        reply: &reply,
    }))
}

fn read(files: &MemoryFileSystem, path: &Path) -> Vec<u8> {
    block_on(files.read(path)).unwrap()
}

fn transcript(files: &MemoryFileSystem) -> Vec<Message> {
    serde_json::from_slice(&read(files, Path::new(&format!("{SESSION}/transcript.json")))).unwrap()
}

fn write_transcript(files: &MemoryFileSystem, bytes: &[u8]) {
    block_on(files.write(Path::new(&format!("{SESSION}/transcript.json")), bytes)).unwrap();
}

fn tool_result(content: &str) -> Message {
    Message::tool_result(
        ToolCallId::new("c-1").unwrap(),
        ToolName::new("bash").unwrap(),
        content,
        ToolStatus::Success,
    )
}

fn final_reply(text: &str) -> Message {
    Message::Assistant {
        content: Some(text.to_owned()),
        tool_calls: Vec::new(),
        provider_replay: None,
        standalone_response: true,
    }
}

fn first_turn() -> Vec<Message> {
    vec![Message::system("prompt"), Message::user("task")]
}

#[test]
fn an_answered_call_writes_the_conversation_and_reply_and_meters_it() {
    let (files, hook) = hook();

    let line = answer(&hook, 1, &first_turn(), "done", false);

    let mut expected = first_turn();
    expected.push(final_reply("done"));
    assert_eq!(transcript(&files), expected);
    let line = line.unwrap();
    assert_eq!(line, "[call 1] context 100 tokens, total 110 tokens, 1.50s");
    let log = read(&files, Path::new(&format!("{SESSION}/transcript.log")));
    assert_eq!(String::from_utf8(log).unwrap(), format!("{line}\n"));
}

#[test]
fn every_answered_call_appends_its_own_line() {
    let (files, hook) = hook();

    answer(&hook, 1, &first_turn(), "one", false);
    answer(&hook, 2, &first_turn(), "two", false);

    let log = String::from_utf8(read(&files, Path::new(&format!("{SESSION}/transcript.log")))).unwrap();
    assert_eq!(
        log,
        "[call 1] context 100 tokens, total 110 tokens, 1.50s\n[call 2] context 100 tokens, total 220 tokens, 1.50s\n"
    );
}

#[test]
fn a_call_before_anything_was_written_keeps_the_turns_messages() {
    let (_, hook) = hook();

    assert_eq!(block_on(hook.before_call(index(1), &first_turn())), CallMessages::Keep);
}

#[test]
fn an_untouched_transcript_keeps_the_turns_messages() {
    let (_, hook) = hook();
    answer(&hook, 1, &first_turn(), "done", false);
    let mut assembled = first_turn();
    assembled.extend([final_reply("done"), Message::user("next")]);

    assert_eq!(block_on(hook.before_call(index(2), &assembled)), CallMessages::Keep);
}

#[test]
fn an_edited_transcript_becomes_the_base_of_the_next_request() {
    let (files, hook) = hook();
    answer(&hook, 1, &first_turn(), "done", false);
    let edited = vec![Message::system("prompt"), Message::user("shorter"), final_reply("done")];
    write_transcript(&files, &serde_json::to_vec(&edited).unwrap());
    let mut assembled = first_turn();
    assembled.extend([final_reply("done"), Message::user("next")]);

    let mut expected = edited;
    expected.push(Message::user("next"));
    assert_eq!(
        block_on(hook.before_call(index(2), &assembled)),
        CallMessages::Replace(expected)
    );
}

#[test]
fn once_an_edit_is_in_use_it_stays_the_base_of_later_requests() {
    let (_, hook) = hook();
    let edited = vec![Message::system("prompt"), Message::user("shorter")];
    answer(&hook, 1, &edited, "done", true);
    let mut assembled = first_turn();
    assembled.extend([final_reply("done"), tool_result("out")]);

    assert_eq!(
        block_on(hook.before_call(index(2), &assembled)),
        CallMessages::Replace(vec![
            Message::system("prompt"),
            Message::user("shorter"),
            final_reply("done"),
            tool_result("out"),
        ])
    );
}

#[test]
fn an_edit_that_does_not_parse_keeps_the_turns_messages_and_says_why() {
    let (files, hook) = hook();
    answer(&hook, 1, &first_turn(), "done", false);
    write_transcript(&files, b"[{\"role\": \"user\"");
    let mut assembled = first_turn();
    assembled.extend([final_reply("done"), tool_result("out")]);

    let CallMessages::Replace(sent) = block_on(hook.before_call(index(2), &assembled)) else {
        panic!("an unreadable edit must be reported to the model");
    };

    assert_eq!(sent[..3], assembled[..3]);
    let Message::ToolResult { content, .. } = &sent[3] else {
        panic!("the note rides on the tool result");
    };
    assert!(
        content.starts_with("out\n\n<context-note kind=\"runtime-guidance\">"),
        "{content}"
    );
    assert!(
        content.contains(&format!(
            "The transcript at {SESSION}/transcript.json could not be used ("
        )),
        "{content}"
    );
    assert_eq!(sent.len(), 4);
}

#[test]
fn an_edit_that_empties_the_transcript_is_not_used() {
    let (files, hook) = hook();
    answer(&hook, 1, &first_turn(), "done", false);
    write_transcript(&files, b"[]");
    let mut assembled = first_turn();
    assembled.extend([final_reply("done"), Message::user("next")]);

    let CallMessages::Replace(sent) = block_on(hook.before_call(index(2), &assembled)) else {
        panic!("an empty edit must be reported to the model");
    };

    let Some(Message::User { content, .. }) = sent.last() else {
        panic!("the note rides on the prompt");
    };
    assert!(content.starts_with("next\n\n<context-note"), "{content}");
    assert!(content.contains("(it holds no messages)"), "{content}");
}

#[test]
fn a_refused_edit_puts_the_accepted_transcript_back_and_says_so() {
    let (files, hook) = hook();
    answer(&hook, 1, &first_turn(), "done", false);
    let accepted = read(&files, Path::new(&format!("{SESSION}/transcript.json")));
    let edited = vec![Message::system("prompt"), Message::user("shorter")];
    write_transcript(&files, &serde_json::to_vec(&edited).unwrap());
    let mut assembled = first_turn();
    assembled.extend([final_reply("done"), Message::user("next")]);
    let _ = block_on(hook.before_call(index(2), &assembled));

    let note = block_on(hook.rejected(index(2), &ProviderError::BadRequest("too odd".to_owned()))).unwrap();

    assert_eq!(read(&files, Path::new(&format!("{SESSION}/transcript.json"))), accepted);
    assert_eq!(
        note,
        format!(
            "The provider refused the request built from the edited transcript (provider rejected the request: too odd). \
The last accepted transcript is back in use, and {SESSION}/transcript.json holds it again."
        )
    );
}

#[test]
fn a_reply_keeps_the_providers_rendering_when_the_transcript_carries_it_forward() {
    let (_, hook) = hook();
    let edited = vec![Message::system("prompt"), Message::user("shorter")];
    answer(&hook, 1, &edited, "done", true);
    let replay = ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::Gateway,
            model: ModelId::from_static("m"),
        },
        parts_json: "[]".to_owned(),
    };
    let turn_reply = Message::Assistant {
        content: Some("done".to_owned()),
        tool_calls: Vec::new(),
        provider_replay: Some(replay),
        standalone_response: true,
    };
    let mut assembled = first_turn();
    assembled.extend([turn_reply.clone(), Message::user("next")]);

    assert_eq!(
        block_on(hook.before_call(index(2), &assembled)),
        CallMessages::Replace(vec![
            Message::system("prompt"),
            Message::user("shorter"),
            turn_reply,
            Message::user("next"),
        ])
    );
}

#[test]
fn a_reply_carried_forward_is_the_turns_copy_when_both_say_the_same() {
    let (_, hook) = hook();
    let edited = vec![Message::system("prompt"), Message::user("shorter")];
    answer(&hook, 1, &edited, "done", true);
    let kept_without_text = Message::Assistant {
        content: None,
        tool_calls: Vec::new(),
        provider_replay: None,
        standalone_response: false,
    };
    let mut assembled = first_turn();
    assembled.extend([kept_without_text.clone(), Message::user("next")]);

    assert_eq!(
        block_on(hook.before_call(index(2), &assembled)),
        CallMessages::Replace(vec![
            Message::system("prompt"),
            Message::user("shorter"),
            kept_without_text,
            Message::user("next"),
        ])
    );
}

#[test]
fn a_reply_the_turn_kept_differently_is_carried_forward_as_written() {
    let (_, hook) = hook();
    let edited = vec![Message::system("prompt"), Message::user("shorter")];
    answer(&hook, 1, &edited, "done", true);
    let mut assembled = first_turn();
    assembled.extend([final_reply("something else"), Message::user("next")]);

    assert_eq!(
        block_on(hook.before_call(index(2), &assembled)),
        CallMessages::Replace(vec![
            Message::system("prompt"),
            Message::user("shorter"),
            final_reply("done"),
            Message::user("next"),
        ])
    );
}
