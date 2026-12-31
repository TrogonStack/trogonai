/// Known Trogon service binaries. Used as the OTel service name, log directory
/// name, and log file name. Keeping them in one place prevents typos and
/// guarantees the values are path-safe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceName {
    A2aGateway,
    AcpNatsStdio,
    AcpNatsServer,
    AcpHost,
    McpNatsStdio,
    McpNatsServer,
    TrogonGateway,
    TrogonProviderGateway,
    TrogonAiLlmGateway,
    TrogonSourceDiscord,
    TrogonSourceGithub,
    TrogonSourceGitlab,
    TrogonSourceLinear,
    TrogonSourceSlack,
    TrogonSourceTelegram,
    ChannelBridgeTelegram,
    ChannelBridgeDiscord,
    ChannelBridgeSlack,
    ChannelDownloaderTelegram,
    ChannelDownloaderDiscord,
    ChannelDownloaderSlack,
    T3CodeScheduler,
    T3CodeTasks,
    TrogonDeciderNatsServer,
    TrogonEgressProxy,
    RexNats,
}

impl ServiceName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::A2aGateway => "a2a-gateway",
            Self::AcpNatsStdio => "acp-nats-stdio",
            Self::AcpNatsServer => "acp-nats-server",
            Self::AcpHost => "acp-host",
            Self::McpNatsStdio => "mcp-nats-stdio",
            Self::McpNatsServer => "mcp-nats-server",
            Self::TrogonGateway => "trogonai-gateway",
            Self::TrogonProviderGateway => "trogon-provider-gateway",
            Self::TrogonAiLlmGateway => "trogonai-llm-gateway",
            Self::TrogonSourceDiscord => "trogon-source-discord",
            Self::TrogonSourceGithub => "trogon-source-github",
            Self::TrogonSourceGitlab => "trogon-source-gitlab",
            Self::TrogonSourceLinear => "trogon-source-linear",
            Self::TrogonSourceSlack => "trogon-source-slack",
            Self::TrogonSourceTelegram => "trogon-source-telegram",
            Self::ChannelBridgeTelegram => "channel-bridge-telegram",
            Self::ChannelBridgeDiscord => "channel-bridge-discord",
            Self::ChannelBridgeSlack => "channel-bridge-slack",
            Self::ChannelDownloaderTelegram => "channel-downloader-telegram",
            Self::ChannelDownloaderDiscord => "channel-downloader-discord",
            Self::ChannelDownloaderSlack => "channel-downloader-slack",
            Self::T3CodeScheduler => "t3code-scheduler",
            Self::T3CodeTasks => "t3code-tasks",
            Self::TrogonDeciderNatsServer => "trogon-decider-nats-server",
            Self::TrogonEgressProxy => "trogon-egress-proxy",
            Self::RexNats => "rex-nats",
        }
    }
}

impl std::fmt::Display for ServiceName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests;
