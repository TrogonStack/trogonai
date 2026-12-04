/// The bytes the scripted release host serves as the archive.
pub const ARCHIVE: &[u8] = b"trogonai-release-archive";

/// The version the scripted release host publishes.
pub const PUBLISHED_VERSION: &str = "0.2.11";

/// What unpacking the scripted archive produces, unless a test says otherwise.
pub const NEWER_BINARY: &str = "the newer trogonai";

/// What is already installed on every fixture machine.
pub const OLDER_BINARY: &str = "the older trogonai";

/// Where the running runtime is, in every fixture.
pub const RUNNING_PATH: &str = "/usr/local/bin/trogonai";

/// The profile root an upgrade must never reach, and what is under it.
///
/// Sessions and settings are the two things a person loses for good if an
/// upgrade writes where it should not, so the fixture puts one of each on the
/// machine and every install test asserts they came through unchanged.
pub const USER_DATA: [(&str, &str); 3] = [
    ("/home/ada/.trogonai-agent/settings.json", r#"{"model":"rust/test1"}"#),
    (
        "/home/ada/.trogonai-agent/sessions/2026-01-01-one.jsonl",
        "{\"id\":\"one\"}\n",
    ),
    ("/home/ada/.trogonai-agent/auth.json", r#"{"gateway":"token"}"#),
];
