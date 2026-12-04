use native_host::http::NativeHttpTransport;

fn main() {
    let transport = NativeHttpTransport::new();
    assert!(!transport.uses_pool());
}
