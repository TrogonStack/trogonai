//! Unit tests for the FreeHand style.

use std::path::{Path, PathBuf};

use serde_json::json;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_gateway::{Capabilities, ChatUrl, GatewayMetadata, GatewayProvider, Reasoning, ReasoningEfforts};
use trogonai_harness_host::NoSecretStore;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_style::{
    ComposeInputs, FREEHAND_INSTRUCTION_FILES, InstructionPlacement, OutputShape, SessionFiles, compose,
    named_reasoning,
};
use trogonai_harness_types::{Credential, ModelId, ReasoningEffort};

use super::{freehand, system_prompt};

#[test]
fn the_headless_prompt_preserves_the_source_bytes_and_fills_both_transcript_paths() {
    let paths = SessionFiles::in_directory(Path::new("/profile/sessions/s-1"));
    let prompt = system_prompt(&paths);
    let transcript = paths.transcript().display().to_string();
    assert_eq!(prompt.matches(&transcript).count(), 2);
    assert!(prompt.ends_with('\n'));
    let template = prompt
        .replace(&transcript, "{transcript_path}")
        .replace("an input_image part", "{image_part}");
    // src/freehand/prompt.md at 67a968330f376e5b3791e2778caf27cd908c5781.
    assert_eq!(
        trogonai_harness_types::ContentHash::of(template.as_bytes()).to_string(),
        "aea7a9a804c2c1fa32fc42b90b36dd4cc49cc320afddf1f8ea624766e010802c"
    );
}

#[test]
fn the_opening_renders_supplied_facts_then_trimmed_instructions_and_the_task() {
    use trogonai_harness_host::memory::MemoryFileSystem;
    use trogonai_harness_style::{InstructionGrant, InstructionTrust, compose_opening};

    let work = Path::new("/work");
    let user = Path::new("/personal/AGENTS.md");
    let files = MemoryFileSystem::new()
        .with_file(user, "  User guidance  \r\n")
        .with_file("/work/AGENTS.md", "  Project guidance  \r\n");
    let mut discovery = super::freehand_instructions(work);
    discovery.trust = InstructionTrust::Trusted;
    discovery.user_file = Some(user);
    discovery.grant = InstructionGrant::of([work.to_owned(), user.to_owned()]);
    let mut opening = super::freehand_opening(work, &[]);
    opening.facts.date = Some("2026-01-02");
    opening.facts.os = Some("Linux 6.12");
    opening.facts.arch = Some("aarch64");
    opening.facts.shell = Some("bash");
    opening.facts.git_root = Some(work);
    let context = futures_executor::block_on(compose_opening(&files, &discovery, &opening)).unwrap();
    assert_eq!(
        context.apply_first_prompt("  Task\n"),
        "<context>\n<environment>\ncwd: /work\nos: Linux 6.12 (aarch64)\n\
         shell: bash (commands run in bash -lc)\ndate: 2026-01-02\ngit repository: /work\n</environment>\n\
         <user_instructions path=\"/personal/AGENTS.md\">\nUser guidance\n</user_instructions>\n\
         <project_instructions path=\"/work/AGENTS.md\">\nProject guidance\n</project_instructions>\n\
         </context>\n\nTask\n"
    );
    assert!(context.system_prompt().is_none());
}

#[test]
fn truncation_counts_characters_after_newline_conversion_and_skills_are_compact() {
    use trogonai_harness_host::memory::MemoryFileSystem;
    use trogonai_harness_style::compose_opening;

    let work = Path::new("/work");
    let files = MemoryFileSystem::new()
        .with_file("/work/AGENTS.md", "é\r\n短more")
        .with_file(
            "/work/.agents/skills/build/SKILL.md",
            "---\nname: make\ndescription: Build  the   product\n---\n",
        );
    let discovery = super::freehand_instructions(work);
    let skills = super::freehand_skill_roots(work);
    let mut opening = super::freehand_opening(work, &skills);
    opening.max_instruction_chars = Some(3);
    let context = futures_executor::block_on(compose_opening(&files, &discovery, &opening)).unwrap();
    let prefix = context.first_user_prefix();
    assert!(prefix.contains("é\n短\n…[truncated; full file: /work/AGENTS.md]\n</project_instructions>\n<skills>"));
    assert!(
        prefix.ends_with("- make: Build the product (/work/.agents/skills/build/SKILL.md)\n</skills>\n</context>\n\n")
    );
}

#[test]
fn the_definition_holds_the_prompt_and_nothing_else() {
    let paths = SessionFiles::in_directory(Path::new("/profile/sessions/s-1"));

    assert!(freehand().turn_policy.responses.developer_status);
    let policy = (freehand().definition)(&paths).policy();

    assert_eq!(policy.shared().system_prompt(), system_prompt(&paths));
    assert_eq!(policy.shared().turn_guidance(), "");
    assert_eq!(policy.shared().finish_review(), None);
}

#[test]
fn freehand_offers_bash_alone_shaped_to_forty_thousand_characters() {
    let style = freehand();

    let tools = (style.tools)(style.output);

    let names: Vec<String> = tools.iter().map(|tool| tool.spec().name.to_string()).collect();
    assert_eq!(names, ["bash"]);
    assert_eq!(style.output, OutputShape::freehand());
    assert_eq!(
        tools[0].spec().input_schema["required"],
        json!(["command", "description"])
    );
    assert!(tools[0].spec().input_schema["properties"].get("timeout_s").is_some());
    assert!(tools[0].spec().input_schema["properties"].get("timeout").is_none());
}

#[test]
fn freehand_falls_back_to_compaction_near_a_known_window_says_nothing_and_asks_nothing() {
    let style = freehand();

    assert_eq!(
        style.history,
        HistoryStrategy::Fallback {
            reserve: 16_384,
            keep_recent: 20_000,
        }
    );
    assert_eq!(style.pacing, StepPacing::Silent);
    assert_eq!(style.permission, PermissionMode::Yolo);
    assert_eq!(style.steps, MaxAgentSteps::from_count(1_000));
    assert_eq!(style.effort, named_reasoning("high"));
    assert!(!style.notes_review);
    assert!(style.call_hook.is_some(), "the transcript file runs around every call");
    assert!(!style.title_call, "no side call names the session");
    assert_eq!(style.instruction_files, FREEHAND_INSTRUCTION_FILES);
    assert_eq!(style.instruction_placement, InstructionPlacement::BeforeFirstPrompt);
}

fn inputs() -> ComposeInputs<OfflineTransport> {
    ComposeInputs {
        default_model: ModelId::new("offline/model").expect("fixed model"),
        retry_count: 0,
        chat_url: ChatUrl::default(),
        models_path: "/models",
        gateway: GatewayProvider::new(
            OfflineTransport,
            Credential::new("offline-placeholder").expect("synthetic placeholder"),
        ),
        secrets: Box::new(NoSecretStore),
        workspace: PathBuf::from("/work"),
    }
}

fn composed() -> LaunchConfig<OfflineTransport> {
    compose(&freehand(), inputs()).expect("FreeHand composes")
}

fn named_effort(name: &str) -> ReasoningEffort {
    name.parse().expect("an effort name")
}

fn offering(efforts: &[&str]) -> Capabilities {
    Capabilities::resolve(
        "offline/model",
        Some(&GatewayMetadata {
            reasoning: Reasoning::declared(true, ReasoningEfforts::new(efforts.iter().copied().map(named_effort))),
            ..GatewayMetadata::default()
        }),
    )
}

fn request_reasoning(cfg: &LaunchConfig<OfflineTransport>, capabilities: &Capabilities) -> Option<String> {
    let effort = cfg.effort_override.clone().unwrap_or_default();
    capabilities
        .provider_options(&effort, false)
        .reasoning
        .as_ref()
        .map(|name| name.as_str().to_owned())
}

#[test]
fn a_freehand_launch_asks_for_high_reasoning_and_a_thousand_headless_steps() {
    let cfg = composed();
    let settings = cfg.run_settings.settings().expect("the settings parse");

    assert_eq!(cfg.effort_override, Some(named_reasoning("high")));
    assert_eq!(cfg.default_agent_step_limit, MaxAgentSteps::from_count(1_000));
    assert_eq!(settings.max_agent_steps, Some(MaxAgentSteps::from_count(1_000)));
    assert_eq!(settings.effort, None, "effort stays a dedicated launch override");
}

#[test]
fn a_freehand_request_sends_high_only_when_the_model_offers_it() {
    let cfg = composed();

    assert_eq!(
        request_reasoning(&cfg, &offering(&["low", "medium", "high"])).as_deref(),
        Some("high")
    );
    assert_eq!(request_reasoning(&cfg, &Capabilities::for_model("offline/model")), None);
    assert_eq!(request_reasoning(&cfg, &offering(&["low", "medium"])), None);
}

#[test]
fn an_explicit_freehand_effort_override_replaces_high() {
    let mut cfg = composed();
    cfg.effort_override = Some(named_reasoning("low"));

    assert_eq!(
        request_reasoning(&cfg, &offering(&["low", "high"])).as_deref(),
        Some("low")
    );
}

#[test]
fn stock_wording_uses_the_freehand_account_fallback_and_description_guidance() {
    let style = freehand();
    let tools = (style.tools)(style.output);
    let spec = tools[0].spec();
    assert!(spec.description.contains("as the current user in the workdir"));
    assert_eq!(
        spec.input_schema["properties"]["timeout_s"]["description"],
        "seconds before the command is killed"
    );
    assert!(
        spec.input_schema["properties"]["description"]["description"]
            .as_str()
            .unwrap()
            .contains("active voice")
    );
}

#[test]
fn account_label_uses_host_precedence_and_rejects_instruction_text() {
    use trogonai_harness_host::MapEnvironment;

    let env = MapEnvironment::new().with("USER", "dev-1").with("LOGNAME", "");
    assert_eq!(super::account_label(&env).as_deref(), Some("dev-1"));
    assert_eq!(
        super::account_label(&env.clone().with("LOGNAME", "a.b_c")).as_deref(),
        Some("a.b_c")
    );
    for invalid in ["new\nmessage", "extra text", &"x".repeat(65)] {
        assert_eq!(super::account_label(&env.clone().with("LOGNAME", invalid)), None);
    }
    assert_eq!(super::account_label(&MapEnvironment::new()), None);
}

#[test]
fn the_shell_label_contains_only_the_name_and_never_instructions() {
    assert_eq!(super::shell_name("/bin/zsh"), "zsh");
    for invalid in ["", "/bin/sh\nextra", "/bin/do this", &"a".repeat(65)] {
        assert_eq!(super::shell_name(invalid), "sh");
    }
}

#[test]
fn the_repository_marker_stays_in_the_workspace() {
    use futures_executor::block_on;
    use trogonai_harness_host::memory::MemoryFileSystem;

    let files = MemoryFileSystem::new()
        .with_directory("/work/.git")
        .with_file("/linked/.git", "gitdir: /work/.git/worktrees/linked\n")
        .with_link("/unrelated/.git", "/work/.git");
    for path in ["/work", "/linked"] {
        assert!(block_on(super::workspace_is_repository(&files, Path::new(path))));
    }
    for path in ["/work/subdirectory", "/unrelated"] {
        assert!(!block_on(super::workspace_is_repository(&files, Path::new(path))));
    }
}

#[test]
fn summary_wording_matches_the_pinned_source() {
    let prompt = super::freehand().turn_policy.responses_summary.unwrap().prompt.unwrap();
    let active = super::freehand()
        .turn_policy
        .responses_summary
        .unwrap()
        .active_prompt
        .unwrap();
    assert_eq!(active.system, prompt.system);
    let digest = |value: &str| trogonai_harness_types::ContentHash::of(value.as_bytes()).to_string();
    assert!(prompt.split.is_none());
    let split = active.split.unwrap();
    assert_eq!(
        split.transcript,
        trogonai_harness_agent::runtime_config::SummaryTranscript::JsonArguments
    );
    assert_eq!(
        digest(&format!("{}text{}", split.prefix, split.suffix)),
        "56a45035abe72ca1099c84fdec0ee7f2c9b8763b640bb3db40eff035ef3863a3"
    );
    assert_eq!(
        digest(active.task),
        "3c960fdf75a9159db658059f6e8a277a4af15e359c23f6a78e7f8c32fd28237b"
    );
    assert_eq!(
        digest(prompt.system),
        "c37b545b3a3af957cccc694ee5195b5f3b8e9fbeaabe2ef1edc42ca9a975c5dc"
    );
    assert_eq!(
        digest(prompt.task),
        "35e31a845c4384f3f27548fb1302a60088ca2d36dab0e7b1127baff303331be6"
    );
}

#[test]
fn personal_skill_directories_must_resolve_inside_the_grant_and_outside_untrusted_projects() {
    use trogonai_harness_host::memory::MemoryFileSystem;
    use trogonai_harness_style::{InstructionGrant, InstructionOrigin, InstructionTrust, SkillRoot, compose_opening};

    let workspace = Path::new("/project");
    let link = Path::new("/personal/skills");
    let roots = [SkillRoot {
        directory: link.to_owned(),
        origin: InstructionOrigin::User,
    }];
    let mut discovery = super::freehand_instructions(workspace);
    discovery.trust = InstructionTrust::Untrusted;
    discovery.grant = InstructionGrant::of([workspace.to_owned(), link.to_owned()]);
    let opening = super::freehand_opening(workspace, &roots);
    for target in ["/outside", "/project"] {
        let files = MemoryFileSystem::new()
            .with_file(Path::new(target).join("review/SKILL.md"), "---\nname: review\n---\n")
            .with_link(link, target);
        let context = futures_executor::block_on(compose_opening(&files, &discovery, &opening))
            .expect("a skill root outside the allowed scope is skipped before listing its entries");
        assert!(!context.first_user_prefix().contains("<skills>"));
    }
}
