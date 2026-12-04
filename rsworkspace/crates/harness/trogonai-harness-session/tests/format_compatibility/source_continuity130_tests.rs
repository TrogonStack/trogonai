use super::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use trogonai_harness_session::durable_state::{DurableHistory, DurableSessionState};
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::{ConversationLanguage, UnixMillis, UserTurn};

struct SwitchSettings {
    dir: Arc<MemoryPrivateDir>,
    original: Vec<u8>,
    replacement: Vec<u8>,
    force_replacement: bool,
    called: AtomicBool,
    names_at_switch: Mutex<Vec<String>>,
}

impl std::fmt::Debug for SwitchSettings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SwitchSettings")
    }
}

#[async_trait]
impl MigrationSettings for SwitchSettings {
    async fn for_workspace(&self, workspace: &WorkspaceRoot) -> DurableSessionPreferences {
        assert!(!self.called.swap(true, Ordering::SeqCst));
        assert_eq!(workspace, &WorkspaceRoot::new(ROOT).expect("the workspace"));
        assert_eq!(self.dir.read(MANIFEST_FILE), Some(self.original.clone()));
        assert_eq!(self.dir.read("session.legacy.json"), Some(self.original.clone()));
        assert!(self.dir.read("component-publication-instance.json").is_none());
        assert!(self.dir.read("conversation-import.v7.json").is_none());
        assert!(self.dir.read("metadata.import-v7.preimage").is_none());
        *self.names_at_switch.lock().expect("switch names") = self.dir.names();
        if self.original != self.replacement || self.force_replacement {
            self.dir
                .put_file(MANIFEST_FILE, self.replacement.clone(), Mode::PRIVATE_FILE);
        }
        eprintln!("SOURCE_SWITCH130 callback=called source=A stable_backup=A manifest=B intent=absent counter=absent");
        FixedSettings.for_workspace(workspace).await
    }
}

pub(super) fn expected_state(switched: bool) -> DurableSessionState {
    let mut state = DurableSessionState::new(
        SessionId::new(SESSION).expect("the fixture session"),
        WorkspaceRoot::new(ROOT).expect("the fixture workspace"),
        UnixMillis::new(1_700_000_000_000),
        DurableSessionPreferences {
            provider: None,
            model: ModelId::new("r-model").expect("the fixture model"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        },
    );
    state.updated_at = UnixMillis::new(1_700_000_060_000);
    state.conversation_language = ConversationLanguage::new("en").expect("the fixture language");
    state.total_input_tokens = 120;
    state.total_output_tokens = 45;
    state.history = DurableHistory::new(
        [
            (
                if switched {
                    "what does the fog say"
                } else {
                    "what does the log say"
                },
                if switched {
                    "it says the session renamed"
                } else {
                    "it says the session resumed"
                },
            ),
            ("and the second turn", "the second turn is here too"),
        ]
        .into_iter()
        .map(|(user, assistant)| {
            HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(user), assistant)))
        })
        .collect(),
    );
    state
}

fn run_source_switch(switched: bool, rewrite_same: bool) {
    let original = LEGACY_SNAPSHOT_V1.as_bytes().to_vec();
    let replacement = if switched {
        LEGACY_SNAPSHOT_V1
            .replace("what does the log say", "what does the fog say")
            .replace("it says the session resumed", "it says the session renamed")
            .into_bytes()
    } else {
        original.clone()
    };
    assert_eq!(original.len(), replacement.len());
    assert!(original.len() < trogonai_harness_session::session_metadata::MAX_SESSION_METADATA_BYTES);
    let a: serde_json::Value = serde_json::from_slice(&original).expect("valid source A");
    let b: serde_json::Value = serde_json::from_slice(&replacement).expect("valid source B");
    assert_eq!(a["id"], b["id"]);
    assert_eq!(a["schema_version"], b["schema_version"]);
    if switched {
        assert_ne!(original, replacement);
    }
    let (home, sessions) = home();
    session_dir_with(&sessions, &[(MANIFEST_FILE, LEGACY_SNAPSHOT_V1)]);
    let dir = sessions.dir(SESSION).expect("the fixture directory");
    let settings = Arc::new(SwitchSettings {
        dir: Arc::clone(&dir),
        original: original.clone(),
        replacement: replacement.clone(),
        force_replacement: rewrite_same,
        called: AtomicBool::new(false),
        names_at_switch: Mutex::new(Vec::new()),
    });
    let root =
        block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable)).expect("the sessions root");
    let store = SessionStore::new(root, WorkspaceRoot::new(ROOT).expect("the workspace"), settings.clone());
    let harness = Harness::new();
    let result = block_on(store.resume_for_write(
        &SessionId::new(SESSION).expect("the id"),
        &ResumeOptions::default(),
        &NoImageRepair,
        &harness.wait(),
        &harness.host(),
    ));
    assert!(
        settings.called.load(Ordering::SeqCst),
        "the public migration settings hook ran"
    );
    match result {
        Ok(session) => {
            eprintln!(
                "SOURCE_SWITCH130 outcome=published state_a={} state_b={} counter_present={} stable_backup_present={}",
                session.state() == &expected_state(false),
                session.state() == &expected_state(true),
                dir.read("component-publication-instance.json").is_some(),
                dir.read("session.legacy.json").is_some()
            );
            assert!(
                !rewrite_same,
                "a changed file identity must refuse before import effects"
            );
            assert_eq!(
                session.state(),
                &expected_state(switched),
                "publication must describe the same source whose original was captured"
            );
            drop(session);
            let read = block_on(store_in(&home).load_read_only_detail(
                &SessionId::new(SESSION).expect("the id"),
                &ResumeOptions::default(),
                &harness.host(),
            ))
            .expect("the published state reopens");
            assert_eq!(read.state, expected_state(switched));
        }
        Err(error) => {
            eprintln!("SOURCE_SWITCH130 outcome=refused error={error:?}");
            assert!(
                switched || rewrite_same,
                "unchanged-source control must migrate: {error:?}"
            );
            assert_eq!(dir.read(MANIFEST_FILE), Some(replacement));
            assert_eq!(dir.read("session.legacy.json"), Some(original));
            assert_eq!(dir.mode_of(MANIFEST_FILE), Some(Mode::PRIVATE_FILE));
            assert_eq!(dir.mode_of("session.legacy.json"), Some(Mode::PRIVATE_FILE));
            assert_eq!(
                dir.names(),
                *settings.names_at_switch.lock().expect("the switch names"),
                "refusal precedes new intent, counter, archive or capture resources"
            );
        }
    }
}

#[test]
fn unchanged_source_across_public_settings_callback_migrates130() {
    run_source_switch(false, false);
}

#[test]
fn same_size_same_id_source_switch_before_import_never_publishes_stale_state130() {
    run_source_switch(true, false);
}

#[test]
fn same_bytes_with_replaced_identity_refuses_before_import_effects130() {
    run_source_switch(false, true);
}
