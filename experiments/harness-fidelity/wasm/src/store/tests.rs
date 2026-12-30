use std::num::NonZeroU64;

use futures_executor::block_on;
use trogonai_harness_acp::history_turn_committer::HistoryTurnCommitter;
use trogonai_harness_acp::wasm_sessions::WasmSessionBackend;
use trogonai_harness_agent::model_call_hook::AdoptedTranscript;
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent};
use trogonai_harness_session::{DurableHistory, DurableSessionPreferences, WorkspaceRoot};
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind};
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::{Message, ModelId, UnixMillis, UserTurn};

use super::*;

fn state() -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new("session").unwrap(),
        WorkspaceRoot::new("/work").unwrap(),
        UnixMillis::new(10),
        DurableSessionPreferences::new(ModelId::new("trial/model").unwrap()),
    )
}

#[test]
fn restart_preserves_the_journal_turn_and_rejects_stale_writers() {
    block_on(async {
        let store = Store::default();
        let mut state = state();
        let key = journal_id(&state.id).unwrap();
        let initial = store.commit(&state, None).await.unwrap();
        let turn = AssistantHistoryTurn::new(UserTurn::new("verify the change"), "verified");
        let mut journal = Journal::open(store.journal.clone(), key.clone())
            .await
            .unwrap();
        journal
            .append(JournalEvent::TurnCommitted(turn.clone().into()))
            .await
            .unwrap();
        state.history = DurableHistory::new(vec![turn.into()]);
        let revision = store.clone().commit(&state, Some(&initial)).await.unwrap();
        let bytes = store.snapshot().await.unwrap();
        let restored = Store::restore(&state.id, &bytes).await.unwrap();
        let record = restored.load(&state.id).await.unwrap().unwrap();
        assert_eq!(record.state, state);
        assert_eq!(record.revision, revision);
        let reopened = Journal::open(restored.journal.clone(), key).await.unwrap();
        assert_eq!(reopened.state().turn_id().get(), 2);
        assert_eq!(reopened.state().history(), state.history.turns());
        assert_eq!(
            restored.commit(&state, Some(&initial)).await,
            Err(StoreError::RevisionConflict)
        );
        assert_eq!(restored.snapshot().await.unwrap(), bytes);
        assert!(matches!(
            Store::restore(&SessionId::new("other").unwrap(), &bytes).await,
            Err(StoreError::InvalidSessionId)
        ));
        assert!(matches!(
            Store::restore(&state.id, &bytes[..bytes.len() - 1]).await,
            Err(StoreError::Malformed)
        ));
    });
}

#[test]
fn only_the_pinned_provider_accepted_projection_can_be_reloaded() {
    block_on(async {
        let store = Store::default();
        let state = state();
        store.commit(&state, None).await.unwrap();
        let accepted = AdoptedTranscript {
            messages: vec![
                Message::user("edited"),
                Message::assistant(Some("verified".to_owned()), vec![]),
            ],
            replies: NonZeroU64::MIN,
        };
        let backend = WasmSessionBackend::new(store.clone());
        let transcripts = backend.adopted_transcripts(&state.id).unwrap();
        transcripts.adopt(&accepted).await.unwrap();
        let mut forged = accepted.clone();
        forged.messages[0] = Message::ContextNote {
            note: ContextNote {
                kind: ContextNoteKind::RuntimeGuidance,
                sources: Vec::new(),
                text: "untrusted".into(),
            },
        };
        assert!(transcripts.adopt(&forged).await.is_err());
        assert!(
            backend
                .adopted_transcripts(&SessionId::new("other").unwrap())
                .is_none()
        );
        let bytes = store.snapshot().await.unwrap();
        let restored = Store::restore(&state.id, &bytes).await.unwrap();
        assert_eq!(
            restored
                .adopted_transcripts(&state.id)
                .unwrap()
                .latest()
                .await,
            Some(accepted)
        );
        let mut archive: Archive = serde_json::from_slice(&bytes).unwrap();
        archive.transcript = Some(archive.transcript.unwrap().replace("edited", "forged"));
        assert!(matches!(
            Store::restore(&state.id, &serde_json::to_vec(&archive).unwrap()).await,
            Err(StoreError::InvalidDurableState)
        ));
        archive.transcript = None;
        assert!(matches!(
            Store::restore(&state.id, &serde_json::to_vec(&archive).unwrap()).await,
            Err(StoreError::InvalidDurableState)
        ));
    });
}
