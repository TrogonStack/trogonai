use super::Options;
use clap::Parser;

fn base() -> [&'static str; 21] {
    [
        "trogon-team-rpc",
        "--tenant",
        "demo",
        "--project",
        "shop",
        "--agent-stream",
        "AGENTS",
        "--agent-prefix",
        "test.registry",
        "--agent-minimum-replicas",
        "1",
        "--max-bytes",
        "1048576",
        "--listen",
        "127.0.0.1:0",
        "--issuer",
        "https://issuer.example",
        "--audience",
        "console",
        "--origin",
        "https://console.example",
    ]
}

fn parse<'a>(args: impl IntoIterator<Item = &'a str>) -> Result<Options, clap::Error> {
    Options::try_parse_from(base().into_iter().chain(args))
}

fn artifacts() -> [&'static str; 6] {
    [
        "--agent-configuration-stream",
        "AGENT_CONFIGS",
        "--agent-configuration-prefix",
        "test.configurations",
        "--agent-configuration-minimum-replicas",
        "1",
    ]
}

#[test]
fn managed_work_requires_an_explicit_agent_configuration_store() -> Result<(), clap::Error> {
    let work = ["--managed-peers", "--managed-work"];
    assert!(parse(work).is_err());
    let flags = artifacts();
    for (index, pair) in flags.as_chunks::<2>().0.iter().enumerate() {
        let rest = flags
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != index)
            .flat_map(|(_, pair)| pair.iter().copied());
        assert!(parse(work.into_iter().chain(rest)).is_err());
        assert!(parse(["--managed-peers"].into_iter().chain(pair.iter().copied())).is_err());
    }
    let options = parse(work.into_iter().chain(flags))?;
    assert_eq!(options.agent_configuration_stream.as_deref(), Some("AGENT_CONFIGS"));
    assert_eq!(
        options.agent_configuration_prefix.as_deref(),
        Some("test.configurations")
    );
    assert_eq!(options.agent_configuration_minimum_replicas, Some(1));
    Ok(())
}

#[test]
fn managed_peers_without_work_omits_agent_configuration() -> Result<(), clap::Error> {
    assert!(parse(["--managed-peers"].into_iter().chain(artifacts())).is_err());
    let options = parse(["--managed-peers"])?;
    assert!(!options.managed_work);
    assert!(options.agent_configuration_stream.is_none());
    assert!(options.agent_configuration_prefix.is_none());
    assert!(options.agent_configuration_minimum_replicas.is_none());
    Ok(())
}

#[test]
fn require_role_policy_is_opt_in_and_requires_managed_work() -> Result<(), clap::Error> {
    assert!(parse(["--managed-peers", "--require-role-policy"]).is_err());
    let default = parse(
        ["--managed-peers"]
            .into_iter()
            .chain(artifacts())
            .chain(["--managed-work"]),
    )?;
    assert!(!default.require_role_policy);
    let enabled = parse(
        ["--managed-peers"]
            .into_iter()
            .chain(artifacts())
            .chain(["--managed-work", "--require-role-policy"]),
    )?;
    assert!(enabled.require_role_policy);
    Ok(())
}

#[test]
fn manage_team_membership_is_opt_in_without_managed_peers() -> Result<(), clap::Error> {
    let default = parse([])?;
    assert!(!default.manage_team_membership);
    let enabled = parse(["--manage-team-membership"])?;
    assert!(enabled.manage_team_membership);
    assert!(!enabled.managed_peers);
    Ok(())
}

#[test]
fn tracing_is_explicit_and_requires_a_managed_host() -> Result<(), clap::Error> {
    assert!(parse(["--trace-handoffs"]).is_err());
    assert!(!parse(["--managed-peers"])?.trace_handoffs);
    assert!(parse(["--managed-peers", "--trace-handoffs"])?.trace_handoffs);
    Ok(())
}

#[test]
fn session_tool_permissions_require_runtime_inventory_and_stay_opt_in() -> Result<(), clap::Error> {
    assert!(parse(["--session-tool-permissions"]).is_err());
    assert!(parse(["--managed-peers", "--session-tool-permissions"]).is_err());
    assert!(!parse(["--managed-peers"])?.session_tool_permissions);
    assert!(!parse(["--managed-peers", "--session-input"])?.session_tool_permissions);
    assert!(!parse(["--managed-peers", "--require-runtime-inventory"])?.session_tool_permissions);
    let enabled = parse([
        "--managed-peers",
        "--require-runtime-inventory",
        "--session-tool-permissions",
    ])?;
    assert!(enabled.session_tool_permissions);
    assert!(enabled.require_runtime_inventory);
    assert!(enabled.managed_peers);
    assert!(!enabled.session_input);
    Ok(())
}
