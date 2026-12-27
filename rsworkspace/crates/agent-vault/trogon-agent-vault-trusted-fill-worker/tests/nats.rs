//! The service's trusted-fill adapter answered by the worker over real NATS.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use support::{FakeBrowser, FakePasswords, OnSubmit, PASSWORD, fast, memory_ledger, sign_in_request};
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
    IdempotencyKey::for_attempt(&AttemptId::parse(&format!("att_{}", uuid::Uuid::now_v7())).unwrap())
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
    let worker = Arc::new(TrustedFillWorker::new(
        directory,
        Arc::new(passwords),
        fast(),
        memory_ledger(),
    ));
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
        None,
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
            None,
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

// The shared ledger: bucket, claims and recorded outcomes over real NATS.

use trogon_agent_vault_domain::domain::ItemId;
use trogon_agent_vault_service::plaintext::Plaintext;
use trogon_agent_vault_service::ports::VaultSecretStore;
use trogon_agent_vault_service::secret_store::CredentialSecretStore;
use trogon_agent_vault_trusted_fill_worker::directory::TemplateDirectory;
use trogon_agent_vault_trusted_fill_worker::kv_ledger::{KvLedger, LEDGER_BUCKET, ledger_key};
use trogon_agent_vault_trusted_fill_worker::passwords::{CredentialPasswords, PasswordStore};
use trogon_secret_store::InMemorySecretStore;
use trogonai_proto::agent_vault::TrustedFillReplyCase;
use trogonai_proto::agent_vault::types_v1alpha1::VaultUseFailureReason;

const LOGIN: &str = "https://example.com/login";

fn signed_in() -> OnSubmit {
    OnSubmit::SignedIn {
        url: "https://example.com/account".to_owned(),
    }
}

async fn kv_worker(
    js: &async_nats::jetstream::Context,
    browser: &FakeBrowser,
    passwords: Arc<dyn PasswordStore>,
) -> TrustedFillWorker {
    let ledger = KvLedger::open(js, Duration::from_secs(60))
        .await
        .unwrap()
        .with_poll_interval(Duration::from_millis(20));
    let directory = TemplateDirectory::new(browser.directory_template()).unwrap();
    TrustedFillWorker::new(Arc::new(directory), passwords, fast(), Arc::new(ledger))
}

fn is_done(reply: &proto::TrustedFillReply) -> bool {
    matches!(reply.outcome, Some(TrustedFillReplyCase::Done(_)))
}

use trogonai_proto::agent_vault::processor_v1alpha1 as proto;

#[tokio::test]
async fn two_workers_racing_on_one_key_type_once() {
    let server = JetStreamTestServer::start().await;
    let js = async_nats::jetstream::new(server.client().await);
    let browser = FakeBrowser::start(LOGIN, signed_in()).await;
    let passwords: Arc<dyn PasswordStore> = Arc::new(FakePasswords::holding(PASSWORD));
    let first = kv_worker(&js, &browser, passwords.clone()).await;
    let second = kv_worker(&js, &browser, passwords).await;

    let (a, b) = tokio::join!(
        first.execute(sign_in_request("race", "page-1")),
        second.execute(sign_in_request("race", "page-1")),
    );
    assert!(is_done(&a), "{a:?}");
    assert!(is_done(&b), "{b:?}");
    assert_eq!(browser.typed().len(), 2, "the username and the password, once");
    assert_eq!(browser.submissions(), 1);
}

#[tokio::test]
async fn a_restarted_worker_returns_the_recorded_outcome_without_typing() {
    let server = JetStreamTestServer::start().await;
    let js = async_nats::jetstream::new(server.client().await);
    let browser = FakeBrowser::start(LOGIN, signed_in()).await;
    let passwords: Arc<dyn PasswordStore> = Arc::new(FakePasswords::holding(PASSWORD));

    let before = kv_worker(&js, &browser, passwords.clone()).await;
    assert!(is_done(&before.execute(sign_in_request("restart", "page-1")).await));
    drop(before);
    let commands = browser.commands().len();

    let after = kv_worker(&js, &browser, passwords).await;
    assert!(is_done(&after.execute(sign_in_request("restart", "page-1")).await));
    assert_eq!(browser.commands().len(), commands, "the new worker sent no command");
    assert_eq!(browser.submissions(), 1);
}

#[tokio::test]
async fn a_recorded_failure_is_returned_to_a_repeat() {
    let server = JetStreamTestServer::start().await;
    let js = async_nats::jetstream::new(server.client().await);
    let browser = FakeBrowser::start(LOGIN, OnSubmit::FormAgain).await;
    let passwords: Arc<dyn PasswordStore> = Arc::new(FakePasswords::holding(PASSWORD));
    let first = kv_worker(&js, &browser, passwords.clone()).await;
    let reply = first.execute(sign_in_request("failed", "page-1")).await;
    let again = kv_worker(&js, &browser, passwords)
        .await
        .execute(sign_in_request("failed", "page-1"))
        .await;
    for reply in [reply, again] {
        let Some(TrustedFillReplyCase::Failed(failed)) = reply.outcome else {
            panic!("expected a failure");
        };
        assert_eq!(
            failed.reason.as_known(),
            Some(VaultUseFailureReason::VAULT_USE_FAILURE_REASON_CREDENTIALS_REJECTED)
        );
    }
    assert_eq!(browser.submissions(), 1);
}

#[tokio::test]
async fn a_claim_whose_worker_died_is_a_failure_and_never_retyped() {
    let server = JetStreamTestServer::start().await;
    let js = async_nats::jetstream::new(server.client().await);
    let browser = FakeBrowser::start(LOGIN, signed_in()).await;
    let passwords: Arc<dyn PasswordStore> = Arc::new(FakePasswords::holding(PASSWORD));
    let worker = kv_worker(&js, &browser, passwords).await;

    // A worker that claimed the key long ago and never recorded an outcome.
    let bucket = js.get_key_value(LEDGER_BUCKET).await.unwrap();
    bucket
        .create(ledger_key("died"), br#"{"state":"claimed","at":1}"#.to_vec().into())
        .await
        .unwrap();

    let reply = worker.execute(sign_in_request("died", "page-1")).await;
    let Some(TrustedFillReplyCase::Failed(failed)) = reply.outcome else {
        panic!("expected a failure, got {reply:?}");
    };
    assert_eq!(
        failed.reason.as_known(),
        Some(VaultUseFailureReason::VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE)
    );
    assert!(browser.commands().is_empty(), "nothing was sent to the browser");
}

#[tokio::test]
async fn a_refusal_before_typing_frees_the_key_for_a_retry() {
    let server = JetStreamTestServer::start().await;
    let js = async_nats::jetstream::new(server.client().await);
    let browser = FakeBrowser::start("https://evil.example/", signed_in()).await;
    let passwords: Arc<dyn PasswordStore> = Arc::new(FakePasswords::holding(PASSWORD));
    let worker = kv_worker(&js, &browser, passwords).await;
    let first = worker.execute(sign_in_request("retry", "page-1")).await;
    assert!(!is_done(&first));
    let seen = browser.commands().len();
    worker.execute(sign_in_request("retry", "page-1")).await;
    assert!(browser.commands().len() > seen, "the retry looked at the page again");
}

#[tokio::test]
async fn the_worker_reads_a_secret_written_the_way_the_vault_writes_it() {
    let server = JetStreamTestServer::start().await;
    let js = async_nats::jetstream::new(server.client().await);
    let backing = InMemorySecretStore::default();
    let (secret_ref, version) = CredentialSecretStore::new(backing.clone())
        .write_new(
            &ItemId::parse("itm_0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d6e").unwrap(),
            &Plaintext::new(PASSWORD.to_owned()),
        )
        .await
        .unwrap();
    let browser = FakeBrowser::start(LOGIN, signed_in()).await;
    let worker = kv_worker(&js, &browser, Arc::new(CredentialPasswords::new(backing))).await;

    let mut request = sign_in_request("vault", "page-1");
    if let Some(trogonai_proto::agent_vault::TrustedFillRequestCase::SignIn(sign_in)) = &mut request.action {
        sign_in.secret_ref = secret_ref.as_str().to_owned();
        sign_in.secret_version = version.get();
    }
    assert!(is_done(&worker.execute(request).await));
    browser.assert_password_only_typed();
}
