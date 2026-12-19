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
use trogonai_harness_types::{Message, ModelId, ProviderUsage, StepId};

use super::TranscriptFile;
use crate::session_files::SessionFiles;

const SESSION: &str = "/home/ada/.trogonai/sessions/s-1";
const REFUSAL_NOTE: &str = "The provider refused the request built from the edited transcript";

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

fn answer(hook: &TranscriptFile, call: u64, sent: &[Message], text: &str, replaced: bool) {
    let model = ModelId::from_static("m");
    let reply = reply(text);
    let _ = block_on(hook.after_call(&ModelCallReport {
        call: index(call),
        model: &model,
        usage: ProviderUsage {
            input_tokens: Some(100),
            output_tokens: Some(10),
            ..ProviderUsage::default()
        },
        started_at: SystemTime::UNIX_EPOCH,
        elapsed: Duration::from_millis(1_500),
        replaced,
        sent,
        reply: &reply,
    }));
}

fn read(files: &MemoryFileSystem, path: &Path) -> Vec<u8> {
    block_on(files.read(path)).unwrap()
}

fn write_transcript(files: &MemoryFileSystem, bytes: &[u8]) {
    block_on(files.write(Path::new(&format!("{SESSION}/transcript.json")), bytes)).unwrap();
}

fn first_turn() -> Vec<Message> {
    vec![Message::system("prompt"), Message::user("task")]
}

fn later_turn(assembled: Vec<Message>) -> Vec<Message> {
    let mut assembled = assembled;
    assembled.extend([
        Message::Assistant {
            content: Some("done".to_owned()),
            tool_calls: Vec::new(),
            provider_replay: None,
            standalone_response: true,
        },
        Message::user("next"),
    ]);
    assembled
}

fn refuse(hook: &TranscriptFile, call: u64) -> Option<String> {
    block_on(hook.rejected(index(call), &ProviderError::BadRequest("too odd".to_owned())))
}

#[test]
fn a_fresh_edit_the_provider_refuses_puts_the_accepted_transcript_back() {
    let (files, hook) = hook();
    answer(&hook, 1, &first_turn(), "done", false);
    let accepted = read(&files, Path::new(&format!("{SESSION}/transcript.json")));
    let edited = vec![Message::system("prompt"), Message::user("shorter")];
    write_transcript(&files, &serde_json::to_vec(&edited).unwrap());
    let assembled = later_turn(first_turn());

    assert!(matches!(
        block_on(hook.before_call(index(2), &assembled)),
        CallMessages::Replace(_)
    ));
    let note = refuse(&hook, 2).expect("a refused fresh edit is explained");

    assert_eq!(read(&files, Path::new(&format!("{SESSION}/transcript.json"))), accepted);
    assert!(note.starts_with(REFUSAL_NOTE), "{note}");
    assert!(refuse(&hook, 2).is_none(), "the same edit was restored twice");
    assert_eq!(read(&files, Path::new(&format!("{SESSION}/transcript.json"))), accepted);
}

#[test]
fn a_refusal_of_an_unchanged_accepted_transcript_leaves_the_file_alone() {
    let (files, hook) = hook();
    let edited = vec![Message::system("prompt"), Message::user("shorter")];
    answer(&hook, 1, &edited, "done", true);
    let accepted = read(&files, Path::new(&format!("{SESSION}/transcript.json")));
    let assembled = later_turn(first_turn());

    assert!(matches!(
        block_on(hook.before_call(index(2), &assembled)),
        CallMessages::Replace(_)
    ));

    assert!(
        refuse(&hook, 2).is_none(),
        "an unchanged accepted transcript was treated as a refused edit"
    );
    assert_eq!(read(&files, Path::new(&format!("{SESSION}/transcript.json"))), accepted);
}

#[test]
fn a_malformed_edit_is_not_restored_as_a_refused_edit() {
    let (files, hook) = hook();
    answer(&hook, 1, &first_turn(), "done", false);
    write_transcript(&files, b"[{\"role\": \"user\"");
    let malformed = read(&files, Path::new(&format!("{SESSION}/transcript.json")));
    let assembled = later_turn(first_turn());

    let CallMessages::Replace(sent) = block_on(hook.before_call(index(2), &assembled)) else {
        panic!("an unreadable edit must be reported to the model");
    };
    let Message::User { content, .. } = sent.last().expect("the note rides on the prompt") else {
        panic!("the note rides on the prompt");
    };
    assert!(content.contains("could not be used"), "{content}");

    assert!(
        refuse(&hook, 2).is_none(),
        "a malformed edit was treated as a refused edit"
    );
    assert_eq!(
        read(&files, Path::new(&format!("{SESSION}/transcript.json"))),
        malformed
    );
}

#[test]
fn a_later_fresh_edit_can_still_be_restored_after_an_accepted_one_was_carried() {
    let (files, hook) = hook();
    let accepted_edit = vec![Message::system("prompt"), Message::user("shorter")];
    answer(&hook, 1, &accepted_edit, "done", true);
    let assembled = later_turn(first_turn());
    let _ = block_on(hook.before_call(index(2), &assembled));
    answer(&hook, 2, &accepted_edit, "again", true);
    let accepted = read(&files, Path::new(&format!("{SESSION}/transcript.json")));

    let newer = vec![Message::system("prompt"), Message::user("shorter still")];
    write_transcript(&files, &serde_json::to_vec(&newer).unwrap());
    let mut next = later_turn(first_turn());
    next.push(Message::Assistant {
        content: Some("again".to_owned()),
        tool_calls: Vec::new(),
        provider_replay: None,
        standalone_response: true,
    });
    next.push(Message::user("once more"));
    let _ = block_on(hook.before_call(index(3), &next));

    let note = refuse(&hook, 3).expect("a later fresh edit can still be refused");
    assert!(note.starts_with(REFUSAL_NOTE), "{note}");
    assert_eq!(read(&files, Path::new(&format!("{SESSION}/transcript.json"))), accepted);
}
