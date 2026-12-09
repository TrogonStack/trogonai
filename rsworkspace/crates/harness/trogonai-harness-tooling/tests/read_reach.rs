#![allow(clippy::expect_used)]

//! Where a file read lands, for the tools that may look outside the workspace.

use std::path::Path;

use trogonai_harness_tooling::read_reach::ReadReach;
use trogonai_harness_workspace::{AccessScope, WorkspaceRoot};

fn reach(path: &str) -> ReadReach {
    let scope = AccessScope::primary_only(WorkspaceRoot::new("/w").expect("an absolute root"));
    ReadReach::of_path(&scope, Path::new(path))
}

#[test]
fn the_workspace_is_the_workspace() {
    assert_eq!(reach("/w/src/lib.rs"), ReadReach::Workspace);
}

#[test]
fn dependency_sources_count_as_the_workspace() {
    for path in [
        "/home/u/.cargo/registry/src/index/serde-1.0.0/src/lib.rs",
        "/usr/local/cargo/registry/src/index/serde-1.0.0/src/lib.rs",
        "/home/u/.cargo/git/checkouts/tokio-abc/src/lib.rs",
        "/home/u/.rustup/toolchains/stable/lib/rustlib/src/rust/library/core/src/lib.rs",
        "/srv/app/node_modules/react/index.js",
        "/usr/lib/python3/dist-packages/yaml/__init__.py",
        "/home/u/go/pkg/mod/golang.org/x/net@v0.1.0/http2/frame.go",
    ] {
        assert_eq!(reach(path), ReadReach::Workspace, "{path}");
    }
}

#[test]
fn the_rest_of_the_machine_is_outside() {
    for path in [
        "/etc/hosts",
        "/home/u/notes.txt",
        "/home/u/.cargo/config.toml",
        "/home/u",
    ] {
        assert_eq!(reach(path), ReadReach::Outside, "{path}");
    }
}

#[test]
fn credential_locations_are_secret_wherever_they_are() {
    for path in [
        "/home/u/.ssh/config",
        "/home/u/.ssh",
        "/home/u/.aws/credentials",
        "/home/u/.config/gh/hosts.yml",
        "/home/u/.docker/config.json",
        "/home/u/.cargo/credentials.toml",
        "/Users/u/Library/Keychains/login.keychain-db",
        "/home/u/.netrc",
        "/w/.env",
        "/w/.env.production",
        "/w/.ssh/id_ed25519",
    ] {
        assert_eq!(reach(path), ReadReach::Secret, "{path}");
    }
}

#[test]
fn a_dependency_name_does_not_launder_a_credential_location() {
    assert_eq!(reach("/home/u/.ssh/node_modules/id_rsa"), ReadReach::Secret);
}

#[test]
fn a_template_of_a_secrets_file_is_not_one() {
    assert_eq!(reach("/w/.env.example"), ReadReach::Workspace);
    assert_eq!(reach("/w/.env.sample"), ReadReach::Workspace);
}
