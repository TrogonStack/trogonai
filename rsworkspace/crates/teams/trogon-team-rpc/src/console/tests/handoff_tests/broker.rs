use anyhow::Result;
use nkeys::KeyPair;
use serde_json::json;
use trogon_nats::{NKeySeed, NatsAuth, test_support::TlsTestServer};
use trogon_peer_nats::{
    PeerAccount, PeerCaller, PeerConnectionId, PeerPermissions, PeerPrincipal, PeerRequestTimeout, PeerRequester,
    PeerRequesterConfig, PeerRpcClient, PeerTenant,
};

pub(super) struct Broker {
    server: TlsTestServer,
    service: KeyPair,
    agents: [(String, KeyPair); 2],
}

fn account() -> Result<PeerAccount> {
    Ok(PeerAccount::TenantAccount {
        tenant: PeerTenant::new("demo")?,
    })
}

impl Broker {
    pub async fn start() -> Result<Self> {
        let service = KeyPair::new_user();
        let agents = [
            ("quinn".to_owned(), KeyPair::new_user()),
            ("remy".to_owned(), KeyPair::new_user()),
        ];
        let mut users = vec![json!({"nkey": service.public_key(), "permissions":{"publish":[">"], "subscribe":[">"]}})];
        for (caller, key) in &agents {
            let principal = PeerPrincipal::new(PeerTenant::new("demo")?, PeerCaller::new(caller)?);
            let grants = PeerPermissions::for_connection(&account()?, &principal, &PeerConnectionId::new("conn")?)?;
            users.push(json!({"nkey":key.public_key(), "permissions":{
                "publish":grants.publish_allow(), "subscribe":grants.subscribe_allow()
            }}));
        }
        let configuration = format!(
            "jetstream {{store_dir: \"/data\"}}\nauthorization {{users: {}}}",
            serde_json::to_string(&users)?
        );
        let server = TlsTestServer::start_with_configuration(&configuration).await;
        Ok(Self {
            server,
            service,
            agents,
        })
    }
    async fn connect(&self, key: &KeyPair) -> Result<async_nats::Client> {
        let seed = NKeySeed::parse(&key.seed()?).ok_or_else(|| anyhow::anyhow!("invalid credential"))?;
        let options = self
            .server
            .connect_options(NatsAuth::NKey(seed))
            .await
            .map_err(|_| anyhow::anyhow!("TLS setup failed"))?;
        let client = options.connect(self.server.address()).await?;
        assert!(client.server_info().tls_required);
        Ok(client)
    }
    pub async fn service(&self) -> Result<async_nats::Client> {
        self.connect(&self.service).await
    }
    pub async fn rpc(&self, caller: &str) -> Result<PeerRpcClient> {
        let (_, key) = self
            .agents
            .iter()
            .find(|(name, _)| name == caller)
            .ok_or_else(|| anyhow::anyhow!("unknown peer"))?;
        let config = PeerRequesterConfig::new(
            account()?,
            PeerCaller::new(caller)?,
            PeerConnectionId::new("conn")?,
            PeerRequestTimeout::new(PeerRequestTimeout::MAX)?,
        );
        Ok(PeerRpcClient::new(
            PeerRequester::new(self.connect(key).await?, config),
            grpc_nats_micro::ContentType::Protobuf,
        ))
    }
}
