//! Unit tests for the `ask::skill_call` module.

use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;

use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_skills::SkillSource;
use trogonai_harness_skills::skill::{Skill, SkillName};
use trogonai_harness_types::{ToolCallId, ToolName};

use crate::ask::run::{AskContext, ProcessQueuedPromptError, ProcessQueuedPromptFn};
use crate::ask::test_fixtures::{TestAskConfigDeps, test_prompt_run_deps_with_process};

use super::*;

fn a_skill(name: &str, path: &str) -> Skill {
    Skill::new(
        SkillName::new(name).expect("valid skill name"),
        "does things".to_owned(),
        PathBuf::from(path),
        SkillSource::GlobalTrogonai,
    )
}

fn a_call(arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("valid call id"),
        ToolName::new("skill").expect("valid tool name"),
        arguments_json.to_owned(),
    )
}

fn with_ask_context<Body, Out>(body: Body) -> Out
where
    Body: FnOnce(&mut AskContext<'_, OfflineTransport>) -> Out,
{
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async { Ok(()) })
                as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let deps = test_prompt_run_deps_with_process(process);
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));
    body(&mut ctx)
}

#[test]
fn a_skill_call_without_a_retained_catalog_is_refused_in_place() {
    with_ask_context(|ctx| {
        let preparation = ctx
            .prepare_skill_call(&a_call(r#"{"location":"/skills/demo/SKILL.md"}"#))
            .expect("preparation runs");

        let CallPreparation::Failure(failure) = preparation else {
            panic!("expected a failure preparation");
        };
        assert!(
            failure
                .model_output
                .contains("skill preparation requires a retained catalog")
        );
    });
}

#[test]
fn a_non_skill_call_is_unsupported() {
    with_ask_context(|ctx| {
        let call = ToolCall::local(
            ToolCallId::new("q-call").expect("valid call id"),
            ToolName::new("read_file").expect("valid tool name"),
            "{}".to_owned(),
        );

        let error = ctx
            .prepare_skill_call(&call)
            .expect_err("only skill calls are prepared here");
        assert!(matches!(error, ToolError::Unsupported(_)));
    });
}

#[test]
fn a_retained_catalog_selects_a_skill_by_location() {
    with_ask_context(|ctx| {
        ctx.retained_startup_skills = Some(RetainedStartupSkills::from_loaded(
            vec![a_skill("demo", "/skills/demo/SKILL.md")],
            Vec::new(),
            &Limits::default(),
            None,
        ));

        let preparation = ctx
            .prepare_skill_call(&a_call(r#"{"location":"/skills/demo/SKILL.md"}"#))
            .expect("preparation runs");

        assert!(matches!(preparation, CallPreparation::Selected(_)));
    });
}
