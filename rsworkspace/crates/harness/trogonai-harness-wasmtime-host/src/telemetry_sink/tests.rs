//! Unit tests.

use super::*;
use trogonai_harness_types::skill_use::SkillUse;

fn span(span_id: u64, parent: Option<u64>) -> types::SpanPosition {
    types::SpanPosition {
        context: types::SpanContext {
            trace_id_high: 0x0102_0304_0506_0708,
            trace_id_low: 0x090a_0b0c_0d0e_0f10,
            span_id,
            trace_flags: 1,
        },
        parent,
    }
}

fn scope() -> types::Scope {
    types::Scope {
        session: Some("session-1".into()),
        turn: Some(3),
        step: Some(1),
        subagent: None,
    }
}

fn tool_call(tool: &str) -> types::TelemetryRecord {
    skill_call(tool, None)
}

fn skill_use(name: &str, resource: Option<&str>) -> types::SkillUse {
    types::SkillUse {
        name: name.into(),
        resource: resource.map(str::to_owned),
    }
}

fn skill_call(tool: &str, skill: Option<types::SkillUse>) -> types::TelemetryRecord {
    types::TelemetryRecord::ToolCall(types::ToolCall {
        span: span(7, Some(5)),
        scope: scope(),
        started_at: 1_700_000_000_000_000_000,
        duration_nanos: 2_000_000,
        tool: tool.into(),
        call_id: "call-1".into(),
        kind: types::ToolKind::Mcp,
        outcome: types::ToolOutcome::ToolFailed,
        skill,
    })
}

#[test]
fn a_skill_the_component_names_is_kept_only_when_a_skill_could_have_that_name() {
    let loaded = |skill: &str| match record_in(skill_call("skill", Some(skill_use(skill, None)))) {
        Some(TelemetryRecord::ToolCall(call)) => call.skill,
        _ => panic!("a tool call record"),
    };

    assert_eq!(loaded("code-review"), Some(SkillUse::loaded("code-review")));
    // A path names the machine it is on; the call is still reported, without it.
    assert_eq!(loaded("/home/dev/.trogonai-agent/skills/code-review"), None);
    assert_eq!(loaded(&"x".repeat(10_000)), None);
}

#[test]
fn a_skill_resource_the_component_names_is_kept_only_when_it_is_inside_the_skill() {
    let read = |resource: &str| match record_in(skill_call("skill", Some(skill_use("code-review", Some(resource))))) {
        Some(TelemetryRecord::ToolCall(call)) => call.skill,
        _ => panic!("a tool call record"),
    };

    assert_eq!(
        read("references/review_policy.md"),
        Some(SkillUse::reading("code-review", "references/review_policy.md"))
    );
    assert_eq!(
        read("references\\review_policy.md"),
        Some(SkillUse::reading("code-review", "references/review_policy.md")),
        "one separator throughout, whichever the skill was written with"
    );
    // A host path, or one that climbs out of the skill, drops the whole report:
    // the read reported under the skill's name alone would read as a load.
    assert_eq!(read("/home/dev/.ssh/id_ed25519"), None);
    assert_eq!(read("C:\\Users\\dev\\.ssh\\id_ed25519"), None);
    assert_eq!(read("../other-skill/SKILL.md"), None);
    assert_eq!(read("/"), None);
    assert_eq!(
        read(""),
        Some(SkillUse::loaded("code-review")),
        "an empty resource reads the skill's own file"
    );
}

#[test]
fn a_request_from_the_component_keeps_its_place_and_only_a_short_failure_name() {
    let record = types::TelemetryRecord::NetworkCall(types::NetworkCall {
        span: span(9, Some(7)),
        scope: scope(),
        started_at: 1_700_000_000_000_000_000,
        duration_nanos: 40_000_000,
        kind: types::NetworkCallKind::WebSearch,
        status: Some(502),
        failure: Some(format!("Upstream {}", "x".repeat(10_000))),
    });

    let Some(TelemetryRecord::NetworkCall(call)) = record_in(record) else {
        panic!("a network call record");
    };

    assert_eq!(
        call.span.parent.map(|parent| parent.to_string()),
        Some(format!("{:016x}", 7))
    );
    assert_eq!(call.kind, NetworkCallKind::WebSearch);
    assert_eq!(call.status, Some(502));
    assert_eq!(call.failure.as_deref(), Some("Upstream"));
}

#[test]
fn a_tool_call_from_the_component_keeps_its_place_in_the_trace() {
    let Some(TelemetryRecord::ToolCall(call)) = record_in(tool_call("read")) else {
        panic!("a tool call record");
    };

    assert_eq!(
        call.span.context.traceparent(),
        "00-0102030405060708090a0b0c0d0e0f10-0000000000000007-01"
    );
    assert_eq!(call.span.parent.map(SpanId::to_bytes), Some(5u64.to_be_bytes()));
    assert_eq!(call.scope.session.as_ref().map(SessionId::as_str), Some("session-1"));
    assert_eq!(call.scope.turn.map(NonZeroU64::get), Some(3));
    assert_eq!(call.tool.as_str(), "read");
    assert_eq!(call.duration, Duration::from_millis(2));
    assert_eq!(call.outcome, ToolOutcome::ToolFailed);
    assert_eq!(
        call.started_at.duration_since(UNIX_EPOCH).unwrap(),
        Duration::from_secs(1_700_000_000)
    );
}

#[test]
fn a_record_with_an_id_the_harness_never_mints_is_dropped() {
    assert!(record_in(tool_call("")).is_none());

    let types::TelemetryRecord::ToolCall(mut zero_span) = tool_call("read") else {
        unreachable!()
    };
    zero_span.span.context.span_id = 0;
    assert!(record_in(types::TelemetryRecord::ToolCall(zero_span)).is_none());

    let types::TelemetryRecord::ToolCall(mut zero_parent) = tool_call("read") else {
        unreachable!()
    };
    zero_parent.span.parent = Some(0);
    assert!(record_in(types::TelemetryRecord::ToolCall(zero_parent)).is_none());
}

#[test]
fn a_model_call_from_the_component_keeps_what_the_provider_reported() {
    let record = record_in(types::TelemetryRecord::ModelCall(types::ModelCall {
        span: span(9, Some(5)),
        scope: scope(),
        started_at: 1_000,
        duration_nanos: 5_000,
        first_output_at: Some(2_000),
        purpose: types::ModelPurpose::Compaction,
        attempt: 2,
        provider: Some("openai".into()),
        requested_model: "gpt".into(),
        response_model: None,
        response_id: Some("resp-1".into()),
        usage: Some(types::TokenUsage {
            input: Some(10),
            output: Some(4),
            cache_read: None,
            cache_write: None,
            reasoning: None,
            charged_micros: Some(12),
        }),
        finish_reason: Some("stop".into()),
        failure: Some(types::ModelCallFailure::RateLimited),
    }));
    let Some(TelemetryRecord::ModelCall(call)) = record else {
        panic!("a model call record");
    };

    assert_eq!(call.purpose, ModelPurpose::Compaction);
    assert_eq!(call.attempt, 2);
    assert_eq!(call.failure, Some(ModelCallFailure::RateLimited));
    let usage = call.usage.expect("usage");
    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.cache_read_tokens, None);
    assert_eq!(usage.charged_micros, Some(12));
    assert_eq!(call.first_output_at, Some(unix(2_000)));
}

fn context_rule(path: &str) -> types::TelemetryRecord {
    types::TelemetryRecord::ContextRule(types::ContextRule {
        within: span(3, None).context,
        scope: scope(),
        at: 1_700_000_000_000_000_000,
        path: path.into(),
        rule_scope: Some(types::ContextRuleScope::Subtree),
        load_reason: types::ContextRuleLoadReason::ToolTarget,
        action: types::ContextRuleAction::Truncated(types::ContextRuleTruncated {
            bytes: 20,
            observed_bytes: 36,
            revision: "ab".repeat(32),
        }),
    })
}

#[test]
fn an_instruction_file_from_the_component_keeps_its_relative_path_and_its_cut() {
    let Some(TelemetryRecord::ContextRule(rule)) = record_in(context_rule("crates/AGENTS.md")) else {
        panic!("an instruction file record");
    };

    assert_eq!(rule.path, "crates/AGENTS.md");
    assert_eq!(
        rule.action,
        trogonai_harness_telemetry::ContextRuleAction::Truncated {
            bytes: 20,
            observed_bytes: 36,
            revision: "ab".repeat(32),
        }
    );
}

#[test]
fn an_instruction_file_named_by_an_absolute_path_never_leaves_the_host() {
    for path in [
        "/home/dev/repo/AGENTS.md",
        "\\\\server\\AGENTS.md",
        "C:\\repo\\AGENTS.md",
    ] {
        assert!(record_in(context_rule(path)).is_none(), "{path}");
    }
}
