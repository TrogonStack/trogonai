use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::*;

const TEST_CA_PEM: &[u8] = include_bytes!("fixtures/ca.pem");

#[derive(Clone, Default)]
struct StaticResolver {
    addresses: Vec<SocketAddr>,
    calls: Arc<AtomicUsize>,
}

impl DnsResolver for StaticResolver {
    type Error = std::io::Error;

    async fn resolve(&self, _host: &str, _port: u16) -> Result<Vec<SocketAddr>, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.addresses.clone())
    }
}

#[test]
fn endpoint_requires_https_without_user_info_query_or_fragment() {
    assert!(matches!(
        OpenBaoEndpoint::parse("http://openbao.example.com"),
        Err(OpenBaoTransportError::InsecureScheme)
    ));
    assert!(matches!(
        OpenBaoEndpoint::parse("https://user:pass@openbao.example.com"),
        Err(OpenBaoTransportError::EndpointCredentials)
    ));
    assert!(matches!(
        OpenBaoEndpoint::parse("https://openbao.example.com?namespace=other"),
        Err(OpenBaoTransportError::EndpointQueryOrFragment)
    ));
    let endpoint = OpenBaoEndpoint::parse("https://openbao.example.com/proxy/team").expect("endpoint");
    assert_eq!(endpoint.host(), "openbao.example.com");
    assert_eq!(endpoint.port(), 443);
    assert_eq!(endpoint.base_url().path(), "/proxy/team");
}

#[test]
fn trust_roots_require_nonempty_valid_certificates() {
    assert!(matches!(
        TrustRoots::from_certificates(Vec::<Vec<u8>>::new()),
        Err(OpenBaoTransportError::EmptyTrustRoots)
    ));
    assert!(matches!(
        TrustRoots::from_certificates([b"not a certificate".to_vec()]),
        Err(OpenBaoTransportError::InvalidTrustRoot)
    ));
    let roots = TrustRoots::from_certificates([TEST_CA_PEM.to_vec()]).expect("roots");
    assert_eq!(roots.len(), 1);
}

#[test]
fn client_identity_rejects_invalid_pem() {
    assert!(matches!(
        ClientIdentity::from_pem(b"not a certificate".to_vec()),
        Err(OpenBaoTransportError::InvalidClientIdentity)
    ));
}

#[test]
fn public_egress_rejects_loopback_private_and_metadata_addresses() {
    for address in ["127.0.0.1", "10.0.0.8", "169.254.169.254", "192.168.1.4"] {
        let destination = OpenBaoDestination::new(
            "openbao.example.com",
            443,
            vec![address.parse::<IpAddr>().expect("address")],
        )
        .expect("destination");
        assert!(matches!(
            PublicEgress.authorize(&destination),
            Err(EgressDenialError::AddressNotAllowed(_))
        ));
    }
}

#[test]
fn declared_egress_requires_the_exact_registered_destination() {
    let destination = OpenBaoDestination::new(
        "openbao.example.com",
        443,
        vec!["10.0.0.8".parse::<IpAddr>().expect("address")],
    )
    .expect("destination");
    let denied = DeclaredEgress::new("openbao.example.com", 443);
    assert!(matches!(
        denied.authorize(&destination),
        Err(EgressDenialError::AddressNotAllowed(_))
    ));
    let allowed = DeclaredEgress::new("openbao.example.com", 443).allow_non_public();
    assert_eq!(allowed.authorize(&destination), Ok(()));

    let other = OpenBaoDestination::new(
        "other.example.com",
        443,
        vec!["10.0.0.8".parse::<IpAddr>().expect("address")],
    )
    .expect("destination");
    assert_eq!(allowed.authorize(&other), Err(EgressDenialError::NotDeclared));
}

#[test]
fn declared_egress_never_allows_metadata_or_loopback() {
    for address in ["127.0.0.1", "169.254.169.254"] {
        let destination = OpenBaoDestination::new(
            "openbao.example.com",
            443,
            vec![address.parse::<IpAddr>().expect("address")],
        )
        .expect("destination");
        let egress = DeclaredEgress::new("openbao.example.com", 443).allow_non_public();
        assert!(matches!(
            egress.authorize(&destination),
            Err(EgressDenialError::AddressNotAllowed(_))
        ));
    }
}

#[tokio::test]
async fn client_resolves_once_and_refuses_a_different_origin() {
    let endpoint = OpenBaoEndpoint::parse("https://openbao.example.com").expect("endpoint");
    let roots = TrustRoots::from_certificates([TEST_CA_PEM.to_vec()]).expect("roots");
    let resolver = StaticResolver {
        addresses: vec!["93.184.216.34:443".parse().expect("address")],
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let calls = resolver.calls.clone();
    let client = OpenBaoHttpClient::connect(
        &endpoint,
        roots,
        Arc::new(PublicEgress),
        resolver,
        None,
        Duration::from_secs(1),
    )
    .await
    .expect("client");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(client.origin(), ("https", "openbao.example.com", 443));

    let request = Request::new(
        reqwest::Method::GET,
        Url::parse("https://other.example.com/v1/sys/health").expect("url"),
    );
    assert!(matches!(
        client.execute(request).await,
        Err(OpenBaoTransportError::OriginMismatch)
    ));
}

#[tokio::test]
async fn client_refuses_a_destination_that_egress_rejects() {
    let endpoint = OpenBaoEndpoint::parse("https://openbao.example.com").expect("endpoint");
    let roots = TrustRoots::from_certificates([TEST_CA_PEM.to_vec()]).expect("roots");
    let resolver = StaticResolver {
        addresses: vec!["127.0.0.1:443".parse().expect("address")],
        calls: Arc::new(AtomicUsize::new(0)),
    };
    assert!(matches!(
        OpenBaoHttpClient::connect(
            &endpoint,
            roots,
            Arc::new(PublicEgress),
            resolver,
            None,
            Duration::from_secs(1),
        )
        .await,
        Err(OpenBaoTransportError::Egress(EgressDenialError::AddressNotAllowed(_)))
    ));
}
