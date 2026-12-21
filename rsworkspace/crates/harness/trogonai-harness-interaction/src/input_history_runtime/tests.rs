use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_session::prompt_history::{AppendOutcome, PromptHistoryProvider};
use trogonai_harness_types::time::UnixMillis;

use super::*;

#[derive(Default)]
struct HistorySource {
    request: Mutex<Option<(String, usize)>>,
}

#[async_trait]
impl PromptHistoryProvider for HistorySource {
    async fn recent(&self, workspace_root: &str, limit: usize) -> Result<Vec<DurableBytes>, PromptHistoryError> {
        *self.request.lock().expect("request lock") = Some((workspace_root.to_owned(), limit));
        Ok((1..=limit)
            .map(|index| DurableBytes::from(format!("prompt-{index}")))
            .collect())
    }

    async fn append(
        &self,
        _at: UnixMillis,
        _workspace_root: &str,
        _text: &DurableBytes,
    ) -> Result<AppendOutcome, PromptHistoryError> {
        unreachable!("the input history bridge only reads")
    }

    async fn clear_workspace(&self, _workspace_root: &str) -> Result<(), PromptHistoryError> {
        unreachable!("the input history bridge only reads")
    }
}

#[test]
fn durable_entries_replace_composer_history_in_chronological_order() {
    let mut prompts = PromptHistory::new();
    prompts.install_text_entries(&["stale"]);
    let entries = [DurableBytes::from("older"), DurableBytes::from("newer")];

    install_prompt_history(&mut prompts, &entries).expect("text entries");

    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts.entry_text(0), Some("older"));
    assert_eq!(prompts.entry_text(1), Some("newer"));
}

#[test]
fn startup_load_requests_one_hundred_recent_prompts_for_this_workspace() {
    let source = Arc::new(HistorySource::default());
    let mut runtime = PromptHistoryRuntime::new();
    runtime.initialize_with_provider(true, source.clone());
    let mut prompts = PromptHistory::new();

    block_on(load_and_install_prompt_history(
        &mut runtime,
        "/tmp/workspace",
        &mut prompts,
    ))
    .expect("history loads");

    assert_eq!(
        *source.request.lock().expect("request lock"),
        Some(("/tmp/workspace".to_owned(), STARTUP_HISTORY_LIMIT))
    );
    assert_eq!(runtime.loaded_count(), STARTUP_HISTORY_LIMIT);
    assert_eq!(prompts.len(), STARTUP_HISTORY_LIMIT);
    assert_eq!(prompts.entry_text(0), Some("prompt-1"));
    assert_eq!(prompts.entry_text(99), Some("prompt-100"));
}

#[test]
fn a_non_text_entry_does_not_replace_existing_composer_history() {
    let mut prompts = PromptHistory::new();
    prompts.install_text_entries(&["existing"]);
    let entries = [DurableBytes::new(vec![0xff])];

    assert_eq!(
        install_prompt_history(&mut prompts, &entries),
        Err(InstallPromptHistoryError::EntryIsNotText)
    );
    assert_eq!(prompts.entry_text(0), Some("existing"));
}
