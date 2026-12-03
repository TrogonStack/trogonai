use super::TenantHostMountPolicy;
use crate::host_mount_path::HostMountPath;

fn path_prefix_matches(prefix: &str, path: &str) -> bool {
    let policy = TenantHostMountPolicy {
        path_prefixes: vec![prefix.to_owned()],
    };
    HostMountPath::new(path).is_ok_and(|path| policy.permits(path))
}

#[test]
fn path_prefix_matches_exact_match() {
    assert!(path_prefix_matches("/srv/workspaces", "/srv/workspaces"));
}

#[test]
fn path_prefix_matches_child_path() {
    assert!(path_prefix_matches("/srv/workspaces", "/srv/workspaces/acme/repo"));
}

#[test]
fn path_prefix_matches_boundary_miss() {
    assert!(!path_prefix_matches("/foo", "/foobar"));
}

#[test]
fn path_prefix_matches_empty_prefix_false() {
    assert!(!path_prefix_matches("", "/srv/workspaces"));
}

#[test]
fn path_prefix_matches_empty_path_false() {
    assert!(!path_prefix_matches("/srv/workspaces", ""));
}

#[test]
fn path_prefix_matches_non_absolute_prefix_false() {
    assert!(!path_prefix_matches("srv/workspaces", "/srv/workspaces/repo"));
}

#[test]
fn root_prefix_only_grants_the_exact_root() {
    assert!(path_prefix_matches("/", "/"));
    assert!(!path_prefix_matches("/", "/srv/workspaces"));
}

#[test]
fn host_mount_path_requires_normalized_posix_spelling() {
    for path in ["repo", "//repo", "/repo/", "/repo/.", "/repo/..", "/re\0po"] {
        assert!(HostMountPath::new(path).is_err(), "{path:?}");
    }
    assert!(HostMountPath::new("/srv/workspaces/my répo").is_ok());
}
