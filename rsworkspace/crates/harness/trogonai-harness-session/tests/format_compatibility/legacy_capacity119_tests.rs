use super::{
    Harness, LEGACY_SNAPSHOT_V1, LEGACY_SNAPSHOT_V2, MANIFEST_FILE, Mode, NoImageRepair, ROOT, ResumeOptions, SESSION,
    SessionId, WorkspaceRoot, block_on, home, resume_result, session_dir_with, store_in,
};
use trogonai_harness_session::durable_state::{DurableHistory, DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::session_metadata::MAX_SESSION_METADATA_BYTES;
use trogonai_harness_session::store_types::{AUTOMATIC_LEGACY_MAX_BYTES, MAX_SESSION_BYTES, StorageFormat};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::service_tier::ServiceTierPreference;
use trogonai_harness_types::{ConversationLanguage, ModelId, ProviderUsage, UnixMillis, UserTurn};

#[derive(Clone, Copy, Debug)]
enum LegacyFixture {
    V1,
    V2,
}

impl LegacyFixture {
    fn source(self) -> &'static str {
        match self {
            Self::V1 => LEGACY_SNAPSHOT_V1,
            Self::V2 => LEGACY_SNAPSHOT_V2,
        }
    }

    fn storage_format(self) -> StorageFormat {
        match self {
            Self::V1 => StorageFormat::LegacyV1,
            Self::V2 => StorageFormat::LegacyV2,
        }
    }

    fn expected_state(self) -> DurableSessionState {
        let (turns, input, output) = match self {
            Self::V1 => (
                [
                    ("what does the log say", "it says the session resumed"),
                    ("and the second turn", "the second turn is here too"),
                ],
                120,
                45,
            ),
            Self::V2 => (
                [
                    ("what does schema two say", "it says schema two resumed"),
                    (
                        "and the second turn in schema two",
                        "the second turn in schema two is here too",
                    ),
                ],
                80,
                30,
            ),
        };
        let mut state = DurableSessionState::new(
            SessionId::new(SESSION).expect("the fixture session id"),
            WorkspaceRoot::new(ROOT).expect("the fixture workspace"),
            UnixMillis::new(1_700_000_000_000),
            DurableSessionPreferences {
                provider: None,
                model: ModelId::new("r-model").expect("the fixture settings model"),
                effort: ReasoningEffort::Auto,
                fast_mode: false,
                service_tier: ServiceTierPreference::Off,
            },
        );
        state.updated_at = UnixMillis::new(1_700_000_060_000);
        state.conversation_language = ConversationLanguage::new("en").expect("the fixture language");
        state.history = DurableHistory::new(
            turns
                .into_iter()
                .map(|(user, assistant)| {
                    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(user), assistant)))
                })
                .collect(),
        );
        state.total_input_tokens = input;
        state.total_output_tokens = output;
        state
    }
}

#[derive(Clone, Copy, Debug)]
enum ReadPolicy {
    Default,
    Named,
}

impl ReadPolicy {
    fn options(self) -> ResumeOptions {
        ResumeOptions {
            allow_large_legacy: matches!(self, Self::Named),
            ..ResumeOptions::default()
        }
    }
}

fn assert_expected_state(state: &DurableSessionState, expected: &DurableSessionState) {
    assert_eq!(state, expected, "the complete fixture state survives");
    assert_eq!(state.history.turns().len(), 2);
    assert!(state.reply_usage.receipts().is_empty());
    assert_eq!(
        state.reply_usage.total(),
        ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: None,
            charged_micros: None,
        }
    );
    for turn in state.history.turns() {
        assert_eq!(turn.summary(), None, "missing turn accounting stays absent");
    }
}

fn assert_public_capacity(fixture: LegacyFixture, policy: ReadPolicy) {
    let original = fixture.source();
    assert!(original.len() < MAX_SESSION_METADATA_BYTES);
    let target_size = MAX_SESSION_METADATA_BYTES
        .checked_add(1)
        .expect("one byte above the metadata cap");
    let mut text = original.to_owned();
    text.push_str(&" ".repeat(target_size - original.len()));
    assert_eq!(text.len(), target_size);
    assert_eq!(&text.as_bytes()[..original.len()], original.as_bytes());
    assert!(text.as_bytes()[original.len()..].iter().all(|byte| *byte == b' '));
    assert!(text.len() <= MAX_SESSION_BYTES);
    assert!((text.len() as u64) <= AUTOMATIC_LEGACY_MAX_BYTES);

    let (home, sessions) = home();
    session_dir_with(&sessions, &[(MANIFEST_FILE, &text)]);
    let dir = sessions.dir(SESSION).expect("the original fixture directory");
    let before_names = dir.names();
    let root_names = sessions.names();
    assert_eq!(before_names, vec![MANIFEST_FILE.to_owned()]);
    let harness = Harness::new();
    let store = store_in(&home);
    let id = SessionId::new(SESSION).expect("the fixture session id");
    let options = policy.options();
    let expected = fixture.expected_state();

    let read = block_on(store.load_read_only_detail(&id, &options, &harness.host()))
        .expect("valid legacy input remains publicly readable above the metadata cap");
    assert_eq!(read.storage_format, fixture.storage_format());
    assert_expected_state(&read.state, &expected);
    assert_eq!(dir.read(MANIFEST_FILE).as_deref(), Some(text.as_bytes()));
    assert_eq!(dir.mode_of(MANIFEST_FILE), Some(Mode::PRIVATE_FILE));
    assert_eq!(dir.names(), before_names);
    assert_eq!(sessions.names(), root_names);
    eprintln!(
        "LEGACY_CAPACITY119 fixture={fixture:?} policy={policy:?} bytes={} read_only=ok",
        text.len()
    );

    let result = match policy {
        ReadPolicy::Default => resume_result(&home, &harness),
        ReadPolicy::Named => {
            block_on(store.resume_for_write(&id, &options, &NoImageRepair, &harness.wait(), &harness.host()))
        }
    };
    if let Err(error) = &result {
        eprintln!("LEGACY_CAPACITY119 fixture={fixture:?} policy={policy:?} writable={error:?}");
        assert_eq!(dir.read(MANIFEST_FILE).as_deref(), Some(text.as_bytes()));
        assert_eq!(
            dir.read("session.legacy.json").as_deref(),
            Some(text.as_bytes()),
            "the failed migration retains the exact original stable backup"
        );
        assert_eq!(dir.mode_of("session.legacy.json"), Some(Mode::PRIVATE_FILE));
    }
    let session = result.expect("a supported legacy snapshot above the metadata cap migrates");
    assert_expected_state(session.state(), &expected);
    drop(session);

    let reopened = block_on(store_in(&home).load_read_only_detail(&id, &options, &harness.host()))
        .expect("the migrated archive is publicly readable through a fresh store");
    assert_eq!(reopened.storage_format, StorageFormat::Conversation);
    assert_expected_state(&reopened.state, &expected);
    assert!(
        dir.read("session.legacy.json").is_none(),
        "successful import uses the existing stable-backup cleanup contract"
    );
}

#[test]
fn v1_above_metadata_cap_migrates_with_default_options119() {
    assert_public_capacity(LegacyFixture::V1, ReadPolicy::Default);
}

#[test]
fn v1_above_metadata_cap_migrates_when_asked_by_name119() {
    assert_public_capacity(LegacyFixture::V1, ReadPolicy::Named);
}

#[test]
fn v2_above_metadata_cap_migrates_with_default_options119() {
    assert_public_capacity(LegacyFixture::V2, ReadPolicy::Default);
}

#[test]
fn v2_above_metadata_cap_migrates_when_asked_by_name119() {
    assert_public_capacity(LegacyFixture::V2, ReadPolicy::Named);
}
