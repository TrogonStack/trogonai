use std::time::Duration;

use async_nats::{Client, ServerError};
use nkeys::KeyPair;
use tokio::sync::mpsc::{self, Receiver};
use trogon_nats::{NKeySeed, NatsAuth, test_support::TlsTestServer};

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub struct Broker {
    server: TlsTestServer,
    service: KeyPair,
    quinn: KeyPair,
    remy: KeyPair,
}

impl Broker {
    pub async fn start() -> Self {
        let service = KeyPair::new_user();
        let quinn = KeyPair::new_user();
        let remy = KeyPair::new_user();
        // Only public keys cross into the broker. Private keys stay in the test process.
        let configuration = format!(
            r#"
jetstream {{store_dir: "/data"}}
authorization {{
  users: [
    {{ nkey: "{}", permissions: {{ publish: [">"], subscribe: [">"] }} }},
    {{ nkey: "{}", permissions: {{
        publish: [
          "demo.teams.v1.person.quinn.TeamService.CreateTeam",
          "demo.teams.v1.person.quinn.TeamService.AddMember",
          "demo.teams.v1.person.quinn.TeamService.RemoveMember",
          "demo.teams.v1.person.quinn.TeamService.GetTeam"
        ],
        subscribe: ["_INBOX.demo.person.quinn.conn.*"]
    }} }},
    {{ nkey: "{}", permissions: {{
        publish: ["demo.teams.v1.person.remy.TeamService.GetTeam"],
        subscribe: ["_INBOX.demo.person.remy.conn.*"]
    }} }}
  ]
}}
"#,
            service.public_key(),
            quinn.public_key(),
            remy.public_key(),
        );
        Self {
            server: TlsTestServer::start_with_configuration(&configuration).await,
            service,
            quinn,
            remy,
        }
    }

    pub async fn service(&self) -> TestResult<Client> {
        Ok(self.connect(&self.service).await?.0)
    }

    pub async fn quinn(&self) -> TestResult<(Client, Receiver<ServerError>)> {
        self.connect(&self.quinn).await
    }

    pub async fn remy(&self) -> TestResult<(Client, Receiver<ServerError>)> {
        self.connect(&self.remy).await
    }

    async fn connect(&self, actor: &KeyPair) -> TestResult<(Client, Receiver<ServerError>)> {
        let seed = NKeySeed::parse(&actor.seed()?).ok_or("invalid generated credential")?;
        let (send, errors) = mpsc::channel(8);
        let client = self
            .server
            .connect_options(NatsAuth::NKey(seed))
            .await?
            .event_callback(move |event| {
                if let async_nats::Event::ServerError(error) = event {
                    let _ = send.try_send(error);
                }
                std::future::ready(())
            })
            .connect(self.server.address())
            .await?;
        assert!(client.server_info().tls_required);
        Ok((client, errors))
    }

    pub async fn assert_impersonation_denied(&self) -> TestResult {
        let (client, mut errors) = self.remy().await?;
        for subject in [
            "demo.teams.v1.person.quinn.TeamService.GetTeam",
            "other.teams.v1.person.remy.TeamService.GetTeam",
            "demo.teams.v1.service.remy.TeamService.GetTeam",
            "demo.teams.v1.person.remy.TeamService.AddMember",
        ] {
            client.publish(subject, Vec::new().into()).await?;
            client.flush().await?;
            assert_denial(&mut errors, "Publish", subject).await?;
        }
        let subject = "_INBOX.demo.person.quinn.conn.*";
        let _subscription = client.subscribe(subject).await?;
        client.flush().await?;
        assert_denial(&mut errors, "Subscription", subject).await
    }
}

async fn assert_denial(errors: &mut Receiver<ServerError>, operation: &str, subject: &str) -> TestResult {
    let actual = tokio::time::timeout(Duration::from_secs(10), errors.recv())
        .await?
        .ok_or("missing broker denial")?;
    assert_eq!(
        actual,
        ServerError::Other(format!("Permissions Violation for {operation} to {subject:?}"))
    );
    Ok(())
}
