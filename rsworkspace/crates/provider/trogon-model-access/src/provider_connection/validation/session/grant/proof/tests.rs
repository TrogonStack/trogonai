use super::super::PersonalProtocol;
use ed25519_dalek::{Signer, SigningKey};
use rand_core::OsRng;
use sha2::{Digest as _, Sha256};
use trogon_nats::NatsToken;
use uuid::Uuid;

use super::{GrantError, PrimaryGrantTicket, PrimaryInvocation, PrimaryTarget, message, verify};

fn fixture() -> (PrimaryGrantTicket, PrimaryInvocation<'static>) {
    (
        PrimaryGrantTicket {
            target: PrimaryTarget::Responses,
            id: Uuid::from_bytes([1; 16]),
            // This literal is part of the independent signature test vectors.
            audience: NatsToken::new("gateway").unwrap(),
            ready_digest: [2; 32],
            selection_digest: [3; 32],
            route_digest: [4; 32],
        },
        PrimaryInvocation {
            id: Uuid::from_bytes([5; 16]),
            body: br#"{"stream":true}"#,
        },
    )
}

#[test]
fn primary_responses_v1_matches_independent_wire_vector() {
    let (ticket, invocation) = fixture();
    assert_eq!(
        hex::encode(Sha256::digest(message(&ticket, &invocation))),
        "0ea43323816afa0f8a05f2360630969a9aa53a178dca2a6968b0840a3edbebd2"
    );
}

#[test]
fn converse_proof_binds_the_model_uri_and_non_streaming_profile() {
    let (mut ticket, invocation) = fixture();
    ticket.target = PrimaryTarget::Converse(
        "https://bedrock-runtime.us-east-1.amazonaws.com/model/amazon.nova-micro-v1%3A0/converse"
            .parse()
            .unwrap(),
    );
    assert_eq!(
        hex::encode(Sha256::digest(message(&ticket, &invocation))),
        "f2c5704f54d1f79ea4448f15de98f8c85b4f1e3e09f06d07d2ca98334ccd9361"
    );
}

#[test]
fn proof_binds_the_grant_ready_route_invocation_and_exact_request_bytes() {
    let (ticket, invocation) = fixture();
    let signer = SigningKey::generate(&mut OsRng);
    let signature = signer.sign(&message(&ticket, &invocation));
    let key = signer.verifying_key();
    verify(&ticket, &invocation, &key, &signature).unwrap();
    let other = SigningKey::generate(&mut OsRng).verifying_key();
    assert!(matches!(
        verify(&ticket, &invocation, &other, &signature),
        Err(GrantError::Proof)
    ));

    for change in 0..11 {
        let (mut ticket, mut invocation) = fixture();
        match change {
            0 => ticket.id = Uuid::from_bytes([6; 16]),
            1 => ticket.audience = NatsToken::new("another").unwrap(),
            2 => ticket.ready_digest[0] ^= 1,
            3 => ticket.selection_digest[0] ^= 1,
            4 => ticket.route_digest[0] ^= 1,
            5 => invocation.id = Uuid::from_bytes([6; 16]),
            6 => invocation.body = br#"{"stream":false}"#,
            7 => {
                ticket.target = PrimaryTarget::Converse(
                    "https://bedrock-runtime.us-east-1.amazonaws.com/model/amazon.nova-micro-v1%3A0/converse"
                        .parse()
                        .unwrap(),
                )
            }
            8 => ticket.target = PrimaryTarget::OAuth(super::super::PersonalProtocol::Responses),
            9 => ticket.target = PrimaryTarget::OAuth(super::super::PersonalProtocol::Messages),
            _ => invocation.body = br#"{"stream": true}"#,
        }
        assert!(
            matches!(verify(&ticket, &invocation, &key, &signature), Err(GrantError::Proof)),
            "change {change}"
        );
    }
}

#[test]
fn oauth_signature_pins_streaming_even_with_unchanged_body() {
    let (mut ticket, invocation) = fixture();
    let signer = SigningKey::generate(&mut OsRng);
    let key = signer.verifying_key();
    for protocol in [PersonalProtocol::Messages, PersonalProtocol::Responses] {
        ticket.target = PrimaryTarget::OAuthStream(protocol);
        let signature = signer.sign(&message(&ticket, &invocation));
        verify(&ticket, &invocation, &key, &signature).unwrap();
        for other in [PrimaryTarget::OAuth(protocol), PrimaryTarget::Responses] {
            ticket.target = other;
            assert!(matches!(
                verify(&ticket, &invocation, &key, &signature),
                Err(GrantError::Proof)
            ));
        }
    }
}
