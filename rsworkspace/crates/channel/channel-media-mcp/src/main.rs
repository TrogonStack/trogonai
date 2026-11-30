#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! The media tool of ADR#0044 §5, as an MCP server over stdio. A channel
//! bridge offers it to every session it opens; the agent launches it, and its
//! one tool, `open_attachment`, opens a file the user sent by the media key the
//! prompt gave. The wait for the downloader happens here, when the agent asks
//! for the file, so a turn never waits for media nobody opens.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod media_tool;
mod opener;
mod settings;

use {
    media_tool::MediaTool,
    opener::Opener,
    rmcp::ServiceExt as _,
    settings::Settings,
    std::time::Duration,
    trogon_channel::{MediaReader, ensure_media_objects},
    trogon_std::env::SystemEnv,
    trogon_std::signal::shutdown_signal,
};

const NATS_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[tokio::main]
#[cfg_attr(coverage_nightly, coverage(off))]
async fn main() -> anyhow::Result<()> {
    // Stdout is the MCP transport; logs go to stderr.
    tracing_subscriber::fmt().with_writer(std::io::stderr).init();
    let settings = Settings::from_env(&SystemEnv)?;
    let nats = trogon_nats::connect(&settings.nats, NATS_CONNECT_TIMEOUT).await?;
    let js = async_nats::jetstream::new(nats);
    let tool = MediaTool {
        opener: Opener {
            media: MediaReader::open(&js, &settings.prefix).await?,
            objects: ensure_media_objects(&js, &settings.prefix).await?,
            account: settings.account,
            wait: settings.wait,
            max_inline_bytes: settings.max_inline_bytes,
        },
    };
    let service = tool.serve((tokio::io::stdin(), tokio::io::stdout())).await?;
    tokio::select! {
        () = shutdown_signal() => Ok(()),
        ended = service.waiting() => ended.map(|_| ()).map_err(anyhow::Error::from),
    }
}
