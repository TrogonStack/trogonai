use super::has_scope_prefix;

const PREFIX: &str = "trogon-sandbox-live:mine-";

#[test]
fn a_tag_docker_lists_as_given_is_this_scopes() {
    assert!(has_scope_prefix("trogon-sandbox-live:mine-1", PREFIX));
}

#[test]
fn a_tag_podman_qualifies_is_this_scopes() {
    assert!(has_scope_prefix("docker.io/library/trogon-sandbox-live:mine-1", PREFIX));
}

#[test]
fn a_look_alike_is_left_alone() {
    for reference in [
        "ghcr.io/library/trogon-sandbox-live:mine-1",
        "localhost/trogon-sandbox-live:mine-1",
        "registry.example.com/docker.io/library/trogon-sandbox-live:mine-1",
        "docker.io/acme/trogon-sandbox-live:mine-1",
        "docker.io/library/acme/trogon-sandbox-live:mine-1",
        "acme/trogon-sandbox-live:mine-1",
        "docker.io/library/trogon-sandbox-live:theirs-1",
        "docker.io/library/trogon-sandbox-live-copy:mine-1",
    ] {
        assert!(!has_scope_prefix(reference, PREFIX), "{reference}");
    }
}
