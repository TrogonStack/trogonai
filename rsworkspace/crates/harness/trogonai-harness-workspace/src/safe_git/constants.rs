/// What every git the runtime runs on its own starts with.
pub const REPOSITORY_PROGRAMS_OFF: &[&str] = &[
    "--no-pager",
    "--no-optional-locks",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "log.showSignature=false",
    // A repository's `format.pretty` can ask for `%G?` and so verify a
    // signature even with `log.showSignature` off, which runs whichever
    // verifier its config names. Every verifier git can pick is pinned here.
    "-c",
    "gpg.program=/usr/bin/false",
    "-c",
    "gpg.openpgp.program=/usr/bin/false",
    "-c",
    "gpg.ssh.program=/usr/bin/false",
    "-c",
    "gpg.x509.program=/usr/bin/false",
];

/// Config scopes a filter driver is trusted from.
///
/// The user's own and the machine's config are not repository content, which
/// is what keeps a globally installed driver such as Git LFS working.
pub(super) const TRUSTED_SCOPES: &[&str] = &["global", "system"];

pub(super) const FILTER_KEY_PREFIX: &str = "filter.";

pub(super) const DRIVER_VARIABLES: &[&str] = &["clean", "smudge", "process"];

/// What a `git clone` of content nobody has read yet must not be allowed to
/// do before anything about it is inspected: run a hook or query an
/// fsmonitor the user's own config points at, or move data over a transport
/// nobody chose for this clone.
///
/// A clone's destination holds no repository yet, so there is nothing of its
/// own to override by name the way [`RepositoryFilters`] does for an
/// existing one; every switch here is fixed, the same way
/// [`REPOSITORY_PROGRAMS_OFF`] is. `protocol.allow=never` closes every
/// transport, including the helper schemes such as `ext::`, and the two
/// lines after it open back up exactly the two a [`CloneUrl`] is ever built
/// from.
pub const CLONE_PROGRAMS_OFF: &[&str] = &[
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "protocol.allow=never",
    "-c",
    "protocol.https.allow=always",
    "-c",
    "protocol.ssh.allow=always",
];
