//! Unit tests.

use super::*;

#[test]
fn a_host_without_a_network_grant_supports_no_scheme() {
    assert!(!DeniedHttp.is_supported_scheme(&Scheme::HTTPS));
}

#[test]
fn active_embed_linkers_do_not_define_invocation_context() {
    let engine = engine().expect("engine");
    for mut linker in [
        core_linker(&engine).expect("core"),
        terminal_linker(&engine).expect("terminal"),
    ] {
        linker
            .instance("trogonstack:trogonai-invocation/invocation-context@0.1.0")
            .expect("invocation-context is not linked into the embed worlds");
    }
}
