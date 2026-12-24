//! Installing extra roots for the process reaches transports and pools built
//! with the ordinary constructors. Its own test binary, so the process-wide
//! slot starts empty and no other test observes it.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/tls_peer.rs"]
mod tls_peer;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures_executor::block_on;
use trogonai_harness_host::{HttpRequest, HttpTransport};
use trogonai_harness_host_native::http::NativeHttpTransport;
use trogonai_harness_host_native::http_pool::HttpPool;
use trogonai_harness_host_native::tls_roots::{ExtraTlsRoots, install_process_extra_roots, process_extra_roots};

fn status(transport: &NativeHttpTransport, url: &str) -> Option<u16> {
    block_on(transport.send(HttpRequest::get(url.to_owned())))
        .ok()
        .map(|response| response.status)
}

#[test]
fn installed_process_roots_apply_to_default_transports_and_pools() {
    let peer = tls_peer::start("process-ca");
    let path = std::path::Path::new("/etc/example/process-ca.pem");

    assert!(process_extra_roots().is_none());
    assert_eq!(status(&NativeHttpTransport::new(), &peer.url), None);

    let roots = ExtraTlsRoots::from_pem(path, peer.ca_pem.as_bytes()).unwrap();
    install_process_extra_roots(roots.clone()).unwrap();
    assert!(install_process_extra_roots(roots).is_err());
    assert_eq!(process_extra_roots().unwrap().source(), path);

    assert_eq!(status(&NativeHttpTransport::new(), &peer.url), Some(200));
    let pooled = NativeHttpTransport::with_pool(Arc::new(HttpPool::new()));
    assert_eq!(status(&pooled, &peer.url), Some(200));
    assert_eq!(peer.answered.load(Ordering::SeqCst), 2);
}
