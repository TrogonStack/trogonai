//! TLS JetStream broker with scoped publisher and reader identities.

use ed25519_dalek::SigningKey;
use ed25519_dalek::VerifyingKey;
use nkeys::KeyPair;
use rand_core::OsRng;
use serde_json::json;
use trogon_identity_types::SubjectPrincipal;
use trogon_model_access::provider_connection::validation::session::APPROVAL_STREAM;
use trogon_model_access::provider_connection::validation::session::ApprovalPermissions;
use trogon_model_access::provider_connection::validation::session::ApprovalRole;
use trogon_model_access::provider_connection::validation::session::AttemptApprovals;
use trogon_model_access::provider_connection::validation::session::GrantError;
use trogon_model_access::provider_connection::validation::session::RegistryAssignmentPins;
use trogon_model_access::provider_connection::validation::session::approval_stream_config;
use trogon_nats::NKeySeed;
use trogon_nats::NatsAuth;
use trogon_nats::test_support::TlsTestServer;
use trogon_secrets_client::TenantAccount;

use super::super::Action;
use super::super::SessionApprovalError;
use super::super::apply;
use super::super::pins;
use super::super::pins::Decision;
use super::constants::ATTEMPT;
use super::constants::LIVE_TIMEOUT;
use super::constants::NAMESPACE;
use super::constants::SESSION_ID;

/// One isolated TLS broker with least-privilege approval publishers and reader.
pub(super) struct Fixture {
    server: TlsTestServer,
    pub(super) tenant: TenantAccount,
    operator: KeyPair,
    launch_issuer: KeyPair,
    primary_issuer: KeyPair,
    source_issuer: KeyPair,
    scheduler: KeyPair,
    exit: KeyPair,
    turn: KeyPair,
    reader: KeyPair,
    supervisor: VerifyingKey,
    confirmation: VerifyingKey,
}

fn approval_user(key: &KeyPair, grants: &ApprovalPermissions) -> serde_json::Value {
    json!({
        "nkey": key.public_key(),
        "permissions": {
            "publish": grants.publish_allow(),
            "subscribe": grants.subscribe_allow(),
        }
    })
}

fn hex32(byte: u8) -> String {
    hex::encode([byte; 32])
}

fn key_hex(key: &VerifyingKey) -> String {
    hex::encode(key.as_bytes())
}

impl Fixture {
    pub(super) async fn start() -> Self {
        let operator = KeyPair::new_user();
        let launch_issuer = KeyPair::new_user();
        let primary_issuer = KeyPair::new_user();
        let source_issuer = KeyPair::new_user();
        let scheduler = KeyPair::new_user();
        let exit = KeyPair::new_user();
        let turn = KeyPair::new_user();
        let reader = KeyPair::new_user();
        let account_id = KeyPair::new_account().public_key();
        let tenant = TenantAccount::parse(&account_id).expect("fixture tenant");
        let launch_grants = ApprovalPermissions::for_role(&tenant, ApprovalRole::Launch).unwrap();
        let primary_grants = ApprovalPermissions::for_role(&tenant, ApprovalRole::Primary).unwrap();
        let source_grants = ApprovalPermissions::for_role(&tenant, ApprovalRole::Source).unwrap();
        let reader_grants = ApprovalPermissions::for_role(&tenant, ApprovalRole::ReadOnly).unwrap();
        let users = vec![
            json!({
                "nkey": operator.public_key(),
                "permissions": {"publish": [">"], "subscribe": [">"]}
            }),
            approval_user(&launch_issuer, &launch_grants),
            approval_user(&primary_issuer, &primary_grants),
            approval_user(&source_issuer, &source_grants),
            approval_user(
                &scheduler,
                &ApprovalPermissions::for_role(&tenant, ApprovalRole::Scheduler).unwrap(),
            ),
            approval_user(
                &exit,
                &ApprovalPermissions::for_role(&tenant, ApprovalRole::ExitObserver).unwrap(),
            ),
            approval_user(
                &turn,
                &ApprovalPermissions::for_role(&tenant, ApprovalRole::Turn).unwrap(),
            ),
            approval_user(&reader, &reader_grants),
        ];
        let configuration = format!(
            "jetstream {{store_dir: \"/data\"}}\nauthorization {{users: {}}}",
            serde_json::to_string(&users).expect("broker authorization")
        );
        let server = TlsTestServer::start_with_configuration(&configuration).await;
        let supervisor = SigningKey::generate(&mut OsRng).verifying_key();
        let confirmation = SigningKey::generate(&mut OsRng).verifying_key();
        let fixture = Self {
            server,
            tenant,
            operator,
            launch_issuer,
            primary_issuer,
            source_issuer,
            scheduler,
            exit,
            turn,
            reader,
            supervisor,
            confirmation,
        };
        let js = async_nats::jetstream::new(fixture.connect(&fixture.operator, None).await);
        js.create_stream(approval_stream_config(&fixture.tenant))
            .await
            .expect("provision protected approval stream");
        assert_eq!(
            js.get_stream(APPROVAL_STREAM)
                .await
                .expect("approval stream")
                .cached_info()
                .config
                .name,
            APPROVAL_STREAM
        );
        fixture
    }

    pub(super) async fn launch_approvals(&self) -> AttemptApprovals {
        self.open_role(ApprovalRole::Launch, &self.launch_issuer).await
    }

    pub(super) async fn primary_approvals(&self) -> AttemptApprovals {
        self.open_role(ApprovalRole::Primary, &self.primary_issuer).await
    }

    pub(super) async fn source_approvals(&self) -> AttemptApprovals {
        self.open_role(ApprovalRole::Source, &self.source_issuer).await
    }

    pub(super) async fn scheduler_approvals(&self) -> AttemptApprovals {
        self.open_role(ApprovalRole::Scheduler, &self.scheduler).await
    }

    pub(super) async fn exit_approvals(&self) -> AttemptApprovals {
        self.open_role(ApprovalRole::ExitObserver, &self.exit).await
    }

    pub(super) async fn turn_approvals(&self) -> AttemptApprovals {
        self.open_role(ApprovalRole::Turn, &self.turn).await
    }

    pub(super) async fn reader_approvals(&self) -> AttemptApprovals {
        self.open_role(ApprovalRole::ReadOnly, &self.reader).await
    }

    async fn open_role(&self, role: ApprovalRole, key: &KeyPair) -> AttemptApprovals {
        let inbox = ApprovalPermissions::for_role(&self.tenant, role)
            .unwrap()
            .inbox_prefix()
            .to_owned();
        let js = async_nats::jetstream::new(self.connect(key, Some(inbox)).await);
        AttemptApprovals::open(&js, self.tenant.clone())
            .await
            .expect("open attempt approvals")
    }

    async fn connect(&self, key: &KeyPair, inbox: Option<String>) -> async_nats::Client {
        let seed = NKeySeed::parse(&key.seed().expect("nkey seed")).expect("nkey seed");
        let options = self
            .server
            .connect_options(NatsAuth::NKey(seed))
            .await
            .expect("TLS setup");
        let options = match inbox {
            Some(prefix) => options.custom_inbox_prefix(prefix),
            None => options,
        };
        let client = options.connect(self.server.address()).await.expect("broker connect");
        assert!(client.server_info().tls_required);
        client
    }

    pub(super) fn launch_json(&self) -> Vec<u8> {
        self.envelope(json!({
            "launch": self.launch_body(ATTEMPT)
        }))
    }

    pub(super) fn primary_json(&self) -> Vec<u8> {
        self.envelope(json!({
            "primary": self.primary_body(ATTEMPT)
        }))
    }

    pub(super) fn assignment_json(&self) -> Vec<u8> {
        self.assignment_record(SESSION_ID, ATTEMPT)
    }

    pub(super) fn assignment_record(&self, session_id: &str, attempt: &str) -> Vec<u8> {
        let plan = hex32(9);
        serde_json::to_vec(&json!({
            "tenant": self.tenant.as_str(),
            "namespace": NAMESPACE,
            "session_id": session_id,
            "launch": self.launch_body(attempt),
            "primary": self.primary_body(attempt),
            "executor": {"kind": "service", "id": "executor"},
            "outcome_writer": {"kind": "service", "id": "writer"},
            "sources": {
                "executor": {
                    "grant_id": "executor",
                    "caller": {"kind": "service", "id": "executor"},
                    "plan_digest": plan
                },
                "reader": {
                    "grant_id": "reader",
                    "caller": {"kind": "person", "id": "fixture"},
                    "plan_digest": plan
                },
                "outcome_writer": {
                    "grant_id": "outcome",
                    "caller": {"kind": "service", "id": "writer"},
                    "plan_digest": plan
                }
            }
        }))
        .unwrap()
    }

    fn launch_body(&self, attempt: &str) -> serde_json::Value {
        json!({
            "attempt": attempt,
            "execution_subject": "supervisor",
            "start_digest": hex32(1),
            "host_artifact_digest": hex32(2),
            "supervisor_artifact_digest": hex32(3),
            "product_artifact_digest": hex32(4),
            "adapter_artifact_digest": hex32(5),
            "supervisor_key": key_hex(&self.supervisor),
            "confirmation_key": key_hex(&self.confirmation)
        })
    }

    fn primary_body(&self, attempt: &str) -> serde_json::Value {
        json!({
            "attempt": attempt,
            "reader": {"kind": "person", "id": "fixture"},
            "audience": "model-access",
            "plan_digest": hex32(9),
            "model": "gpt-test",
            "driver": {
                "driver_id": "responses",
                "version": "1",
                "definition_digest": hex32(0x11),
                "translation_contract": {
                    "message_type": "fixture.Translation",
                    "version": "1",
                    "definition_digest": hex32(0x12)
                }
            }
        })
    }

    fn envelope(&self, decision: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "tenant": self.tenant.as_str(),
            "namespace": NAMESPACE,
            "session_id": SESSION_ID,
            "decision": decision
        }))
        .unwrap()
    }

    pub(super) fn parse_launch(&self) -> Decision {
        pins::parse(&self.launch_json(), &self.tenant, ApprovalRole::Launch).expect("launch pins")
    }

    pub(super) fn parse_primary(&self) -> Decision {
        pins::parse(&self.primary_json(), &self.tenant, ApprovalRole::Primary).expect("primary pins")
    }

    pub(super) fn parse_assignment(&self) -> (RegistryAssignmentPins, SubjectPrincipal) {
        pins::parse_assignment(&self.assignment_json(), &self.tenant).expect("assignment pins")
    }

    pub(super) fn parse_assignment_record(
        &self,
        session_id: &str,
        attempt: &str,
    ) -> (RegistryAssignmentPins, SubjectPrincipal) {
        pins::parse_assignment(&self.assignment_record(session_id, attempt), &self.tenant).expect("assignment pins")
    }
}

pub(super) async fn approve(history: &AttemptApprovals, decision: &Decision, expires_at_ms: u64) -> u64 {
    apply(history, decision, Action::Approve { expires_at_ms })
        .await
        .expect("approve")
}

pub(super) async fn approve_err(
    history: &AttemptApprovals,
    decision: &Decision,
    expires_at_ms: u64,
) -> SessionApprovalError {
    apply(history, decision, Action::Approve { expires_at_ms })
        .await
        .expect_err("approve must fail")
}

pub(super) async fn revoke(history: &AttemptApprovals, decision: &Decision, revision: u64) -> u64 {
    apply(history, decision, Action::Revoke { revision })
        .await
        .expect("revoke")
}

pub(super) async fn revoke_err(history: &AttemptApprovals, decision: &Decision, revision: u64) -> SessionApprovalError {
    apply(history, decision, Action::Revoke { revision })
        .await
        .expect_err("revoke must fail")
}

pub(super) async fn wait_withdrawn(mut live: tokio::sync::watch::Receiver<bool>) {
    tokio::time::timeout(LIVE_TIMEOUT, live.wait_for(|active| !*active))
        .await
        .expect("live withdrawal must arrive within the bounded timeout")
        .expect("the approval must be withdrawn before the publisher closes");
}

pub(super) fn assert_refused(error: SessionApprovalError) {
    assert!(matches!(error, SessionApprovalError::Refused));
}

pub(super) fn assert_closed(error: SessionApprovalError) {
    assert!(matches!(
        error,
        SessionApprovalError::Refused | SessionApprovalError::Withdrawn
    ));
}

pub(super) fn assert_watch_denied<T>(result: Result<T, GrantError>) {
    assert!(matches!(result, Err(GrantError::Denied)));
}

pub(super) fn assert_watch_closed<T>(result: Result<T, GrantError>) {
    assert!(matches!(result, Err(GrantError::Revoked)));
}
