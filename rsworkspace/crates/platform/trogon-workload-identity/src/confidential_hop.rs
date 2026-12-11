use std::time::SystemTime;

use tokio::time::Instant;

use crate::PeerEvidence;

/// How the token reached the verifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HopKind {
    MutualTls,
    UnixSocket,
    NatsTls,
}

impl HopKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MutualTls => "mutual_tls",
            Self::UnixSocket => "unix_socket",
            Self::NatsTls => "nats_tls",
        }
    }
}

/// Proof that a JWT-SVID arrived over a confidential hop. A JWT-SVID is a
/// bearer token, so [`crate::JwtSvidVerifier::verify`] takes one of these with
/// every token. The constructors are an authenticated mutual-TLS peer, a local
/// Unix domain socket peer, and a NATS server that requires TLS of every client;
/// there is no way to assert confidentiality without one of them.
#[derive(Debug, Clone)]
pub struct ConfidentialHop(Hop);

#[derive(Debug, Clone)]
enum Hop {
    MutualTls(PeerEvidence),
    #[cfg(unix)]
    UnixSocket {
        uid: u32,
        pid: Option<i32>,
    },
    NatsTls,
}

impl ConfidentialHop {
    /// The token arrived over a TLS connection whose client certificate chain
    /// was authenticated by [`crate::MaterialLease::peer_evidence_from_certificates`].
    /// The hop is refused once that evidence expires.
    pub fn mutual_tls(peer: &PeerEvidence) -> Self {
        Self(Hop::MutualTls(peer.clone()))
    }

    /// The token arrived over a connected local Unix domain socket, the one
    /// accepted exception to the confidential-hop rule. The peer credentials are
    /// read from the kernel, so a stream that cannot report them is refused.
    #[cfg(unix)]
    pub fn unix_socket(stream: &tokio::net::UnixStream) -> std::io::Result<Self> {
        let credentials = stream.peer_cred()?;
        Ok(Self(Hop::UnixSocket {
            uid: credentials.uid(),
            pid: credentials.pid(),
        }))
    }

    /// The token arrived in a NATS message, and the server the receiver is
    /// connected to advertised `tls_required` in its `INFO`.
    ///
    /// NATS is a layer-7 intermediary that terminates TLS, the hop ADR#0098
    /// allows a JWT-SVID on, provided every network hop is confidential. A
    /// server that requires TLS refuses every plaintext client on its listener,
    /// so the publisher's leg is TLS as well as the receiver's. Pass
    /// `async_nats::ServerInfo::tls_required` of the connection the message came
    /// in on; `None` when the server does not require TLS, so the token cannot be
    /// verified at all. Deployments must keep TLS required on every NATS listener
    /// (ADR#0081) for this hop to hold.
    pub fn nats_tls_required(server_requires_tls: bool) -> Option<Self> {
        server_requires_tls.then_some(Self(Hop::NatsTls))
    }

    pub fn kind(&self) -> HopKind {
        match &self.0 {
            Hop::MutualTls(_) => HopKind::MutualTls,
            #[cfg(unix)]
            Hop::UnixSocket { .. } => HopKind::UnixSocket,
            Hop::NatsTls => HopKind::NatsTls,
        }
    }

    /// The authenticated mutual-TLS peer, when that is the hop kind.
    pub fn peer_evidence(&self) -> Option<&PeerEvidence> {
        match &self.0 {
            Hop::MutualTls(peer) => Some(peer),
            #[cfg(unix)]
            Hop::UnixSocket { .. } => None,
            Hop::NatsTls => None,
        }
    }

    /// The kernel-reported `(uid, pid)` of a Unix socket peer.
    #[cfg(unix)]
    pub fn unix_peer(&self) -> Option<(u32, Option<i32>)> {
        match &self.0 {
            Hop::UnixSocket { uid, pid } => Some((*uid, *pid)),
            Hop::MutualTls(_) | Hop::NatsTls => None,
        }
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.peer_evidence().map(PeerEvidence::deadline)
    }

    pub(crate) fn expires_at(&self) -> Option<SystemTime> {
        self.peer_evidence().map(PeerEvidence::expires_at)
    }
}
