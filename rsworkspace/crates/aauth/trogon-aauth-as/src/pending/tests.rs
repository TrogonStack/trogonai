use trogon_identity_types::aauth::{AgentClaims, Cnf, ResourceClaims};

use super::*;
use crate::request::BindingAgent;
use crate::trust::{PsIssuer, TrustBasisRecord, TrustedIssuer};
use crate::verify::VerifiedRequest;

fn verified_request() -> VerifiedRequest {
    let agent = AgentClaims {
        iss: "https://ap.example".into(),
        sub: "aauth:asst@agent.example".into(),
        jti: "agent-jti".into(),
        iat: 0,
        exp: 1000,
        dwk: "aauth-agent.json".into(),
        cnf: Cnf::public(serde_json::json!({"kty": "EC", "crv": "P-256", "x": "AAA", "y": "BBB"}))
            .expect("test fixture is a public jwk"),
        ps: None,
    };
    let resource = ResourceClaims {
        iss: "https://resource.example".into(),
        aud: "https://as.example".into(),
        jti: "resource-jti".into(),
        iat: 0,
        exp: 1000,
        dwk: "aauth-resource.json".into(),
        agent: agent.sub.clone(),
        agent_jkt: "jkt-1".into(),
        scope: "documents:read".into(),
        mission: None,
    };
    let binding = BindingAgent {
        agent: agent.sub.clone(),
        agent_jkt: "jkt-1".into(),
    };
    VerifiedRequest {
        resource_claims: resource,
        agent_claims: agent,
        subagent_claims: None,
        upstream: None,
        binding,
    }
}

#[test]
fn store_insert_then_take_returns_entry_once() {
    let store = PendingRequestStore::new();
    let id = PendingRequestId::new("pending-1");
    let trust = TrustedIssuer::new(
        PsIssuer::new("https://ps.example").unwrap(),
        TrustBasisRecord::PreEstablished,
    );
    store.insert(
        id.clone(),
        PendingRequest {
            verified: verified_request(),
            trust,
        },
        0,
    );

    let taken = store.take(&id);
    assert!(taken.is_some());
    assert_eq!(taken.unwrap().verified.resource_claims.scope, "documents:read");

    assert!(store.take(&id).is_none());
}

#[test]
fn store_take_missing_id_returns_none() {
    let store = PendingRequestStore::new();
    let id = PendingRequestId::new("does-not-exist");
    assert!(store.take(&id).is_none());
}

#[test]
fn pending_request_id_round_trips_as_str() {
    let id = PendingRequestId::new("abc-123");
    assert_eq!(id.as_str(), "abc-123");
}

fn parked(store: &PendingRequestStore, id: &str, exp: i64, now: i64) -> PendingRequestId {
    let mut verified = verified_request();
    verified.agent_claims.exp = exp;
    verified.resource_claims.exp = exp;
    let trust = TrustedIssuer::new(
        PsIssuer::new("https://ps.example").unwrap(),
        TrustBasisRecord::PreEstablished,
    );
    let id = PendingRequestId::new(id);
    store.insert(id.clone(), PendingRequest { verified, trust }, now);
    id
}

#[test]
fn parking_a_request_drops_the_ones_whose_tokens_have_expired() {
    let store = PendingRequestStore::new();
    let expired = parked(&store, "expires-at-1000", 1000, 0);
    let live = parked(&store, "expires-at-5000", 5000, 0);

    let newest = parked(&store, "parked-at-2000", 9000, 2000);

    assert_eq!(store.len(), 2);
    assert!(store.take(&expired).is_none());
    assert!(store.take(&live).is_some());
    assert!(store.take(&newest).is_some());
}

#[test]
fn a_request_expires_with_the_first_of_its_tokens() {
    let mut verified = verified_request();
    verified.agent_claims.exp = 3000;
    verified.resource_claims.exp = 2000;

    assert_eq!(verified.expires_at(), 2000);
}

#[test]
fn a_request_expiring_at_the_moment_of_parking_is_dropped() {
    let store = PendingRequestStore::new();
    let expiring = parked(&store, "expires-at-2000", 2000, 0);

    parked(&store, "parked-at-2000", 9000, 2000);

    assert!(store.take(&expiring).is_none());
}
