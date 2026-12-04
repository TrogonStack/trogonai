use anyhow::Result;
use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use trogon_sandbox_actor_agent::ControlDisk;

pub(crate) struct LeaseCredentials {
    pub(crate) disk: ControlDisk,
    pub(crate) client: reqwest::Identity,
    pub(crate) root: reqwest::Certificate,
}

impl LeaseCredentials {
    pub(crate) fn generate() -> Result<Self> {
        let key = KeyPair::generate()?;
        let mut ca = CertificateParams::default();
        ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        ca.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        let authority = ca.self_signed(&key)?;
        let issuer = Issuer::new(ca, key);
        let worker_key = KeyPair::generate()?;
        let mut worker = CertificateParams::new(Vec::<String>::new())?;
        worker.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        worker.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        let worker_cert = worker.signed_by(&worker_key, &issuer)?;
        let identity_pem = format!("{}{}", worker_cert.pem(), worker_key.serialize_pem());
        let guest_key = KeyPair::generate()?;
        let mut guest = CertificateParams::new(vec!["127.0.0.1".into()])?;
        guest.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        guest.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        let server = guest.signed_by(&guest_key, &issuer)?;
        Ok(Self {
            root: reqwest::Certificate::from_der(authority.der())?,
            client: reqwest::Identity::from_pem(identity_pem.as_bytes())?,
            disk: ControlDisk {
                worker_ca: authority.der().to_vec(),
                guest_cert: server.der().to_vec(),
                guest_pkcs8: guest_key.serialize_der(),
            },
        })
    }
}
