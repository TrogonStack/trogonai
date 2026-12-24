/// Directories, and runs of them, that hold credentials wherever they sit.
pub(super) const CREDENTIAL_LOCATIONS: &[&[&str]] = &[
    &[".ssh"],
    &[".aws"],
    &[".gnupg"],
    &[".kube"],
    &[".azure"],
    &[".password-store"],
    &[".config", "gh"],
    &[".config", "gcloud"],
    &[".docker", "config.json"],
    &["Library", "Keychains"],
    &[".cargo", "credentials.toml"],
];

/// Files that hold credentials, by name.
pub(super) const CREDENTIAL_FILES: &[&str] = &[".env", ".netrc", ".git-credentials", ".npmrc", ".pypirc", ".pgpass"];

/// What follows `.env.` in a file that only shows the shape of one.
pub(super) const TEMPLATE_SUFFIXES: &[&str] = &["example", "sample", "template", "dist"];
