use std::net::IpAddr;
use std::num::NonZeroU64;
use std::path::PathBuf;

use trogon_decider_runtime::CommandId;
use trogon_oidc::{AuthConfig, ClaimMatcher, ClaimPolicy, JwtConfig, TokenHeader};
use trogon_provider_gateway::console_identity::direct_oidc_config_with_policy;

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
    /// Match a top-level ID-token claim by exact string or string array membership.
    /// Repeat to require every match in the same ID token.
    #[arg(
        long = "require-claim",
        value_name = "NAME=VALUE",
        requires = "client_id",
        conflicts_with = "proxy_audience"
    )]
    claim_matchers: Vec<ClaimMatcher>,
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
    /// Also accept API bearer tokens issued for this audience, beside the browser sign-in of direct-oidc.
    #[arg(
        long,
        requires = "client_id",
        conflicts_with_all = ["proxy_audience", "claim_matchers", "require_verified_email"]
    )]
    api_audience: Option<String>,
}

impl ConsoleAuthArgs {
    pub(crate) fn config(self, origin: &str) -> Result<(AuthConfig, ClaimPolicy), ConsoleError> {
        let mut claim_policy = self
            .claim_matchers
            .into_iter()
            .fold(ClaimPolicy::default(), ClaimPolicy::require);
        if self.require_verified_email {
            claim_policy = claim_policy.require_verified_email();
        }
        let issuer = &self.issuer;
        let auth = match (
            self.auth_mode,
            self.client_id.as_deref(),
            self.proxy_audience.as_deref(),
        ) {
            (ConsoleAuthMode::DirectOidc, Some(client), None) => {
                direct_oidc_config_with_policy(issuer, client, origin, &claim_policy)
                    .map(AuthConfig::from)
                    .map_err(|_| ConsoleError::Configuration)
            }
            (ConsoleAuthMode::TrustedProxy, None, Some(audience)) => {
                AuthConfig::trusted_proxy(issuer, audience, TokenHeader::Authorization.as_str(), ["127.0.0.1/32"])
                    .map_err(|_| ConsoleError::Configuration)
            }
            (ConsoleAuthMode::JwtOnly, None, Some(audience)) => {
                AuthConfig::jwt_only(issuer, [audience]).map_err(|_| ConsoleError::Configuration)
            }
            _ => Err(ConsoleError::Configuration),
        }?;
        let Some(audience) = self.api_audience else {
            return Ok((auth, claim_policy));
        };
        if self.client_id.as_ref() == Some(&audience) {
            return Err(ConsoleError::ApiAudience);
        }
        let auth = JwtConfig::try_new(issuer, [audience])
            .and_then(|bearer| auth.with_bearer(bearer))
            .map_err(|_| ConsoleError::Configuration)?;
        Ok((auth, claim_policy))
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
