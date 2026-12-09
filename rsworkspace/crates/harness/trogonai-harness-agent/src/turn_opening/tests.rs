use std::cell::Cell;

use async_trait::async_trait;
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::{ModelId, UserTurn};

use super::*;
use crate::prompt_queue::{PermissionSnapshot, PromptRoute};
use crate::runtime_config::GatewayTarget;

struct Catalog {
    resolved: Cell<usize>,
}

impl Catalog {
    fn new() -> Self {
        Self { resolved: Cell::new(0) }
    }
}

impl CapabilityResolver for Catalog {
    fn available(&self, model: &ModelId) -> Capabilities {
        Capabilities::resolve(model.as_str(), None)
    }

    fn resolve(&self, model: &ModelId) -> Result<Capabilities, Cancelled> {
        self.resolved.set(self.resolved.get() + 1);
        Ok(self.available(model))
    }
}

struct Surface(&'static str);

#[async_trait(?Send)]
impl SurfaceContext for Surface {
    async fn append_fixed(&self, messages: &mut Vec<Message>) {
        messages.push(Message::system(self.0));
    }

    async fn append_current(&self, _messages: &mut Vec<Message>) {}
}

fn a_model() -> ModelId {
    ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id")
}

fn a_job() -> QueuedPrompt {
    QueuedPrompt::new(
        "rename the file",
        PromptRoute {
            model: a_model(),
            authorization: Credential::new("secret").expect("a well-formed credential").into(),
            credential_source: None,
        },
        PermissionSnapshot {
            mode: trogonai_harness_contracts::permission::PermissionMode::Ask,
        },
    )
}

fn a_config() -> RuntimeConfig {
    let mut config = RuntimeConfig::new(
        GatewayTarget::new(trogonai_harness_gateway::ChatUrl::default(), 3),
        trogonai_harness_host::CancelToken::new(),
    );
    config.preamble.system_prompt = "be careful".to_owned();
    config
}

fn open(
    catalog: &Catalog,
    surface: &Surface,
    config: &RuntimeConfig,
    job: &QueuedPrompt,
) -> Result<TurnOpening, Cancelled> {
    let tracer = Tracer::disabled();
    let runtime = TurnOpeningRuntime {
        capabilities: catalog,
        surface,
        tracer: &tracer,
    };
    futures_executor::block_on(TurnOpening::open(&runtime, config, job, TraceContext::new()))
}

#[test]
fn a_plain_turn_is_laid_out_from_what_is_already_known() {
    let catalog = Catalog::new();
    let opening = open(&catalog, &Surface("the machine"), &a_config(), &a_job()).expect("a turn nobody stopped");
    assert_eq!(
        catalog.resolved.get(),
        0,
        "a turn that needs no lookup should not wait for one"
    );
    assert_eq!(opening.stable_prefix.len(), 2);
    assert_eq!(opening.stable_prefix[0].content(), Some("be careful"));
    assert_eq!(opening.stable_prefix[1].content(), Some("the machine"));
    assert!(matches!(
        opening.within_turn_suffix.as_slice(),
        [Message::ContextSnapshot { .. }]
    ));
    assert_eq!(opening.current_user_message.content(), Some("rename the file"));
}

#[test]
fn a_turn_carrying_an_image_finds_out_for_certain_what_the_model_takes() {
    let catalog = Catalog::new();
    let mut job = a_job();
    job.images.push(trogonai_harness_types::chat::ImageAttachment {
        id: 1,
        path: "shot.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    });
    let opening = open(&catalog, &Surface("the machine"), &a_config(), &job).expect("a turn nobody stopped");
    assert_eq!(catalog.resolved.get(), 1);
    assert!(matches!(
        opening.current_user_message,
        Message::User { ref images, .. } if images.len() == 1
    ));
}

#[test]
fn a_stopped_turn_is_not_laid_out_at_all() {
    let config = a_config();
    config.cancel.cancel();
    let catalog = Catalog::new();
    assert_eq!(
        open(&catalog, &Surface("the machine"), &config, &a_job()),
        Err(CancelledError)
    );
}

fn guidance_notes(opening: &TurnOpening) -> Vec<&str> {
    opening
        .within_turn_suffix
        .iter()
        .filter_map(|message| match message {
            Message::ContextNote { note } if note.kind == ContextNoteKind::RuntimeGuidance => Some(note.text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn turn_guidance_rides_beside_the_request_not_in_the_system_prefix() {
    let mut config = a_config();
    config.preamble.turn_guidance = "leave the tests alone".to_owned();
    let opening = open(&Catalog::new(), &Surface("the machine"), &config, &a_job()).expect("a turn nobody stopped");
    assert_eq!(guidance_notes(&opening), ["leave the tests alone"]);
    assert!(
        opening
            .stable_prefix
            .iter()
            .all(|message| message.content() != Some("leave the tests alone"))
    );
    assert_eq!(
        opening.current_user_message.content(),
        Some("rename the file"),
        "the person's own words are not rewritten"
    );
}

#[test]
fn a_policy_without_turn_guidance_attaches_no_note() {
    let opening = open(&Catalog::new(), &Surface("the machine"), &a_config(), &a_job()).expect("a turn nobody stopped");
    assert!(guidance_notes(&opening).is_empty());
}

#[test]
fn a_turn_already_carrying_the_guidance_is_not_given_a_second_copy() {
    let mut suffix = Vec::new();
    append_turn_guidance("leave the tests alone", &mut suffix);
    append_turn_guidance("leave the tests alone", &mut suffix);
    assert_eq!(suffix.len(), 1);
}

fn rename_catalog() -> String {
    let skill = trogonai_harness_skills::skill::Skill::new(
        trogonai_harness_skills::skill::SkillName::new("rename-helper").expect("test name is usable"),
        "Rename a file and update its imports.".to_owned(),
        std::path::PathBuf::from("/skills/rename-helper"),
        trogonai_harness_skills::SkillSource::WorkspaceShared,
    );
    trogonai_harness_skills::build_prompt_section(&[skill], &trogonai_harness_config::context_limits::Limits::default())
        .text
}

#[test]
fn a_request_matching_an_installed_skill_is_reminded_of_it() {
    let mut config = a_config();
    config.preamble.skills_section = rename_catalog();
    let opening = open(&Catalog::new(), &Surface("the machine"), &config, &a_job()).expect("a turn nobody stopped");
    let notes = guidance_notes(&opening);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("- rename-helper: Rename a file"), "{notes:?}");
}

#[test]
fn a_turn_that_names_its_skill_is_not_reminded_of_others() {
    let mut config = a_config();
    config.preamble.skills_section = rename_catalog();
    config.preamble.explicit_skills_section = "the rename-helper instructions".to_owned();
    let mut job = a_job();
    job.skill_bindings.push(crate::prompt_queue::SkillBinding::new(
        trogonai_harness_skills::skill::SkillName::new("rename-helper").expect("test name is usable"),
        "/skills/rename-helper",
    ));
    let opening = open(&Catalog::new(), &Surface("the machine"), &config, &job).expect("a turn nobody stopped");
    assert!(guidance_notes(&opening).is_empty());
}

#[test]
fn the_session_history_listing_is_sent_once_while_an_earlier_turn_still_shows_it() {
    let mut config = a_config();
    config.session_history_note = Some("2 earlier sessions in this project".to_owned());
    let first = open(&Catalog::new(), &Surface("the machine"), &config, &a_job()).expect("a turn nobody stopped");
    assert_eq!(guidance_notes(&first), ["2 earlier sessions in this project"]);

    let second =
        open(&Catalog::new(), &Surface("the machine"), &config, &after(&first)).expect("a turn nobody stopped");

    assert!(guidance_notes(&second).is_empty(), "the earlier turn already shows it");
    assert!(carries_guidance(
        &second.history_messages,
        "2 earlier sessions in this project"
    ));
}

#[test]
fn the_next_turn_replays_exactly_what_the_last_one_sent_so_its_cached_prefix_still_matches() {
    let mut config = a_config();
    config.session_history_note = Some("2 earlier sessions in this project".to_owned());
    config.preamble.turn_guidance = "check your work".to_owned();
    let first = open(&Catalog::new(), &Surface("the machine"), &config, &a_job()).expect("a turn nobody stopped");

    let second =
        open(&Catalog::new(), &Surface("the machine"), &config, &after(&first)).expect("a turn nobody stopped");

    let sent: Vec<&Message> = std::iter::once(&first.current_user_message)
        .chain(&first.within_turn_suffix)
        .collect();
    let replayed: Vec<&Message> = second.history_messages.iter().take(sent.len()).collect();
    assert_eq!(replayed, sent);
}

/// A job that follows `first`, answered with nothing but its opening notes.
fn after(first: &TurnOpening) -> QueuedPrompt {
    let mut answered = AssistantHistoryTurn::new(UserTurn::new("rename the file"), "Renamed.");
    answered.execution = crate::runtime_execution_memory::build_execution_memory(
        &trogonai_harness_host::memory::FixedClock::new(),
        &first.within_turn_suffix,
    )
    .expect("the opening notes persist");
    let mut later = a_job();
    later.history = vec![answered.into()];
    later
}
