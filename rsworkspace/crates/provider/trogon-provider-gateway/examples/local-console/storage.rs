//! Docker's private loopback carries the demo's storage traffic. Each slot has
//! separate NATS accounts for Connections, the broker and the restore fence.
use super::*;
use async_nats::{Client, ConnectOptions};
use aws_lc_rs::hmac;
use managed_broker::DurableInputs;
use nkeys::KeyPairType;
use std::fmt::Write;
use trogon_decider_nats::ensure_bucket;

#[derive(Clone, Deserialize)]
pub struct Authority {
    seed: SecretString,
    admin: SecretString,
    #[serde(skip)]
    endpoints: Endpoints,
}

/// Where the storage servers listen, and the CA that issued the NATS certificates when they use TLS.
#[derive(Clone)]
pub struct Endpoints {
    pub nats: String,
    pub restore: String,
    pub openbao: String,
    pub ca: Option<PathBuf>,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            nats: "127.0.0.1:4222".to_owned(),
            restore: "127.0.0.1:4223".to_owned(),
            openbao: "http://127.0.0.1:8200".to_owned(),
            ca: None,
        }
    }
}

pub struct Storage {
    authority: Authority,
    owners: jetstream::kv::Store,
    pub links: jetstream::kv::Store,
    pub audit: audit::Audit,
    pub identities: Arc<identity::Identities>,
    pub permissions: permission_store::Permissions,
    pub models: model_policy::ModelPolicy,
    pub claims: jetstream::kv::Store,
    pub policy: tokio::sync::RwLock<()>,
    pub tenant: TenantAccount,
    pub registrations: jetstream::kv::Store,
    pub boot: Mutex<()>,
}

impl Authority {
    #[cfg(test)]
    pub fn new(seed: SecretString, admin: SecretString, endpoints: Endpoints) -> Self {
        Self { seed, admin, endpoints }
    }

    async fn load(provision: bool) -> Result<Self, ()> {
        let output = Command::new("node")
            .arg("/app/bootstrap.mjs")
            .arg(if provision { "provision" } else { "open" })
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|_| ())?;
        let body = Zeroizing::new(output.stdout);
        if !output.status.success() {
            return Err(());
        }
        serde_json::from_slice(&body).map_err(|_| ())
    }

    pub fn tenant(&self) -> Result<TenantAccount, ()> {
        TenantAccount::parse(&self.key("tenant")?.public_key()).map_err(|_| ())
    }

    fn key(&self, role: &str) -> Result<KeyPair, ()> {
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.seed.as_str().as_bytes());
        let bytes = hmac::sign(&key, role.as_bytes());
        let kind = if role == "tenant" {
            KeyPairType::Account
        } else {
            KeyPairType::User
        };
        KeyPair::new_from_raw(kind, bytes.as_ref().try_into().map_err(|_| ())?).map_err(|_| ())
    }

    async fn connect(&self, role: &str) -> Result<Client, ()> {
        let mut options = ConnectOptions::new().nkey(self.key(role)?.seed().map_err(|_| ())?);
        if role.starts_with("executor") {
            options = options.custom_inbox_prefix(format!("_INBOX.{}.service.relay", self.key("tenant")?.public_key()));
        }
        let address = if role.starts_with("restore") {
            &self.endpoints.restore
        } else {
            &self.endpoints.nats
        };
        if let Some(ca) = &self.endpoints.ca {
            options = options.add_root_certificates(ca.clone()).require_tls(true);
        }
        options.connect(address).await.map_err(|_| ())
    }

    /// The accounts of the `nats` or the `restore` server.
    pub fn accounts(&self, name: &str) -> Result<String, ()> {
        let tenant = self.key("tenant")?.public_key();
        let user = |name: &str| self.key(name).map(|k| k.public_key());
        let prefix = format!("{tenant}.secrets-broker.v1.service.relay.CredentialBrokerService");
        let mut config = String::from("accounts {\n");
        if name == "nats" {
            writeln!(
                config,
                "console {{ jetstream: enabled, users: [{{nkey:\"{}\"}}] }}",
                user("console")?
            )
            .map_err(|_| ())?;
        }
        for index in 0..4 {
            if name == "restore" {
                writeln!(
                    config,
                    "restore{index} {{ jetstream: enabled, users: [{{nkey:\"{}\"}}] }}",
                    user(&format!("restore{index}"))?
                )
                .map_err(|_| ())?;
                continue;
            }
            let gateway = user(&format!("gateway{index}"))?;
            let broker = user(&format!("broker{index}"))?;
            let executor = user(&format!("executor{index}"))?;
            writeln!(
                config,
                r#"gateway{index} {{ jetstream: enabled, users: [{{nkey:"{gateway}"}}] }}
broker{index} {{ jetstream: enabled, users: [
 {{nkey:"{broker}"}},
 {{nkey:"{executor}", permissions: {{
    publish: ["{prefix}.AcquireCredential", "{prefix}.GetCredentialAcquisition"],
    subscribe: ["_INBOX.{tenant}.service.relay.>"]
 }} }}
] }}"#
            )
            .map_err(|_| ())?;
        }
        config.push_str("}\n");
        Ok(config)
    }
}

pub async fn provision() -> Result<(), ()> {
    let authority = Authority::load(true).await?;
    for (name, port) in [("nats", 4222), ("restore", 4223)] {
        let config = format!(
            "listen: 127.0.0.1:{port}\nhttp: 127.0.0.1:{}\njetstream {{ store_dir: \"/data\" }}\n{}",
            port + 4000,
            authority.accounts(name)?
        );
        let dir = Path::new("/var/lib/provider-bus");
        let path = dir.join(format!("{name}.conf"));
        let next = path.with_extension("new");
        std::fs::write(&next, config).map_err(|_| ())?;
        std::fs::rename(next, path).map_err(|_| ())?;
    }
    Ok(())
}

impl Storage {
    #[cfg(test)]
    pub async fn audit_stream(&self) -> Result<jetstream::stream::Stream, ()> {
        let js = jetstream::new(self.authority.connect("console").await?);
        js.get_stream("AUDIT").await.map_err(|_| ())
    }

    pub async fn open() -> Result<Self, ()> {
        let authority = Authority::load(false).await?;
        let identities = identity::Identities::open(&authority.tenant()?)
            .await
            .map_err(|_| terminal::error("Workload identity unavailable."))?;
        Self::with(authority, identities).await
    }

    pub async fn with(authority: Authority, identities: Arc<identity::Identities>) -> Result<Self, ()> {
        let tenant = authority.tenant()?;
        let js = jetstream::new(authority.connect("console").await?);
        let bucket = |name: &str| {
            ensure_bucket(
                &js,
                jetstream::kv::Config {
                    bucket: name.into(),
                    history: 1,
                    ..Default::default()
                },
            )
        };
        Ok(Self {
            audit: audit::Audit::open(js.clone(), &tenant).await?,
            identities,
            tenant,
            authority,
            boot: Mutex::new(()),
            owners: bucket("CONSOLE_OWNER").await.map_err(|_| ())?,
            links: bucket("CONSOLE_LINKS").await.map_err(|_| ())?,
            permissions: permission_store::Permissions::open(js.clone()).await?,
            models: model_policy::ModelPolicy::open(js.clone()).await?,
            claims: ensure_bucket(
                &js,
                jetstream::kv::Config {
                    bucket: "SERVICE_REQUESTS".into(),
                    history: 1,
                    max_age: Duration::from_secs(86400),
                    ..Default::default()
                },
            )
            .await
            .map_err(|_| ())?,
            policy: Default::default(),
            registrations: bucket("CHATGPT_REGISTRATIONS").await.map_err(|_| ())?,
        })
    }

    pub async fn resource_owner(&self, operator: &SubjectPrincipal) -> Result<SubjectPrincipal, ()> {
        pin_resource_owner(&self.owners, &self.links, &self.registrations, &self.tenant, operator).await
    }

    pub async fn gateway(&self, slot: usize) -> Result<jetstream::Context, ()> {
        Ok(jetstream::new(self.authority.connect(&format!("gateway{slot}")).await?))
    }

    pub async fn clients(&self, slot: usize) -> Result<(jetstream::Context, DurableInputs), ()> {
        let connect = |role: &str| {
            let name = format!("{role}{slot}");
            async move { self.authority.connect(&name).await }
        };
        let gateway = connect("gateway").await?;
        let inputs = DurableInputs {
            broker: connect("broker").await?,
            executor: connect("executor").await?,
            restore: connect("restore").await?,
            address: self.authority.endpoints.openbao.clone(),
            admin: Zeroizing::new(self.authority.admin.as_str().to_owned()),
        };
        Ok((jetstream::new(gateway), inputs))
    }
}

// Existing broker addresses and provider registrations include the original
// resource owner. Bind that identity to the provisioned operator once, before
// serving requests. A change of issuer, tenant or subject must fail closed.
async fn pin_resource_owner(
    owners: &jetstream::kv::Store,
    links: &jetstream::kv::Store,
    registrations: &jetstream::kv::Store,
    tenant: &TenantAccount,
    operator: &SubjectPrincipal,
) -> Result<SubjectPrincipal, ()> {
    let legacy = SubjectPrincipal::from_tokens("person", "local-owner").map_err(|_| ())?;
    let pin = |owner: &SubjectPrincipal| {
        serde_json::to_vec(&(tenant.as_str(), operator.id().as_str(), owner.id().as_str())).map_err(|_| ())
    };
    if let Some(entry) = owners.entry("operator").await.map_err(|_| ())? {
        if entry.operation != jetstream::kv::Operation::Put || entry.revision != 1 {
            return Err(());
        }
        for owner in [operator, &legacy] {
            if entry.value.as_ref() == pin(owner)? {
                return Ok(owner.clone());
            }
        }
        return Err(());
    }
    // KV status is a cached snapshot. Read the stream high-water marks from
    // JetStream, including deployments whose last link was disconnected.
    let existing = links.stream.get_info().await.map_err(|_| ())?.state.last_sequence > 0
        || registrations
            .stream
            .get_info()
            .await
            .map_err(|_| ())?
            .state
            .last_sequence
            > 0;
    let owner = if existing { legacy } else { operator.clone() };
    let revision = owners.create("operator", pin(&owner)?.into()).await.map_err(|_| ())?;
    if revision != 1 {
        return Err(());
    }
    Ok(owner)
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires Docker for JetStream"]
async fn console_owner_preserves_existing_addresses_and_refuses_reassignment() {
    trogon_std::tls::install_default_crypto_provider();
    let (_server, _, client) = bus().await;
    let js = jetstream::new(client);
    let bucket = |name: String| {
        js.create_key_value(jetstream::kv::Config {
            bucket: name,
            ..Default::default()
        })
    };
    let tenant = || TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let first = tenant();
    let operator = SubjectPrincipal::from_tokens("person", "authorized").unwrap();
    let other = SubjectPrincipal::from_tokens("person", "other").unwrap();
    let legacy = SubjectPrincipal::from_tokens("person", "local-owner").unwrap();
    for case in ["new", "linked", "registered"] {
        let owners = bucket(format!("owners_{case}")).await.unwrap();
        let links = bucket(format!("links_{case}")).await.unwrap();
        let registrations = bucket(format!("registrations_{case}")).await.unwrap();
        if case == "linked" {
            links.create("personal", "existing".into()).await.unwrap();
        } else if case == "registered" {
            registrations.create("registration", "existing".into()).await.unwrap();
        }
        let expected = if case == "new" { &operator } else { &legacy };
        let owner = pin_resource_owner(&owners, &links, &registrations, &first, &operator)
            .await
            .unwrap();
        assert_eq!(&owner, expected);
        // Restarts must respect the pin even after the first enrollment or disconnect.
        links.put("personal", "new".into()).await.unwrap();
        let reopened = js.get_key_value(format!("owners_{case}")).await.unwrap();
        let next = pin_resource_owner(&reopened, &links, &registrations, &first, &operator)
            .await
            .unwrap();
        assert_eq!(owner, next);
        assert!(
            pin_resource_owner(&owners, &links, &registrations, &first, &other)
                .await
                .is_err()
        );
        assert!(
            pin_resource_owner(&owners, &links, &registrations, &tenant(), &operator)
                .await
                .is_err()
        );
        let entry = owners.entry("operator").await.unwrap().unwrap();
        assert_eq!(entry.revision, 1);
        owners.put("operator", entry.value).await.unwrap();
        assert!(
            pin_resource_owner(&owners, &links, &registrations, &first, &operator)
                .await
                .is_err()
        );
    }
}
