use trogonai_harness_config::context_limits::{Limits, Name};
use trogonai_harness_skills::{SkillName, SkillSource};
use trogonai_harness_tooling::capability_retrieval::{DEFAULT_LIMIT, RelevancePolicy, Request};
use trogonai_harness_tooling::lexical_relevance::PreparedQuery;
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::model_output::prepare_with_truncation;

use super::*;

fn skill(name: &str, description: &str, path: &str) -> Skill {
    Skill::new(
        SkillName::new(name).expect("name"),
        description.to_owned(),
        path.into(),
        SkillSource::WorkspaceTrogonai,
    )
}

fn description_limit() -> usize {
    Limits::default().get(Name::SkillDescriptionBytes).effective_bytes()
}

#[test]
fn skill_search_ranks_metadata_and_returns_stable_json() {
    let skills = [
        skill("general", "Review ordinary text", "/skills/general/SKILL.md"),
        skill(
            "trogonai-review",
            "Review trogonai runtime changes",
            "/skills/trogonai-review/SKILL.md",
        ),
    ];
    let prepared = PreparedQuery::prepare("review trogonai runtime public").expect("query");
    let request = Request {
        query: &prepared,
        kind: trogonai_harness_tooling::capability_retrieval::Kind::Skill,
        server: None,
        limit: DEFAULT_LIMIT,
        cursor: None,
        relevance_policy: RelevancePolicy::Intent,
    };
    let output = render_projected_search(&request, &skills, description_limit(), 4096).expect("search renders");
    assert!(output.contains("\"name\":\"trogonai-review\""));
    assert!(output.contains("\"count\":1"));
    let tool = ToolName::new(TOOL).expect("name");
    let again = prepare_with_truncation(&tool, &output, OutputLimit { max_bytes: 4096 });
    assert_eq!(output, again.as_str());
}

#[test]
fn skill_search_preserves_projected_identities_and_verbatim_descriptions() {
    let skills = [
        skill(
            "unsafe-location",
            "Review files",
            "/skills/TOKEN=path-secret-value/SKILL.md",
        ),
        skill("safe", "API_KEY=description-secret-value", "/skills/safe/SKILL.md"),
    ];
    let prepared = PreparedQuery::prepare("").expect("query");
    let request = Request {
        query: &prepared,
        kind: trogonai_harness_tooling::capability_retrieval::Kind::Skill,
        server: None,
        limit: DEFAULT_LIMIT,
        cursor: None,
        relevance_policy: RelevancePolicy::Intent,
    };
    let output = render_projected_search(&request, &skills, description_limit(), 4096).expect("search renders");
    assert!(output.contains("unsafe-location"));
    assert!(output.contains("\"name\":\"safe\""));
    assert!(output.contains("API_KEY=description-secret-value"));
    assert!(output.contains("\"count\":2"));
    assert!(output.contains("\"more_available\":false"));
}

#[test]
fn skill_search_caps_ranked_entries_when_the_budget_is_tight() {
    let skills = [
        skill("one", &"x".repeat(700), "/skills/one/SKILL.md"),
        skill("two", "two", "/skills/two/SKILL.md"),
        skill("three", "three", "/skills/three/SKILL.md"),
        skill("four", "four", "/skills/four/SKILL.md"),
        skill("five", "five", "/skills/five/SKILL.md"),
        skill("six", "six", "/skills/six/SKILL.md"),
        skill("seven", "seven", "/skills/seven/SKILL.md"),
        skill("eight", "eight", "/skills/eight/SKILL.md"),
        skill("nine", "nine", "/skills/nine/SKILL.md"),
    ];
    let prepared = PreparedQuery::prepare("").expect("query");
    let request = Request {
        query: &prepared,
        kind: trogonai_harness_tooling::capability_retrieval::Kind::Skill,
        server: None,
        limit: DEFAULT_LIMIT,
        cursor: None,
        relevance_policy: RelevancePolicy::Intent,
    };
    let output = render_projected_search(&request, &skills, description_limit(), 1024).expect("search renders");
    let parsed: Value = serde_json::from_str(&output).expect("json");
    let entries = parsed["skills"].as_array().expect("skills");
    assert!(entries.len() < DEFAULT_LIMIT);
    assert!(!entries.is_empty());
    assert!(parsed["more_available"].as_bool().unwrap());
    assert_eq!(parsed["count"].as_i64().unwrap() as usize, entries.len());
}
