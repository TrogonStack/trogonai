use std::time::Duration;

use async_nats::jetstream::object_store::Config;
use ed25519_dalek::{Signer, SigningKey};
use nkeys::KeyPair;
use rand_core::OsRng;
use tokio::sync::watch;
use trogon_nats::{NatsToken, jetstream::ClaimBucket, test_support::JetStreamTestServer};

use super::super::{
    ATTESTATION_TIMEOUT, JetStreamReadyEvidencePublisher, JetStreamReadyEvidenceReader, read_attestation,
};
use super::*;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn launch() -> (ReadyLaunch, SigningKey, SigningKey) {
    let supervisor = SigningKey::generate(&mut OsRng);
    let confirmation = SigningKey::generate(&mut OsRng);
    let launch = ReadyLaunch {
        tenant: tenant(),
        key: SessionKey::new(NatsToken::new("workspace").unwrap(), "session").unwrap(),
        attempt: "attempt".into(),
        execution_subject: "supervisor".into(),
        start_digest: [1; 32],
        host_artifact_digest: [2; 32],
        supervisor_artifact_digest: [3; 32],
        product_artifact_digest: [4; 32],
        adapter_artifact_digest: [5; 32],
        supervisor_key: supervisor.verifying_key(),
        confirmation_key: confirmation.verifying_key(),
    };
    (launch, supervisor, confirmation)
}

fn configuration() -> ReadyConfiguration<'static> {
    ReadyConfiguration {
        plan_digest: &[6; 32],
        extension_id: "runtime",
        version: "1",
        definition_digest: &[7; 32],
        configuration_digest: &[8; 32],
        effective_runtime_digest: &[9; 32],
    }
}

fn sign(challenge: &ReadyChallenge, supervisor: &SigningKey, confirmation: &SigningKey) -> ReadySignatures {
    ReadySignatures {
        supervisor: supervisor.sign(&challenge.supervisor_message()),
        confirmation: confirmation.sign(&challenge.confirmation_message()),
    }
}

#[test]
fn v1_supervisor_and_confirmation_messages_match_independent_wire_vector() {
    // Public verification keys from RFC 8032 section 7.1.
    let public = |value: &str| VerifyingKey::from_bytes(&hex::decode(value).unwrap().try_into().unwrap()).unwrap();
    let (mut launch, _, _) = launch();
    launch.tenant = TenantAccount::parse("AD6FDTMOMIMKDI4NUR7NAARQ6BMAQFXNCO5DGA5MLXVZCFKISCACKYUO").unwrap();
    launch.supervisor_key = public("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
    launch.confirmation_key = public("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c");
    let challenge = launch.challenge(configuration()).unwrap();
    let digest = hex::decode("1deb2dc92e0185b687b19c4612fae46be0b1ddc32e41c3c10060e5eaf7a5cb3c").unwrap();
    assert_eq!(
        challenge.supervisor_message(),
        [b"trogonai.ready.supervisor.v1\0".as_slice(), &digest].concat()
    );
    assert_eq!(
        challenge.confirmation_message(),
        [b"trogonai.ready.confirmation.v1\0".as_slice(), &digest].concat()
    );
}

#[test]
fn proof_is_bound_to_each_launch_and_configuration_field() {
    for change in 0..18 {
        let (mut launch, supervisor, confirmation) = launch();
        let challenge = launch.challenge(configuration()).unwrap();
        let bytes = challenge.seal(sign(&challenge, &supervisor, &confirmation)).unwrap();
        let mut config = configuration();
        match change {
            0 => launch.tenant = tenant(),
            1 => launch.key = SessionKey::new(NatsToken::new("other").unwrap(), "session").unwrap(),
            2 => launch.key = SessionKey::new(launch.key.namespace().clone(), "other").unwrap(),
            3 => launch.attempt = "replacement".into(),
            4 => launch.execution_subject = "other".into(),
            5 => launch.start_digest[0] ^= 1,
            6 => launch.host_artifact_digest[0] ^= 1,
            7 => launch.supervisor_artifact_digest[0] ^= 1,
            8 => launch.product_artifact_digest[0] ^= 1,
            9 => launch.adapter_artifact_digest[0] ^= 1,
            10 => launch.supervisor_key = SigningKey::generate(&mut OsRng).verifying_key(),
            11 => launch.confirmation_key = SigningKey::generate(&mut OsRng).verifying_key(),
            12 => config.plan_digest = &[0; 32],
            13 => config.extension_id = "other",
            14 => config.version = "2",
            15 => config.definition_digest = &[0; 32],
            16 => config.configuration_digest = &[0; 32],
            _ => config.effective_runtime_digest = &[0; 32],
        }
        assert!(
            launch.challenge(config).unwrap().verify(&bytes).is_err(),
            "change {change}"
        );
    }
}

#[test]
fn both_roles_require_distinct_strong_keys_and_exact_signatures() {
    let (mut launch, supervisor, confirmation) = launch();
    let challenge = launch.challenge(configuration()).unwrap();
    let bytes = challenge.seal(sign(&challenge, &supervisor, &confirmation)).unwrap();
    assert!(challenge.seal(sign(&challenge, &confirmation, &supervisor)).is_err());
    assert!(challenge.seal(sign(&challenge, &supervisor, &supervisor)).is_err());
    for index in [0, 64] {
        let mut changed = bytes.clone();
        changed[index] ^= 1;
        assert!(challenge.verify(&changed).is_err());
    }
    assert!(challenge.verify(&bytes[..127]).is_err());
    assert!(challenge.verify(&[bytes, vec![0]].concat()).is_err());
    launch.confirmation_key = launch.supervisor_key;
    assert!(launch.challenge(configuration()).is_err());
    launch.confirmation_key = VerifyingKey::from_bytes(&[0; 32]).unwrap();
    assert!(launch.challenge(configuration()).is_err());
    launch.confirmation_key = confirmation.verifying_key();
    launch.execution_subject.clear();
    assert!(launch.challenge(configuration()).is_err());
}

#[tokio::test]
async fn signed_object_round_trip_and_integrity_alone_cannot_prove_possession() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    js.create_object_store(Config {
        bucket: "READY".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let (launch, supervisor, confirmation) = launch();
    let account = &launch.tenant;
    let key = &launch.key;
    let attempt = launch.attempt.as_str();
    let writer = JetStreamReadyEvidencePublisher::bind(
        &js,
        ClaimBucket::new("READY").unwrap(),
        account.clone(),
        key.namespace().clone(),
    )
    .await
    .unwrap();
    let reader = JetStreamReadyEvidenceReader::bind(
        &js,
        ClaimBucket::new("READY").unwrap(),
        account.clone(),
        key.namespace().clone(),
    )
    .await
    .unwrap();
    let challenge = launch.challenge(configuration()).unwrap();
    let mut bytes = challenge.seal(sign(&challenge, &supervisor, &confirmation)).unwrap();
    let expected = format!(
        r#"{{"crv":"Ed25519","kty":"OKP","x":"{}"}}"#,
        URL_SAFE_NO_PAD.encode(confirmation.verifying_key().as_bytes())
    );
    let thumbprint = URL_SAFE_NO_PAD.encode(Sha256::digest(expected));
    for valid in [true, false] {
        let claim = writer.publish(account, key, attempt, &bytes).await.unwrap();
        let stored = read_attestation(
            &reader,
            account,
            key,
            attempt,
            &claim.storage_ref,
            ATTESTATION_TIMEOUT,
            |body| claim.digest.value == Sha256::digest(body).as_slice(),
        )
        .await
        .unwrap();
        let proof = launch.challenge(configuration()).unwrap();
        if valid {
            assert_eq!(proof.verify(&stored).unwrap(), thumbprint);
        } else {
            assert!(matches!(proof.verify(&stored), Err(Attestation)));
        }
        bytes[64] ^= 1;
    }
}

pub(crate) struct NoLaunch;
pub(crate) struct Lease {
    live: watch::Receiver<bool>,
    deadline: Instant,
}

impl ReadyLaunchAuthority for NoLaunch {
    type Lease = Lease;

    async fn authorize(
        &self,
        _: &TenantAccount,
        _: &SessionKey,
        _: &str,
    ) -> Result<Option<(ReadyLaunch, Lease)>, SessionRouteError> {
        Ok(None)
    }
}

impl SessionAdmissionLease for Lease {
    type Error = std::io::Error;

    fn require_live(&self) -> Result<(), Self::Error> {
        if *self.live.borrow() {
            Ok(())
        } else {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
    }

    fn deadline(&self) -> Instant {
        self.deadline
    }

    async fn withdrawn(&self) {
        let mut live = self.live.clone();
        let _ = live.wait_for(|active| !active).await;
    }
}

#[tokio::test]
async fn launch_withdrawal_cancels_blocked_lookup_and_rejects_racing_success() {
    for pending in [false, true] {
        let (tx, live) = watch::channel(true);
        let mut lease = Lease {
            live,
            deadline: Instant::now(),
        };
        assert!(while_live(&lease, async { Ok(()) }).await.is_err());
        lease.deadline += Duration::from_secs(30);
        while_live(&lease, async { Ok(()) }).await.unwrap();
        let lookup = while_live(&lease, async {
            tx.send_replace(false);
            if pending {
                std::future::pending::<()>().await;
            }
            Ok(())
        });
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), lookup).await.unwrap(),
            Err(Attestation)
        ));
        assert!(while_live(&lease, async { Ok(()) }).await.is_err());
    }
}
