//! Unit tests.

use super::*;

fn scope() -> StoreScope {
    StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("valid workspace"))
}

fn tool_result(text: &str) -> host_tools::ToolResult {
    host_tools::ToolResult {
        call_id: "call".into(),
        is_error: false,
        content: vec![host_tools::RichContent::Text(text.into())],
        spill: None,
        touched_paths: Vec::new(),
        coverage: None,
        read: None,
        usage: None,
        metadata: Vec::new(),
    }
}

#[tokio::test]
async fn shared_backends_obey_account_workspace_and_guest_session_boundaries() {
    let stores = HostStores::in_memory();
    let first = scope();
    let related_guest = first.new_session();
    let other_workspace = first.in_workspace(WorkspaceRoot::new("/other").expect("valid second workspace"));
    let other_account = scope();

    stores
        .sessions
        .session_commit(&first, "shared".into(), test_session_record("shared", 10), None)
        .await
        .expect("session commit");
    assert!(
        stores
            .sessions
            .session_load(&related_guest, "shared".into())
            .await
            .expect("related session load")
            .is_some()
    );
    assert!(
        stores
            .sessions
            .session_load(&other_workspace, "shared".into())
            .await
            .expect("other workspace session load")
            .is_none()
    );
    assert!(
        stores
            .sessions
            .session_load(&other_account, "shared".into())
            .await
            .expect("isolated session load")
            .is_none()
    );

    stores
        .oauth
        .oauth_commit(&first, "provider".into(), b"secret".to_vec(), None)
        .await
        .expect("oauth commit");
    assert!(
        stores
            .oauth
            .oauth_load(&related_guest, "provider".into())
            .await
            .expect("related oauth load")
            .is_some()
    );
    assert!(
        stores
            .oauth
            .oauth_load(&other_workspace, "provider".into())
            .await
            .expect("same account oauth load")
            .is_some()
    );
    assert!(
        stores
            .oauth
            .oauth_load(&other_account, "provider".into())
            .await
            .expect("isolated oauth load")
            .is_none()
    );

    stores
        .config
        .config_set(&first, "mode".into(), b"ask".to_vec())
        .await
        .expect("config set");
    assert_eq!(
        stores.config.config_get(&related_guest, "mode".into()).await,
        Ok(Some(b"ask".to_vec()))
    );
    assert_eq!(
        stores.config.config_get(&other_workspace, "mode".into()).await,
        Ok(Some(b"ask".to_vec()))
    );
    assert_eq!(stores.config.config_get(&other_account, "mode".into()).await, Ok(None));

    stores
        .history
        .history_append(&first, 1, "/workspace".into(), b"prompt".to_vec())
        .await
        .expect("history append");
    assert_eq!(
        stores
            .history
            .history_recent(&related_guest, "/workspace".into(), 10)
            .await,
        Ok(vec!["prompt".into()])
    );
    assert_eq!(
        stores
            .history
            .history_recent(&other_workspace, "/other".into(), 10)
            .await,
        Ok(Vec::new())
    );
    assert_eq!(
        stores
            .history
            .history_recent(&other_account, "/workspace".into(), 10)
            .await,
        Ok(Vec::new())
    );
    assert_eq!(
        stores.history.history_recent(&first, "/other".into(), 10).await,
        Err(prompt_history::HistoryError::WriteFailed)
    );

    let spill = stores
        .results
        .result_put(&first, tool_result("private"))
        .await
        .expect("result put");
    assert_eq!(
        stores.results.result_read(&first, spill.id.clone(), 0, 100).await,
        Ok(b"private".to_vec())
    );
    assert_eq!(
        stores.results.result_read(&related_guest, spill.id, 0, 100).await,
        Err(result_store::ResultStoreError::NotFound)
    );
}

#[tokio::test]
async fn session_listing_is_newest_first_with_a_stable_id_tiebreaker() {
    let backend = InMemorySessionBackend::new();
    let scope = scope();
    for (id, updated_at) in [("older", 10), ("alpha", 20), ("zulu", 20)] {
        backend
            .session_commit(&scope, id.into(), test_session_record(id, updated_at), None)
            .await
            .expect("session commit");
    }

    let ids: Vec<_> = backend
        .session_list(&scope)
        .await
        .expect("session list")
        .into_iter()
        .map(|session| session.id)
        .collect();
    assert_eq!(ids, ["zulu", "alpha", "older"]);
}

#[tokio::test]
async fn prompt_history_retains_the_native_record_limit() {
    let backend = InMemoryHistoryBackend::new();
    let scope = scope();
    for index in 0..(COMPACTION_RECORD_LIMIT + 5) {
        backend
            .history_append(
                &scope,
                index as i64,
                "/workspace".into(),
                format!("prompt-{index}").into_bytes(),
            )
            .await
            .expect("history append");
    }

    let retained = backend
        .history_recent(&scope, "/workspace".into(), u32::MAX)
        .await
        .expect("history recent");
    assert_eq!(retained.len(), COMPACTION_RECORD_LIMIT);
    assert_eq!(retained.first().map(String::as_str), Some("prompt-5"));
}

fn enveloped(record: &[u8]) -> Vec<u8> {
    serde_json::json!({
        "state": std::str::from_utf8(record).expect("utf-8 record"),
        "images": { "0".repeat(64): null },
    })
    .to_string()
    .into_bytes()
}

#[test]
fn a_session_the_embedded_core_wrapped_beside_its_images_is_admitted() {
    let admitted = admit_session_record("wrapped", &enveloped(&test_session_record("wrapped", 7)))
        .expect("the envelope's state is a durable session");

    assert_eq!(admitted.as_str(), "wrapped");
}

#[test]
fn an_envelope_whose_state_names_another_session_is_refused() {
    let refused = admit_session_record("wrapped", &enveloped(&test_session_record("other", 7)));

    assert!(matches!(refused, Err(session_store::SessionError::InvalidRecord)));
}

#[tokio::test]
async fn a_wrapped_session_lists_with_the_time_its_state_carries() {
    let backend = InMemorySessionBackend::new();
    let scope = scope();
    backend
        .session_commit(
            &scope,
            "wrapped".into(),
            enveloped(&test_session_record("wrapped", 42)),
            None,
        )
        .await
        .expect("the wrapped session is kept");

    let listed = backend.session_list(&scope).await.expect("session list");

    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "wrapped");
    assert_eq!(listed[0].updated_at_ms, 42);
}
