//! The service's trusted-fill adapter answered by the worker over real NATS.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use support::{FakeBrowser, FakePasswords, OnSubmit, PASSWORD, fast};
use trogon_agent_vault_domain::domain::{
    AttemptId, IdempotencyKey, SecretRef, SecretVersion, SessionId, UseFailureReason, Website,
};
use trogon_agent_vault_service::adapters::trusted_fill::{NatsTrustedFill, TRUSTED_FILL_SUBJECT};
use trogon_agent_vault_service::ports::{Profile, TrustedFillProcessor};
use trogon_agent_vault_trusted_fill_worker::TrustedFillWorker;
use trogon_agent_vault_trusted_fill_worker::serve::Server;
use trogon_nats::test_support::JetStreamTestServer;

fn login() -> Profile {
    Profile::Login {
        username: support::USERNAME.into(),
        display_label: None,
    }
}

fn key() -> IdempotencyKey {
    IdempotencyKey::for_attempt(&AttemptId::parse(&uuid::Uuid::now_v7().to_string()).unwrap())
}

#[tokio::test]
async fn the_service_adapter_gets_its_answer_from_the_worker() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let signed_in = FakeBrowser::start(
        "https://example.com/login",
        OnSubmit::SignedIn {
            url: "https://example.com/account".into(),
        },
    )
    .await;
    let wrong_site = FakeBrowser::start("https://evil.example/login", OnSubmit::FormAgain).await;
    let passwords = FakePasswords::holding(PASSWORD);

    // One worker, two pages: it picks the page by the session id.
    let directory = Arc::new(PerSession {
        good: signed_in.directory_template(),
        bad: wrong_site.directory_template(),
    });
    let worker = Arc::new(TrustedFillWorker::new(directory, Arc::new(passwords), fast()));
    let bound = Server::bind(client.clone(), TRUSTED_FILL_SUBJECT, worker)
        .await
        .unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(bound.run(async {
        let _ = stopped.await;
    }));

    let fill = NatsTrustedFill::new(client).with_timeout(Duration::from_secs(10));
    let secret = SecretRef::parse("vault-item/abc").unwrap();
    let website = Website::parse("example.com").unwrap();
    let version = SecretVersion::new(1).unwrap();

    fill.sign_in(
        &secret,
        version,
        &login(),
        &website,
        &SessionId::parse("good").unwrap(),
        &key(),
    )
    .await
    .unwrap();
    signed_in.assert_password_only_typed();

    let refused = fill
        .sign_in(
            &secret,
            version,
            &login(),
            &website,
            &SessionId::parse("bad").unwrap(),
            &key(),
        )
        .await;
    assert_eq!(refused, Err(UseFailureReason::FillIncomplete));
    assert!(wrong_site.typed().is_empty(), "nothing was typed on the wrong origin");

    stop.send(()).unwrap();
    serving.await.unwrap();
}

struct PerSession {
    good: String,
    bad: String,
}

impl trogon_agent_vault_trusted_fill_worker::directory::BrowserDirectory for PerSession {
    fn locate(&self, session: &str) -> Result<String, trogon_agent_vault_trusted_fill_worker::FillFailure> {
        match session {
            "good" => Ok(self.good.replace("{session}", session)),
            "bad" => Ok(self.bad.replace("{session}", session)),
            _ => Err(trogon_agent_vault_trusted_fill_worker::FillFailure::UnknownSession),
        }
    }
}
