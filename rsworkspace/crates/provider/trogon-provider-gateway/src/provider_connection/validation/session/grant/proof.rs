use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest as _, Sha256};

use super::{GrantError, PrimaryGrantTicket, PrimaryInvocation};

/// The audience is length-prefixed. UUIDs and digests use their fixed-width binary encodings.
pub(super) fn message(ticket: &PrimaryGrantTicket, invocation: &PrimaryInvocation<'_>) -> Vec<u8> {
    let audience = ticket.audience.as_str().as_bytes();
    let body_digest: [u8; 32] = Sha256::digest(invocation.body).into();
    [
        b"trogonai.model-access.request.v1\0PRIMARY\0OPENAI_RESPONSES\0POST\0/v1/responses\0streaming\0".as_slice(),
        ticket.id.as_bytes(),
        &(audience.len() as u64).to_be_bytes(),
        audience,
        &ticket.ready_digest,
        &ticket.selection_digest,
        &ticket.route_digest,
        invocation.id.as_bytes(),
        &body_digest,
    ]
    .concat()
}

pub(super) fn verify(
    ticket: &PrimaryGrantTicket,
    invocation: &PrimaryInvocation<'_>,
    key: &VerifyingKey,
    signature: &Signature,
) -> Result<(), GrantError> {
    key.verify_strict(&message(ticket, invocation), signature)
        .map_err(|_| GrantError::Proof)
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer, SigningKey};
    use rand_core::OsRng;
    use sha2::{Digest as _, Sha256};
    use trogon_nats::NatsToken;
    use uuid::Uuid;

    use super::{GrantError, PrimaryGrantTicket, PrimaryInvocation, message, verify};

    fn fixture() -> (PrimaryGrantTicket, PrimaryInvocation<'static>) {
        (
            PrimaryGrantTicket {
                id: Uuid::from_bytes([1; 16]),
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

        for change in 0..8 {
            let (mut ticket, mut invocation) = fixture();
            match change {
                0 => ticket.id = Uuid::from_bytes([6; 16]),
                1 => ticket.audience = NatsToken::new("another").unwrap(),
                2 => ticket.ready_digest[0] ^= 1,
                3 => ticket.selection_digest[0] ^= 1,
                4 => ticket.route_digest[0] ^= 1,
                5 => invocation.id = Uuid::from_bytes([6; 16]),
                6 => invocation.body = br#"{"stream":false}"#,
                _ => invocation.body = br#"{"stream": true}"#,
            }
            assert!(
                matches!(verify(&ticket, &invocation, &key, &signature), Err(GrantError::Proof)),
                "change {change}"
            );
        }
    }
}
