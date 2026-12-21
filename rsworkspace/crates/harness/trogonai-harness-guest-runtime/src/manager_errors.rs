use crate::bindings::trogonstack::trogonai::manager_services as wit;
pub(crate) fn bootstrap_error(
    e: wit::BootstrapError,
) -> trogonai_harness_session::subagent_control::SubagentBootstrapError {
    match e {
        wit::BootstrapError::OpenPathUnsafe => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
                trogonai_harness_session::log::SessionOpenError::PathUnsafe,
            )
        }
        wit::BootstrapError::OpenPermissionsUnsupported => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
                trogonai_harness_session::log::SessionOpenError::PermissionsUnsupported,
            )
        }
        wit::BootstrapError::OpenNotFound => trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::NotFound,
        ),
        wit::BootstrapError::OpenAlreadyExists => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
                trogonai_harness_session::log::SessionOpenError::AlreadyExists,
            )
        }
        wit::BootstrapError::OpenHostNotFound => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::NotFound,
                ),
            )
        }
        wit::BootstrapError::OpenHostAlreadyExists => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                ),
            )
        }
        wit::BootstrapError::OpenHostSymlink => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::Symlink,
                ),
            )
        }
        wit::BootstrapError::OpenHostWrongKind => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::WrongKind,
                ),
            )
        }
        wit::BootstrapError::OpenHostPermissionDenied => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                ),
            )
        }
        wit::BootstrapError::OpenHostLocksUnsupported => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                ),
            )
        }
        wit::BootstrapError::OpenHostPermissionsUnsupported => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                ),
            )
        }
        wit::BootstrapError::OpenHostTooLarge => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::TooLarge,
                ),
            )
        }
        wit::BootstrapError::OpenHostNotEmpty => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                ),
            )
        }
        wit::BootstrapError::OpenHostOther(v) => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::Other(v),
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityMalformed => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::Malformed,
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityNotFound => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::NotFound,
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityBoundaryUnavailable => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::BoundaryUnavailable,
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityPathUnsafe => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::PathUnsafe,
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityMigrationTooLarge => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::MigrationTooLarge,
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityMigrationIndeterminate => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::MigrationIndeterminate,
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityIntentCleanupPending => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::IntentCleanupPending,
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityHostNotFound => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::Host(
                        trogonai_harness_host::private_state::HostFailureError::NotFound,
                    ),
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityHostAlreadyExists => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::Host(
                        trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                    ),
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityHostSymlink => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::Host(
                        trogonai_harness_host::private_state::HostFailureError::Symlink,
                    ),
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityHostWrongKind => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::Host(
                        trogonai_harness_host::private_state::HostFailureError::WrongKind,
                    ),
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityHostPermissionDenied => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::Host(
                        trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                    ),
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityHostLocksUnsupported => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::Host(
                        trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                    ),
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityHostPermissionsUnsupported => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::Host(
                        trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                    ),
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityHostTooLarge => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::Host(
                        trogonai_harness_host::private_state::HostFailureError::TooLarge,
                    ),
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityHostNotEmpty => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::Host(
                        trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                    ),
                ),
            )
        }
        wit::BootstrapError::CandidateAuthorityHostOther(v) => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::Authority(
                    trogonai_harness_session::authority::AuthorityError::Host(
                        trogonai_harness_host::private_state::HostFailureError::Other(v),
                    ),
                ),
            )
        }
        wit::BootstrapError::CandidateUnsupportedSchema => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::UnsupportedSchema,
            )
        }
        wit::BootstrapError::CandidateLegacyTooLarge => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
                trogonai_harness_session::discovery::CandidateError::LegacyTooLarge,
            )
        }
        wit::BootstrapError::ManifestManifestTooLarge => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
                trogonai_harness_session::projection::ProjectionError::ManifestTooLarge,
            )
        }
        wit::BootstrapError::ManifestInvalidManifest => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
                trogonai_harness_session::projection::ProjectionError::InvalidManifest,
            )
        }
        wit::BootstrapError::ManifestCheckpointTooLarge => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
                trogonai_harness_session::projection::ProjectionError::CheckpointTooLarge,
            )
        }
        wit::BootstrapError::ManifestInvalidCheckpoint => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
                trogonai_harness_session::projection::ProjectionError::InvalidCheckpoint,
            )
        }
        wit::BootstrapError::ManifestInvalidEventFileStat => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
                trogonai_harness_session::projection::ProjectionError::InvalidEventFileStat,
            )
        }
        wit::BootstrapError::ManifestStaleCheckpoint => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
                trogonai_harness_session::projection::ProjectionError::StaleCheckpoint,
            )
        }
        wit::BootstrapError::ManifestCheckpointHashMismatch => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
                trogonai_harness_session::projection::ProjectionError::CheckpointHashMismatch,
            )
        }
        wit::BootstrapError::ManifestInvalidCheckpointBoundary => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
                trogonai_harness_session::projection::ProjectionError::InvalidCheckpointBoundary,
            )
        }
        wit::BootstrapError::NotThisSession => {
            trogonai_harness_session::subagent_control::SubagentBootstrapError::NotThisSession
        }
    }
}
pub(crate) fn invalidate_error(e: wit::InvalidateError) -> trogonai_harness_session::listing::IndexWriteError {
    match e {
        wit::InvalidateError::UnavailablePathUnsafe => trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::PathUnsafe,
        ),
        wit::InvalidateError::UnavailablePermissionsUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Unavailable(
                trogonai_harness_session::log::SessionOpenError::PermissionsUnsupported,
            )
        }
        wit::InvalidateError::UnavailableNotFound => trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::NotFound,
        ),
        wit::InvalidateError::UnavailableAlreadyExists => {
            trogonai_harness_session::listing::IndexWriteError::Unavailable(
                trogonai_harness_session::log::SessionOpenError::AlreadyExists,
            )
        }
        wit::InvalidateError::UnavailableHostNotFound => {
            trogonai_harness_session::listing::IndexWriteError::Unavailable(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::NotFound,
                ),
            )
        }
        wit::InvalidateError::UnavailableHostAlreadyExists => {
            trogonai_harness_session::listing::IndexWriteError::Unavailable(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                ),
            )
        }
        wit::InvalidateError::UnavailableHostSymlink => {
            trogonai_harness_session::listing::IndexWriteError::Unavailable(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::Symlink,
                ),
            )
        }
        wit::InvalidateError::UnavailableHostWrongKind => {
            trogonai_harness_session::listing::IndexWriteError::Unavailable(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::WrongKind,
                ),
            )
        }
        wit::InvalidateError::UnavailableHostPermissionDenied => {
            trogonai_harness_session::listing::IndexWriteError::Unavailable(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                ),
            )
        }
        wit::InvalidateError::UnavailableHostLocksUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Unavailable(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                ),
            )
        }
        wit::InvalidateError::UnavailableHostPermissionsUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Unavailable(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                ),
            )
        }
        wit::InvalidateError::UnavailableHostTooLarge => {
            trogonai_harness_session::listing::IndexWriteError::Unavailable(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::TooLarge,
                ),
            )
        }
        wit::InvalidateError::UnavailableHostNotEmpty => {
            trogonai_harness_session::listing::IndexWriteError::Unavailable(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                ),
            )
        }
        wit::InvalidateError::UnavailableHostOther(v) => {
            trogonai_harness_session::listing::IndexWriteError::Unavailable(
                trogonai_harness_session::log::SessionOpenError::Host(
                    trogonai_harness_host::private_state::HostFailureError::Other(v),
                ),
            )
        }
        wit::InvalidateError::IndexMissing => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Missing,
        ),
        wit::InvalidateError::IndexInvalid => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Invalid(
                trogonai_harness_session::summary_index::InvalidSessionIndexError,
            ),
        ),
        wit::InvalidateError::IndexDurablePathUnsafe => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::PathUnsafe,
            ),
        ),
        wit::InvalidateError::IndexDurablePermissionsUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::PermissionsUnsupported,
                ),
            )
        }
        wit::InvalidateError::IndexDurableAccessDenied => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::AccessDenied,
            ),
        ),
        wit::InvalidateError::IndexDurableNotWrittenNotFound => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::NotFound,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableNotWrittenAlreadyExists => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableNotWrittenSymlink => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::Symlink,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableNotWrittenWrongKind => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::WrongKind,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableNotWrittenPermissionDenied => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableNotWrittenLocksUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableNotWrittenPermissionsUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableNotWrittenTooLarge => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::TooLarge,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableNotWrittenNotEmpty => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableNotWrittenOther(v) => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::Other(v),
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableIndeterminateNotFound => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::NotFound,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableIndeterminateAlreadyExists => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableIndeterminateSymlink => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::Symlink,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableIndeterminateWrongKind => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::WrongKind,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableIndeterminatePermissionDenied => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableIndeterminateLocksUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableIndeterminatePermissionsUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableIndeterminateTooLarge => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::TooLarge,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableIndeterminateNotEmpty => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableIndeterminateOther(v) => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::Other(v),
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableHostNotFound => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::NotFound,
                ),
            ),
        ),
        wit::InvalidateError::IndexDurableHostAlreadyExists => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Host(
                        trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableHostSymlink => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::Symlink,
                ),
            ),
        ),
        wit::InvalidateError::IndexDurableHostWrongKind => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::WrongKind,
                ),
            ),
        ),
        wit::InvalidateError::IndexDurableHostPermissionDenied => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Host(
                        trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableHostLocksUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Host(
                        trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableHostPermissionsUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Durable(
                    trogonai_harness_host::private_state::DurableError::Host(
                        trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                    ),
                ),
            )
        }
        wit::InvalidateError::IndexDurableHostTooLarge => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::TooLarge,
                ),
            ),
        ),
        wit::InvalidateError::IndexDurableHostNotEmpty => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                ),
            ),
        ),
        wit::InvalidateError::IndexDurableHostOther(v) => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::Other(v),
                ),
            ),
        ),
        wit::InvalidateError::IndexHostNotFound => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::NotFound,
            ),
        ),
        wit::InvalidateError::IndexHostAlreadyExists => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
            ),
        ),
        wit::InvalidateError::IndexHostSymlink => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::Symlink,
            ),
        ),
        wit::InvalidateError::IndexHostWrongKind => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::WrongKind,
            ),
        ),
        wit::InvalidateError::IndexHostPermissionDenied => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
            ),
        ),
        wit::InvalidateError::IndexHostLocksUnsupported => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
            ),
        ),
        wit::InvalidateError::IndexHostPermissionsUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Index(
                trogonai_harness_session::summary_index::IndexError::Host(
                    trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                ),
            )
        }
        wit::InvalidateError::IndexHostTooLarge => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::TooLarge,
            ),
        ),
        wit::InvalidateError::IndexHostNotEmpty => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::NotEmpty,
            ),
        ),
        wit::InvalidateError::IndexHostOther(v) => trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::Other(v),
            ),
        ),
        wit::InvalidateError::ClaimBusy => trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Busy,
        ),
        wit::InvalidateError::ClaimCancelled => trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Cancelled,
        ),
        wit::InvalidateError::ClaimUnsupported => trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unsupported,
        ),
        wit::InvalidateError::ClaimUnavailablePathUnsafe => trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::PathUnsafe,
            ),
        ),
        wit::InvalidateError::ClaimUnavailablePermissionsUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::PermissionsUnsupported,
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableAccessDenied => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::AccessDenied,
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableNotWrittenNotFound => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::NotFound,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableNotWrittenAlreadyExists => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableNotWrittenSymlink => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::Symlink,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableNotWrittenWrongKind => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::WrongKind,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableNotWrittenPermissionDenied => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableNotWrittenLocksUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableNotWrittenPermissionsUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableNotWrittenTooLarge => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::TooLarge,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableNotWrittenNotEmpty => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableNotWrittenOther(v) => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::NotWritten(
                        trogonai_harness_host::private_state::HostFailureError::Other(v),
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableIndeterminateNotFound => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::NotFound,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableIndeterminateAlreadyExists => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableIndeterminateSymlink => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::Symlink,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableIndeterminateWrongKind => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::WrongKind,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableIndeterminatePermissionDenied => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableIndeterminateLocksUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableIndeterminatePermissionsUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableIndeterminateTooLarge => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::TooLarge,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableIndeterminateNotEmpty => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableIndeterminateOther(v) => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Indeterminate(
                        trogonai_harness_host::private_state::HostFailureError::Other(v),
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableHostNotFound => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Host(
                        trogonai_harness_host::private_state::HostFailureError::NotFound,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableHostAlreadyExists => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Host(
                        trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableHostSymlink => trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::Symlink,
                ),
            ),
        ),
        wit::InvalidateError::ClaimUnavailableHostWrongKind => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Host(
                        trogonai_harness_host::private_state::HostFailureError::WrongKind,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableHostPermissionDenied => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Host(
                        trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableHostLocksUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Host(
                        trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableHostPermissionsUnsupported => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Host(
                        trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableHostTooLarge => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Host(
                        trogonai_harness_host::private_state::HostFailureError::TooLarge,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableHostNotEmpty => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Host(
                        trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                    ),
                ),
            )
        }
        wit::InvalidateError::ClaimUnavailableHostOther(v) => {
            trogonai_harness_session::listing::IndexWriteError::Claim(
                trogonai_harness_host::private_state::LockError::Unavailable(
                    trogonai_harness_host::private_state::DurableError::Host(
                        trogonai_harness_host::private_state::HostFailureError::Other(v),
                    ),
                ),
            )
        }
    }
}
pub(crate) fn history_error(e: wit::HistoryError) -> trogonai_harness_session::history_page::LoadHistoryPageError {
    match e {
        wit::HistoryError::InvalidSessionId => {
            trogonai_harness_session::history_page::LoadHistoryPageError::InvalidSessionId
        }
        wit::HistoryError::InvalidHistoryPageLimit => {
            trogonai_harness_session::history_page::LoadHistoryPageError::InvalidHistoryPageLimit
        }
        wit::HistoryError::InvalidHistoryPageCursor => {
            trogonai_harness_session::history_page::LoadHistoryPageError::InvalidHistoryPageCursor
        }
        wit::HistoryError::StaleHistoryPageCursor => {
            trogonai_harness_session::history_page::LoadHistoryPageError::StaleHistoryPageCursor
        }
        wit::HistoryError::SessionNotFound => {
            trogonai_harness_session::history_page::LoadHistoryPageError::SessionNotFound
        }
        wit::HistoryError::SessionPathUnsafe => {
            trogonai_harness_session::history_page::LoadHistoryPageError::SessionPathUnsafe
        }
        wit::HistoryError::SessionStoreUnavailable => {
            trogonai_harness_session::history_page::LoadHistoryPageError::SessionStoreUnavailable
        }
        wit::HistoryError::UnsupportedSessionFormat => {
            trogonai_harness_session::history_page::LoadHistoryPageError::UnsupportedSessionFormat
        }
        wit::HistoryError::CorruptSession => {
            trogonai_harness_session::history_page::LoadHistoryPageError::CorruptSession
        }
    }
}
