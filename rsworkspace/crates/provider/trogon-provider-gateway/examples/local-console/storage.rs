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
