//! # trogon-source-github
//!
//! GitHub webhook receiver that publishes events to NATS JetStream.
//!
//! ## How it works
//!
//! 1. GitHub sends `POST /sources/github/{integration}/webhook` with
//!    `X-Hub-Signature-256`, `X-GitHub-Event`, and `X-GitHub-Delivery` headers
//!    plus a JSON payload.
//! 2. The server validates the HMAC-SHA256 signature against the integration's
//!    `webhook_secret`.
//! 3. Events are published to NATS JetStream on `{subject_prefix}.{event}` subjects
//!    (e.g. `github.push`, `github.pull_request`).
//! 4. The JetStream stream (`stream_name`, capturing `{subject_prefix}.>`) is
//!    created automatically on startup if it doesn't exist.
//!
//! ## NATS message format
//!
//! - **Subject**: `{subject_prefix}.{X-GitHub-Event}` (e.g. `github.push`)
//! - **Headers**: `X-GitHub-Event`, `X-GitHub-Delivery`
//! - **Payload**: raw JSON body from GitHub
//!
//! ## Configuration
//!
//! Configure each GitHub integration in TOML under
//! `[sources.github.integrations.{integration}]`, with the webhook secret in the
//! `.webhook` sub-table. The webhook is served at
//! `/sources/github/{integration}/webhook`.
//!
//! ```toml
//! [http_server]
//! port = 8080
//!
//! [nats]
//! url = "nats://127.0.0.1:4222"
//!
//! [sources.github.integrations.trogonstack]
//! subject_prefix = "github"
//! stream_name = "GITHUB"
//!
//! [sources.github.integrations.trogonstack.webhook]
//! webhook_secret = { env = "GITHUB_WEBHOOK_SECRET" }
//! ```
//!
//! | Setting | Default | Description |
//! |---|---|---|
//! | `webhook.webhook_secret` | **required** | HMAC-SHA256 secret configured in GitHub; a literal string or `{ env = "VAR" }` |
//! | `subject_prefix` | `github-{integration}` | NATS subject prefix |
//! | `stream_name` | `GITHUB_{INTEGRATION}` | JetStream stream name; the integration id is uppercased |
//! | `stream_max_age_secs` | `604800` | Max age of messages in JetStream (7 days) |
//! | `nats_ack_timeout_secs` | `10` | NATS publish ack timeout in seconds |
//!
//! The HTTP port is set by `[http_server] port` (env `TROGON_GATEWAY_PORT`,
//! default `8080`) and the NATS server by `[nats] url` (env `NATS_URL`, default
//! `localhost:4222`). Webhook bodies are limited to 25 MiB.
//!
//! `--config` is a global CLI flag, so it works on either side of the
//! subcommand: `trogon-gateway --config gateway.toml serve` and
//! `trogon-gateway serve --config gateway.toml`.

pub mod config;
pub mod constants;
pub mod server;

pub use config::GithubConfig;
pub use server::{provision, router, runtime_router};
