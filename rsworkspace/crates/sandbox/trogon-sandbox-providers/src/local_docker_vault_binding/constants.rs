pub(super) const NATS_URL: &str = "EGRESS_PROXY_VAULT_BINDING_NATS_URL";
pub(super) const NATS_CREDS_FILE: &str = "EGRESS_PROXY_VAULT_BINDING_NATS_CREDS_FILE";
pub(super) const SESSION_ID: &str = "EGRESS_PROXY_VAULT_BINDING_SESSION_ID";
pub(super) const LEASE_ID: &str = "EGRESS_PROXY_VAULT_BINDING_LEASE_ID";
pub(super) const INJECT_HOSTS: &str = "EGRESS_PROXY_VAULT_BINDING_INJECT_HOSTS";
pub(super) const OPENBAO_ADDR: &str = "EGRESS_PROXY_VAULT_BINDING_OPENBAO_ADDR";
pub(super) const OPENBAO_TOKEN: &str = "EGRESS_PROXY_VAULT_BINDING_OPENBAO_TOKEN";
pub(super) const OPENBAO_ALLOW_PLAINTEXT: &str = "EGRESS_PROXY_VAULT_BINDING_OPENBAO_ALLOW_PLAINTEXT";

/// Where the NATS credentials file appears inside the egress sidecar.
pub(super) const SIDECAR_VAULT_NATS_CREDS_PATH: &str = "/etc/sandbox-egress-proxy-vault-nats.creds";
