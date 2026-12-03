use oci_client::manifest::Platform;

use super::*;

fn entry(digest: char, platform: Option<(&str, &str)>) -> ImageIndexEntry {
    ImageIndexEntry {
        media_type: "application/vnd.oci.image.manifest.v1+json".into(),
        digest: format!("sha256:{}", digest.to_string().repeat(64)),
        size: 10,
        platform: platform.map(|(os, architecture)| Platform {
            architecture: architecture.into(),
            os: os.into(),
            os_version: None,
            os_features: None,
            variant: None,
            features: None,
        }),
        annotations: None,
        artifact_type: None,
    }
}

fn picked(platform: IndexPlatform, entries: &[ImageIndexEntry]) -> Option<String> {
    platform.select(entries).map(|entry| entry.digest.clone())
}

fn digest(c: char) -> Option<String> {
    Some(format!("sha256:{}", c.to_string().repeat(64)))
}

#[test]
fn wasm_skips_linux_and_takes_the_wasm_entry() {
    let entries = [
        entry('a', Some(("linux", "amd64"))),
        entry('b', Some(("wasip2", "wasm"))),
    ];
    assert_eq!(picked(IndexPlatform::Wasm, &entries), digest('b'));
    assert_eq!(picked(IndexPlatform::LinuxAmd64, &entries), digest('a'));
}

#[test]
fn wasm_prefers_wasip2_then_wasi_then_wasip1() {
    let entries = [
        entry('a', Some(("wasip1", "wasm"))),
        entry('b', Some(("wasi", "wasm"))),
        entry('c', Some(("wasip2", "wasm"))),
    ];
    assert_eq!(picked(IndexPlatform::Wasm, &entries), digest('c'));
    assert_eq!(picked(IndexPlatform::Wasm, &entries[..2]), digest('b'));
    assert_eq!(picked(IndexPlatform::Wasm, &entries[..1]), digest('a'));
}

#[test]
fn wasm_needs_the_wasm_architecture_and_a_wasi_os() {
    let entries = [
        entry('a', Some(("wasip2", "amd64"))),
        entry('b', Some(("linux", "wasm"))),
        entry('c', Some(("js", "wasm"))),
    ];
    assert_eq!(picked(IndexPlatform::Wasm, &entries), None);
}

#[test]
fn linux_never_takes_a_wasm_entry() {
    let entries = [entry('a', Some(("wasip2", "wasm")))];
    assert_eq!(picked(IndexPlatform::LinuxAmd64, &entries), None);
}

#[test]
fn a_sole_unplatformed_entry_serves_either_kind() {
    let entries = [entry('a', None)];
    assert_eq!(picked(IndexPlatform::Wasm, &entries), digest('a'));
    assert_eq!(picked(IndexPlatform::LinuxAmd64, &entries), digest('a'));
    let two = [entry('a', None), entry('b', None)];
    assert_eq!(picked(IndexPlatform::Wasm, &two), None);
}
