//! Drives the real `trogonai-agent ask` binary against the scripted provider and
//! reads the first model request: a run with no MCP server configured is told
//! nothing about MCP and offered none of its tools, while a run with one keeps
//! search only when a tool was left out of the first request, and a run with
//! skills the catalog had to leave out keeps `capability_search`.
#![allow(clippy::expect_used)]

use std::process::{Command, Output};

use serde_json::{Value, json};

use terminal_acceptance_tests::private_modes;

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use terminal_acceptance_tests::{Profile, Provider, Reply};

const MCP_ONLY_TOOLS: [&str; 3] = ["mcp_select_tool", "capability_search", "mcp_run_script"];

/// `global` goes before `ask`, where global flags such as `--context-limit` belong.
fn ask(profile: &Profile, global: &[&str]) -> Output {
    Command::new(agent_binary::path())
        .args(global)
        .args(["ask", "--no-save", "--", "Answer the fixture request."])
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin")
        .env("SHELL", "/bin/sh")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace())
        .output()
        .expect("the actual trogonai binary runs")
}

/// The first request that carries a tool list, after `prepare` set the profile up.
fn first_request(label: &str, global: &[&str], prepare: impl FnOnce(&Profile)) -> Value {
    let provider = Provider::with_titles_apart(vec![Reply::Text("done")]);
    let profile = Profile::new(label, Some(provider.url()), false);
    prepare(&profile);
    let output = ask(&profile, global);
    assert!(
        output.status.success(),
        "ask failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    provider
        .requests()
        .into_iter()
        .find(|request| request.get("tools").is_some())
        .expect("a model turn request carries a tool list")
}

fn declared_tools(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .expect("tools is a list")
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

fn mentions_the_mcp_catalog(request: &Value) -> bool {
    request["messages"]
        .as_array()
        .expect("messages is a list")
        .iter()
        .filter(|message| message["role"] == "system")
        .any(|message| message["content"].to_string().contains("<mcp_servers>"))
}

fn configure_a_server(profile: &Profile) {
    let fixture = fixture::path("mcp_large_text_server.py");
    private_modes::write_private(
        profile.home().join(".trogonai-agent/mcp.json"),
        json!({"mcp":{"bulk":{
            "command":"/usr/bin/python3", "args":["-I","-S",fixture], "required":true
        }}})
        .to_string(),
    )
    .expect("mcp.json is writable");
}

fn install_skills(profile: &Profile, names: &[&str]) {
    profile.enable_project_context();
    for name in names {
        let skill = profile.workspace().join(".agents/skills").join(name);
        std::fs::create_dir_all(&skill).expect("skill directory");
        std::fs::write(
            skill.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: A fixture skill named {name}.\n---\nBody.\n"),
        )
        .expect("skill is writable");
    }
}

#[test]
fn a_run_with_no_mcp_server_mentions_no_mcp_and_offers_no_mcp_tools() {
    let request = first_request("mcp-absent", &[], |_| {});
    let tools = declared_tools(&request);

    assert!(
        !mentions_the_mcp_catalog(&request),
        "no server catalog without a server"
    );
    for name in MCP_ONLY_TOOLS {
        assert!(
            !tools.iter().any(|tool| tool == name),
            "{name} is offered with no server: {tools:?}"
        );
    }
    assert!(tools.iter().any(|tool| tool == "read_file"), "{tools:?}");
}

#[test]
fn a_server_whose_tools_all_fit_up_front_needs_no_search() {
    let request = first_request("mcp-present", &[], configure_a_server);
    let tools = declared_tools(&request);

    assert!(mentions_the_mcp_catalog(&request));
    assert!(tools.iter().any(|tool| tool == "mcp_bulk_large"), "{tools:?}");
    for name in ["mcp_select_tool", "capability_search"] {
        assert!(
            !tools.iter().any(|tool| tool == name),
            "{name} is offered with nothing left to find: {tools:?}"
        );
    }
}

#[test]
fn a_server_left_out_of_the_upfront_budget_keeps_search() {
    let request = first_request(
        "mcp-present-deferred",
        &["--context-limit", "mcp_upfront_schema_bytes=0"],
        configure_a_server,
    );
    let tools = declared_tools(&request);

    assert!(mentions_the_mcp_catalog(&request));
    for name in ["mcp_select_tool", "capability_search"] {
        assert!(
            tools.iter().any(|tool| tool == name),
            "{name} is missing with a server's tools deferred: {tools:?}"
        );
    }
}

#[test]
fn a_skill_catalog_cut_for_size_keeps_capability_search() {
    let request = first_request(
        "mcp-absent-skills-cut",
        &["--context-limit", "skill_catalog_bytes=1"],
        |profile| install_skills(profile, &["alpha-skill", "beta-skill"]),
    );
    let tools = declared_tools(&request);

    assert!(
        tools.iter().any(|tool| tool == "capability_search"),
        "skills left out of the prompt are only reachable by search: {tools:?}"
    );
    assert!(!tools.iter().any(|tool| tool == "mcp_select_tool"));
    assert!(!mentions_the_mcp_catalog(&request));
}
