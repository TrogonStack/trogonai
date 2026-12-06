use super::*;

#[test]
fn write_session_assembly_body_renders_bounded_facts() {
    let tool_names = ["read_file", "edit_file", "run_command"];
    let mcp_servers = [
        SessionAssemblyMcpServer {
            name: "linear".to_owned(),
            connection: "ready".to_owned(),
            tools: Some(12),
        },
        SessionAssemblyMcpServer {
            name: "slack".to_owned(),
            connection: "connecting".to_owned(),
            tools: None,
        },
    ];
    assert_eq!(
        write_session_assembly_body(SessionAssemblyFacts {
            provider: "gateway",
            model: "kimi-k3",
            effort: "high",
            system_prompt_bytes: Some(12345),
            tool_names: &tool_names,
            skill_count: Some(7),
            mcp_servers: &mcp_servers,
        }),
        "provider: gateway · model: kimi-k3 · effort: high\n\
             system prompt: ready · 12345 bytes\n\
             tools: 3 advertised(read_file, edit_file, run_command)\n\
             skills: 7 in catalog\n\
             mcp: 2 servers: linear (ready, 12 tools), slack (connecting)"
    );
}

#[test]
fn write_session_assembly_body_names_skills_still_discovering() {
    let body = write_session_assembly_body(SessionAssemblyFacts {
        provider: "gateway",
        model: "kimi-k3",
        effort: "high",
        system_prompt_bytes: None,
        tool_names: &[],
        skill_count: None,
        mcp_servers: &[],
    });
    assert!(body.contains("skills: discovering\n"), "body was: {body}");
}
