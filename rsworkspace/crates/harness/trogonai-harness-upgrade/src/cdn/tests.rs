use super::*;

#[test]
fn nothing_set_means_the_published_builds() {
    assert_eq!(CdnBase::resolve(None).as_str(), CDN_BASE);
    assert_eq!(CdnBase::default(), CdnBase::published());
}

#[test]
fn a_local_release_server_on_an_explicit_port_is_honoured() {
    for raw in ["http://127.0.0.1:43123", "HTTP://127.0.0.1:1"] {
        assert_eq!(CdnBase::resolve(Some(raw)).as_str(), raw, "should have accepted {raw}");
    }
}

#[test]
fn an_override_that_could_be_somebody_else_is_ignored() {
    for raw in [
        "https://127.0.0.1:43123",
        "http://127.0.0.1",
        "http://localhost:43123",
        "http://[::1]:43123",
        "http://evil.example.com:80",
        "http://user@127.0.0.1:8080",
        "http://127.0.0.1:8080/releases",
        "http://127.0.0.1:8080?x=1",
        "http://127.0.0.1:8080#f",
        "http://127.0.0.1:port",
        "http://127.0.0.1:0",
        "http://127.0.0.1:65536",
        "http://127.0.0.1:",
        "ht",
        "",
    ] {
        assert_eq!(
            CdnBase::resolve(Some(raw)).as_str(),
            CDN_BASE,
            "should have refused {raw}"
        );
    }
}

#[test]
fn every_platform_trogonai_publishes_for_resolves_to_its_documented_slug() {
    assert_eq!(platform_for("macos", "x86_64"), Some("macos-x86_64"));
    assert_eq!(platform_for("macos", "aarch64"), Some("macos-aarch64"));
    assert_eq!(platform_for("linux", "x86_64"), Some("linux-x86_64"));
    assert_eq!(platform_for("linux", "aarch64"), Some("linux-aarch64"));
}

#[test]
fn a_host_trogonai_publishes_no_build_for_has_no_slug() {
    for (os, arch) in [
        ("windows", "x86_64"),
        ("freebsd", "x86_64"),
        ("macos", "arm"),
        ("linux", "riscv64"),
        ("wasi", "wasm32"),
        ("", ""),
    ] {
        assert_eq!(platform_for(os, arch), None, "should publish nothing for {os}-{arch}");
    }
}

#[test]
fn the_running_build_carries_the_slug_its_host_maps_to() {
    assert_eq!(PLATFORM, platform_for(std::env::consts::OS, std::env::consts::ARCH));
}

#[test]
fn a_host_without_a_slug_still_resolves_the_published_origin() {
    assert_eq!(platform_for("windows", "x86_64"), None);
    assert_eq!(CdnBase::resolve(None).as_str(), CDN_BASE);
}

#[test]
fn a_published_asset_is_addressed_the_way_github_spells_a_component_tag() {
    assert_eq!(
        CdnBase::published().asset_url("trogonai-agent@v1.2.3", "trogonai-linux-x86_64.tar.gz"),
        "https://github.com/TrogonStack/trogonai/releases/download/trogonai-agent%40v1.2.3/trogonai-linux-x86_64.tar.gz"
    );
}

#[test]
fn a_loopback_asset_is_addressed_by_the_reference_as_written() {
    let base = CdnBase::from_override("http://127.0.0.1:43123").expect("a loopback origin");
    assert_eq!(
        base.asset_url("trogonai-agent@v1.2.3", "trogonai.tar.gz"),
        "http://127.0.0.1:43123/trogonai-agent@v1.2.3/trogonai.tar.gz"
    );
    assert_eq!(
        base.asset_url("dev/0123456789abcdef", "trogonai.tar.gz"),
        "http://127.0.0.1:43123/dev/0123456789abcdef/trogonai.tar.gz"
    );
}
