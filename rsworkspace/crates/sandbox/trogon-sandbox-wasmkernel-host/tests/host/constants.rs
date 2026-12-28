use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use trogon_sandbox_wasmkernel_protocol::RequestId;

pub(crate) const RUN: RequestId = RequestId::new(1);
pub(crate) const OTHER: RequestId = RequestId::new(2);
/// The folder of the operator's kernel set, under the name wasmkernel's own tests use.
pub(crate) const KERNELS_ENV_VAR: &str = "WASMKERNEL_TEST_SET";
/// The digest of nothing the tests write.
pub(crate) const OTHER_DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
/// gitlab.com's SSH server, which sends its banner before the client says anything.
pub(crate) const SSH_SERVER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(172, 65, 251, 78)), 22);
/// Answers any HTTP request.
pub(crate) const HTTP_SERVER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 80);
