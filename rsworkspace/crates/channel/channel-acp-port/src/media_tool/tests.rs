use super::MediaTool;
use agent_client_protocol::v1::schema::McpServer;
use trogon_channel::ChannelAccount;

/// The session is handed the server by name, with the store and the bot
/// account it may open files for, and where its settings are: a path, and no
/// NATS settings of the bridge's.
#[test]
fn the_media_tool_is_offered_with_its_store_its_account_and_its_settings_path_only() {
    let tool = MediaTool::new("/usr/local/bin/channel-media-mcp", "/etc/trogon/channel-media.toml").expect("absolute");
    let account = ChannelAccount::new("telegram", "mybot").expect("account");
    let McpServer::Stdio(server) = tool.server("prod", &account) else {
        panic!("a stdio server")
    };
    assert_eq!(server.name, "channel-media");
    assert_eq!(server.command.to_str(), Some("/usr/local/bin/channel-media-mcp"));
    let env: Vec<(&str, &str)> = server
        .env
        .iter()
        .map(|var| (var.name.as_str(), var.value.as_str()))
        .collect();
    assert_eq!(
        env,
        [
            ("CHANNEL_PREFIX", "prod"),
            ("CHANNEL_MEDIA_ACCOUNT", "telegram.mybot"),
            ("CHANNEL_MEDIA_MCP_CONFIG", "/etc/trogon/channel-media.toml"),
        ]
    );
}
