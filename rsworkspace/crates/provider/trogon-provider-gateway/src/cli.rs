use std::net::IpAddr;
use std::num::NonZeroU64;
use std::path::PathBuf;

use trogon_decider_runtime::CommandId;
use trogon_model_access::provider_connection::validation::session::ApprovalRole;
use trogon_oidc::{AuthConfig, TokenHeader};
use trogon_provider_gateway::console_identity::{RequiredClaim, SignInRequirements};

use crate::console::ConsoleError;

#[derive(Clone, Copy, Debug, clap::ValueEnum, PartialEq, Eq)]
pub(crate) enum ConsoleAuthMode {
    /// The Console owns the browser authorization-code session.
    DirectOidc,
    /// An ingress owns the browser session and forwards a bearer JWT.
    TrustedProxy,
    /// The Console accepts a bearer JWT on every request and creates no session.
    JwtOnly,
}

#[derive(clap::Args, Debug)]
pub(crate) struct ConsoleAuthArgs {
    /// OIDC issuer URL used for discovery and token verification.
    #[arg(long)]
    issuer: String,
    /// Authentication boundary for the Console.
    #[arg(long, value_enum)]
    auth_mode: ConsoleAuthMode,
    /// Public OIDC client for login managed by the Console.
    #[arg(long, conflicts_with = "proxy_audience", required_if_eq("auth_mode", "direct-oidc"))]
    client_id: Option<String>,
    /// Match an additional ID-token claim by exact string or string array membership.
    #[arg(
        long,
        value_name = "NAME=VALUE",
        requires = "client_id",
        conflicts_with = "proxy_audience"
    )]
    require_claim: Option<RequiredClaim>,
    /// Request the email scope and require a verified email in the ID token.
    #[arg(long, requires = "client_id", conflicts_with = "proxy_audience")]
    require_verified_email: bool,
    /// Expected bearer token audience for trusted-proxy or jwt-only.
    #[arg(
        long,
        required_if_eq("auth_mode", "trusted-proxy"),
        required_if_eq("auth_mode", "jwt-only")
    )]
    proxy_audience: Option<String>,
}

impl ConsoleAuthArgs {
    pub(crate) fn config(self, origin: &str) -> Result<(AuthConfig, SignInRequirements), ConsoleError> {
        let requirements = SignInRequirements {
            required_claim: self.require_claim,
            require_verified_email: self.require_verified_email,
        };
        let issuer = &self.issuer;
        let auth = match (
            self.auth_mode,
            self.client_id.as_deref(),
            self.proxy_audience.as_deref(),
        ) {
            (ConsoleAuthMode::DirectOidc, Some(client), None) => requirements
                .oidc_config(issuer, client, origin)
                .map(AuthConfig::from)
                .map_err(|_| ConsoleError::Configuration),
            (ConsoleAuthMode::TrustedProxy, None, Some(audience)) => {
                AuthConfig::trusted_proxy(issuer, audience, TokenHeader::Authorization.as_str(), ["127.0.0.1/32"])
                    .map_err(|_| ConsoleError::Configuration)
            }
            (ConsoleAuthMode::JwtOnly, None, Some(audience)) => {
                AuthConfig::jwt_only(issuer, [audience]).map_err(|_| ConsoleError::Configuration)
            }
            _ => Err(ConsoleError::Configuration),
        }?;
        Ok((auth, requirements))
    }
}

#[derive(clap::Parser, Debug)]
#[command(
    name = "trogon-provider-gateway",
    version,
    about = "Provider gateway",
    args_conflicts_with_subcommands = true
)]
pub(crate) struct Cli {
    #[arg(long)]
    pub(crate) config: Option<PathBuf>,

    #[arg(long)]
    pub(crate) host: Option<IpAddr>,

    #[arg(long)]
    pub(crate) port: Option<u16>,

    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

#[derive(clap::Subcommand, Debug)]
pub(crate) enum Command {
    /// Compatibility command for `trogonai-llm-gateway serve`.
    ServeLlm {
        /// Operator policy, grant selection and confirmation key file location.
        #[arg(long)]
        settings: PathBuf,
    },
    /// Forward local Claude CLI requests to Anthropic using the CLI's own login.
    ServeClaude {
        /// Bind only to 127.0.0.1 on this port.
        #[arg(long, default_value = "8318")]
        port: std::num::NonZeroU16,
    },
    /// Run the Console relay for direct OIDC, trusted proxy or JWT authentication.
    ServeProviderConsole {
        /// Canonical public HTTPS origin, without a trailing slash.
        #[arg(long)]
        origin: String,
        #[command(flatten)]
        auth: ConsoleAuthArgs,
        /// Tenant pinned by this relay's NATS grant.
        #[arg(long)]
        tenant: String,
        /// Optional personal account policy and callback key file references.
        #[arg(long)]
        provider_oauth: Option<PathBuf>,
        /// Loopback port the Console web server connects to.
        #[arg(long)]
        port: u16,
    },
    /// Run one pinned OpenAI Responses request from standard input.
    ModelRequest {
        /// Operator-provisioned model route and custody mapping.
        #[arg(long)]
        settings: PathBuf,
    },
    /// Serve the scoped, read-only Provider Settings credential directory on NATS.
    ServeProviderCredentials {
        /// Operator-managed project access file. Reloaded for each lookup.
        #[arg(long)]
        access: PathBuf,
    },
    /// Serve scoped connection lifecycle and revision reads on NATS.
    ServeProviderConnectionStatus {
        /// Operator-managed connection read grants. Reloaded for every lookup.
        #[arg(long)]
        access: PathBuf,
    },
    /// Register approved provider routes using custody inventory metadata.
    ServeProviderRegistrations {
        /// Operator-managed registration grants and catalog pins.
        #[arg(long)]
        access: PathBuf,
    },
    /// Probe pending connections using independently approved catalog and custody settings.
    ServeProviderValidations {
        #[arg(long)]
        access: PathBuf,
    },
    /// Activate pending connections using trusted validation receipts.
    ServeProviderActivations {
        #[arg(long)]
        access: PathBuf,
    },
    /// Serve approved connection revocations with a dedicated writer identity.
    ServeProviderRevocations {
        /// Operator-managed revocation grants, independent of status access.
        #[arg(long)]
        access: PathBuf,
    },
    /// Publish an enrolled key reference and print its Provider Settings metadata.
    PublishProviderCredential {
        /// Non-secret custody entry JSON.
        #[arg(long)]
        entry: PathBuf,
    },
    /// Export scoped credential metadata for Provider Settings.
    ExportProviderCredential {
        /// Tenant NATS account public key.
        #[arg(long)]
        tenant: String,
        /// Opaque provider credential reference.
        #[arg(long)]
        secret_ref: String,
    },
    /// Manage one provider connection provisioned by the operator.
    ProviderConnection {
        /// Operator-provisioned model route and custody mapping.
        #[arg(long)]
        settings: PathBuf,
        #[command(subcommand)]
        operation: ProviderConnectionOperation,
    },
    /// Publish or withdraw one independent Session approval from a JSON decision on stdin.
    SessionApproval(crate::session_approval::Args),
    /// Verify a worker's live launch and model approvals without writing to history.
    SessionWorkerCheck(crate::session_approval::Connection),
    /// Check launch, model and all three source approvals for one managed assignment.
    SessionAssignmentCheck(crate::session_approval::Connection),
    /// Check both managed assignment inventories for one directed handoff.
    SessionHandoffCheck(crate::session_approval::Connection),
    /// Check journal connections, invalidation watches and storage without requesting a lease.
    #[cfg(feature = "trusted-acp-peer")]
    HandoffJournalCheck(crate::handoff_journal_check::Args),
    /// Print one protected journal stream configuration or one holder's broker permissions offline.
    #[cfg(feature = "trusted-acp-peer")]
    HandoffJournalConfig(crate::handoff_journal_export::Args),
    /// Print offline JetStream approval stream config or one role's grants.
    SessionApprovalConfig {
        /// Tenant NATS account public key.
        #[arg(long)]
        tenant: String,
        /// Stream config, or publish/subscribe grants for one approval role.
        #[arg(long, value_enum)]
        output: SessionApprovalOutput,
    },
}

#[derive(Clone, Copy, Debug, clap::ValueEnum, PartialEq, Eq)]
pub(crate) enum SessionApprovalOutput {
    /// JetStream stream JSON compatible with `nats stream add --config`.
    Stream,
    /// Launch-owner publish/subscribe allow lists and custom inbox prefix.
    Launch,
    /// Primary-owner publish/subscribe allow lists and custom inbox prefix.
    Primary,
    /// Read-only publish/subscribe allow lists and custom inbox prefix.
    Reader,
    /// Grants to authorize Session source ownership.
    Source,
    /// Grants to authorize a single managed prompt and its outcome.
    Turn,
    /// Grants to authorize an exact Session start command.
    Scheduler,
    /// Grants to authorize an exact Session retirement command.
    ExitObserver,
}

impl SessionApprovalOutput {
    pub(crate) fn role(self) -> Option<ApprovalRole> {
        match self {
            Self::Stream => None,
            Self::Launch => Some(ApprovalRole::Launch),
            Self::Primary => Some(ApprovalRole::Primary),
            Self::Reader => Some(ApprovalRole::ReadOnly),
            Self::Source => Some(ApprovalRole::Source),
            Self::Turn => Some(ApprovalRole::Turn),
            Self::Scheduler => Some(ApprovalRole::Scheduler),
            Self::ExitObserver => Some(ApprovalRole::ExitObserver),
        }
    }
}

#[derive(clap::Subcommand, Debug)]
pub(crate) enum ProviderConnectionOperation {
    /// Register a pending connection and its initial custody-backed binding.
    Register {
        /// Binary RegisterProviderConnection protobuf containing the reviewed registration.
        #[arg(long)]
        registration: PathBuf,
        /// Reuse this UUID when retrying the same command.
        #[arg(long)]
        command_id: CommandId,
    },
    /// Read the authoritative lifecycle and revision.
    Show,
    /// Probe the pending connection as the independent provider validator.
    Validate {
        /// Trusted validator runtime and independently approved model catalog pin.
        #[arg(long)]
        validator_settings: PathBuf,
    },
    /// Activate the connection using a receipt issued by the provider validator.
    Activate {
        #[arg(long)]
        validation_id: String,
        #[arg(long)]
        expected_revision: NonZeroU64,
        /// Reuse this UUID when retrying the same command.
        #[arg(long)]
        command_id: CommandId,
    },
    /// Permanently revoke the connection and its bindings.
    Revoke {
        #[arg(long)]
        expected_revision: NonZeroU64,
        /// Reuse this UUID when retrying the same command.
        #[arg(long)]
        command_id: CommandId,
    },
}

#[cfg(test)]
mod tests;
