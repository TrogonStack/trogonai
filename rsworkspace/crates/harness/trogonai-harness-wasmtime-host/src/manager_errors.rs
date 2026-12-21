use crate::core::trogonstack::trogonai::manager_services as wit;
pub(crate) fn bootstrap_error(
    e: trogonai_harness_session::subagent_control::SubagentBootstrapError,
) -> wit::BootstrapError {
    match e {
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::PathUnsafe,
        ) => wit::BootstrapError::OpenPathUnsafe,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::PermissionsUnsupported,
        ) => wit::BootstrapError::OpenPermissionsUnsupported,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::NotFound,
        ) => wit::BootstrapError::OpenNotFound,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::AlreadyExists,
        ) => wit::BootstrapError::OpenAlreadyExists,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::NotFound,
            ),
        ) => wit::BootstrapError::OpenHostNotFound,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
            ),
        ) => wit::BootstrapError::OpenHostAlreadyExists,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::Symlink,
            ),
        ) => wit::BootstrapError::OpenHostSymlink,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::WrongKind,
            ),
        ) => wit::BootstrapError::OpenHostWrongKind,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
            ),
        ) => wit::BootstrapError::OpenHostPermissionDenied,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
            ),
        ) => wit::BootstrapError::OpenHostLocksUnsupported,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
            ),
        ) => wit::BootstrapError::OpenHostPermissionsUnsupported,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::TooLarge,
            ),
        ) => wit::BootstrapError::OpenHostTooLarge,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::NotEmpty,
            ),
        ) => wit::BootstrapError::OpenHostNotEmpty,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Open(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::Other(v),
            ),
        ) => wit::BootstrapError::OpenHostOther(v),
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::Malformed,
            ),
        ) => wit::BootstrapError::CandidateAuthorityMalformed,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::NotFound,
            ),
        ) => wit::BootstrapError::CandidateAuthorityNotFound,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::BoundaryUnavailable,
            ),
        ) => wit::BootstrapError::CandidateAuthorityBoundaryUnavailable,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::PathUnsafe,
            ),
        ) => wit::BootstrapError::CandidateAuthorityPathUnsafe,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::MigrationTooLarge,
            ),
        ) => wit::BootstrapError::CandidateAuthorityMigrationTooLarge,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::MigrationIndeterminate,
            ),
        ) => wit::BootstrapError::CandidateAuthorityMigrationIndeterminate,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::IntentCleanupPending,
            ),
        ) => wit::BootstrapError::CandidateAuthorityIntentCleanupPending,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::Host(
                    trogonai_harness_host::private_state::HostFailureError::NotFound,
                ),
            ),
        ) => wit::BootstrapError::CandidateAuthorityHostNotFound,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::Host(
                    trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                ),
            ),
        ) => wit::BootstrapError::CandidateAuthorityHostAlreadyExists,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::Host(
                    trogonai_harness_host::private_state::HostFailureError::Symlink,
                ),
            ),
        ) => wit::BootstrapError::CandidateAuthorityHostSymlink,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::Host(
                    trogonai_harness_host::private_state::HostFailureError::WrongKind,
                ),
            ),
        ) => wit::BootstrapError::CandidateAuthorityHostWrongKind,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::Host(
                    trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                ),
            ),
        ) => wit::BootstrapError::CandidateAuthorityHostPermissionDenied,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::Host(
                    trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                ),
            ),
        ) => wit::BootstrapError::CandidateAuthorityHostLocksUnsupported,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::Host(
                    trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                ),
            ),
        ) => wit::BootstrapError::CandidateAuthorityHostPermissionsUnsupported,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::Host(
                    trogonai_harness_host::private_state::HostFailureError::TooLarge,
                ),
            ),
        ) => wit::BootstrapError::CandidateAuthorityHostTooLarge,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::Host(
                    trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                ),
            ),
        ) => wit::BootstrapError::CandidateAuthorityHostNotEmpty,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::Authority(
                trogonai_harness_session::authority::AuthorityError::Host(
                    trogonai_harness_host::private_state::HostFailureError::Other(v),
                ),
            ),
        ) => wit::BootstrapError::CandidateAuthorityHostOther(v),
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::UnsupportedSchema,
        ) => wit::BootstrapError::CandidateUnsupportedSchema,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Candidate(
            trogonai_harness_session::discovery::CandidateError::LegacyTooLarge,
        ) => wit::BootstrapError::CandidateLegacyTooLarge,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
            trogonai_harness_session::projection::ProjectionError::ManifestTooLarge,
        ) => wit::BootstrapError::ManifestManifestTooLarge,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
            trogonai_harness_session::projection::ProjectionError::InvalidManifest,
        ) => wit::BootstrapError::ManifestInvalidManifest,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
            trogonai_harness_session::projection::ProjectionError::CheckpointTooLarge,
        ) => wit::BootstrapError::ManifestCheckpointTooLarge,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
            trogonai_harness_session::projection::ProjectionError::InvalidCheckpoint,
        ) => wit::BootstrapError::ManifestInvalidCheckpoint,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
            trogonai_harness_session::projection::ProjectionError::InvalidEventFileStat,
        ) => wit::BootstrapError::ManifestInvalidEventFileStat,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
            trogonai_harness_session::projection::ProjectionError::StaleCheckpoint,
        ) => wit::BootstrapError::ManifestStaleCheckpoint,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
            trogonai_harness_session::projection::ProjectionError::CheckpointHashMismatch,
        ) => wit::BootstrapError::ManifestCheckpointHashMismatch,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::Manifest(
            trogonai_harness_session::projection::ProjectionError::InvalidCheckpointBoundary,
        ) => wit::BootstrapError::ManifestInvalidCheckpointBoundary,
        trogonai_harness_session::subagent_control::SubagentBootstrapError::NotThisSession => {
            wit::BootstrapError::NotThisSession
        }
    }
}
pub(crate) fn invalidate_error(e: trogonai_harness_session::listing::IndexWriteError) -> wit::InvalidateError {
    match e {
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::PathUnsafe,
        ) => wit::InvalidateError::UnavailablePathUnsafe,
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::PermissionsUnsupported,
        ) => wit::InvalidateError::UnavailablePermissionsUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::NotFound,
        ) => wit::InvalidateError::UnavailableNotFound,
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::AlreadyExists,
        ) => wit::InvalidateError::UnavailableAlreadyExists,
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::NotFound,
            ),
        ) => wit::InvalidateError::UnavailableHostNotFound,
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
            ),
        ) => wit::InvalidateError::UnavailableHostAlreadyExists,
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::Symlink,
            ),
        ) => wit::InvalidateError::UnavailableHostSymlink,
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::WrongKind,
            ),
        ) => wit::InvalidateError::UnavailableHostWrongKind,
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
            ),
        ) => wit::InvalidateError::UnavailableHostPermissionDenied,
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
            ),
        ) => wit::InvalidateError::UnavailableHostLocksUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
            ),
        ) => wit::InvalidateError::UnavailableHostPermissionsUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::TooLarge,
            ),
        ) => wit::InvalidateError::UnavailableHostTooLarge,
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::NotEmpty,
            ),
        ) => wit::InvalidateError::UnavailableHostNotEmpty,
        trogonai_harness_session::listing::IndexWriteError::Unavailable(
            trogonai_harness_session::log::SessionOpenError::Host(
                trogonai_harness_host::private_state::HostFailureError::Other(v),
            ),
        ) => wit::InvalidateError::UnavailableHostOther(v),
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Missing,
        ) => wit::InvalidateError::IndexMissing,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Invalid(_),
        ) => wit::InvalidateError::IndexInvalid,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::PathUnsafe,
            ),
        ) => wit::InvalidateError::IndexDurablePathUnsafe,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::PermissionsUnsupported,
            ),
        ) => wit::InvalidateError::IndexDurablePermissionsUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::AccessDenied,
            ),
        ) => wit::InvalidateError::IndexDurableAccessDenied,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::NotFound,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableNotWrittenNotFound,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableNotWrittenAlreadyExists,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::Symlink,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableNotWrittenSymlink,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::WrongKind,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableNotWrittenWrongKind,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableNotWrittenPermissionDenied,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableNotWrittenLocksUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableNotWrittenPermissionsUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::TooLarge,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableNotWrittenTooLarge,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableNotWrittenNotEmpty,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::Other(v),
                ),
            ),
        ) => wit::InvalidateError::IndexDurableNotWrittenOther(v),
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::NotFound,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableIndeterminateNotFound,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableIndeterminateAlreadyExists,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::Symlink,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableIndeterminateSymlink,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::WrongKind,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableIndeterminateWrongKind,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableIndeterminatePermissionDenied,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableIndeterminateLocksUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableIndeterminatePermissionsUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::TooLarge,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableIndeterminateTooLarge,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableIndeterminateNotEmpty,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::Other(v),
                ),
            ),
        ) => wit::InvalidateError::IndexDurableIndeterminateOther(v),
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::NotFound,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableHostNotFound,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableHostAlreadyExists,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::Symlink,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableHostSymlink,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::WrongKind,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableHostWrongKind,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableHostPermissionDenied,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableHostLocksUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableHostPermissionsUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::TooLarge,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableHostTooLarge,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                ),
            ),
        ) => wit::InvalidateError::IndexDurableHostNotEmpty,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Durable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::Other(v),
                ),
            ),
        ) => wit::InvalidateError::IndexDurableHostOther(v),
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::NotFound,
            ),
        ) => wit::InvalidateError::IndexHostNotFound,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
            ),
        ) => wit::InvalidateError::IndexHostAlreadyExists,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::Symlink,
            ),
        ) => wit::InvalidateError::IndexHostSymlink,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::WrongKind,
            ),
        ) => wit::InvalidateError::IndexHostWrongKind,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
            ),
        ) => wit::InvalidateError::IndexHostPermissionDenied,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
            ),
        ) => wit::InvalidateError::IndexHostLocksUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
            ),
        ) => wit::InvalidateError::IndexHostPermissionsUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::TooLarge,
            ),
        ) => wit::InvalidateError::IndexHostTooLarge,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::NotEmpty,
            ),
        ) => wit::InvalidateError::IndexHostNotEmpty,
        trogonai_harness_session::listing::IndexWriteError::Index(
            trogonai_harness_session::summary_index::IndexError::Host(
                trogonai_harness_host::private_state::HostFailureError::Other(v),
            ),
        ) => wit::InvalidateError::IndexHostOther(v),
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Busy,
        ) => wit::InvalidateError::ClaimBusy,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Cancelled,
        ) => wit::InvalidateError::ClaimCancelled,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unsupported,
        ) => wit::InvalidateError::ClaimUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::PathUnsafe,
            ),
        ) => wit::InvalidateError::ClaimUnavailablePathUnsafe,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::PermissionsUnsupported,
            ),
        ) => wit::InvalidateError::ClaimUnavailablePermissionsUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::AccessDenied,
            ),
        ) => wit::InvalidateError::ClaimUnavailableAccessDenied,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::NotFound,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableNotWrittenNotFound,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableNotWrittenAlreadyExists,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::Symlink,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableNotWrittenSymlink,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::WrongKind,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableNotWrittenWrongKind,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableNotWrittenPermissionDenied,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableNotWrittenLocksUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableNotWrittenPermissionsUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::TooLarge,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableNotWrittenTooLarge,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableNotWrittenNotEmpty,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::NotWritten(
                    trogonai_harness_host::private_state::HostFailureError::Other(v),
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableNotWrittenOther(v),
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::NotFound,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableIndeterminateNotFound,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableIndeterminateAlreadyExists,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::Symlink,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableIndeterminateSymlink,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::WrongKind,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableIndeterminateWrongKind,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableIndeterminatePermissionDenied,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableIndeterminateLocksUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableIndeterminatePermissionsUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::TooLarge,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableIndeterminateTooLarge,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableIndeterminateNotEmpty,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    trogonai_harness_host::private_state::HostFailureError::Other(v),
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableIndeterminateOther(v),
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::NotFound,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableHostNotFound,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::AlreadyExists,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableHostAlreadyExists,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::Symlink,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableHostSymlink,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::WrongKind,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableHostWrongKind,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::PermissionDenied,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableHostPermissionDenied,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::LocksUnsupported,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableHostLocksUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::PermissionsUnsupported,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableHostPermissionsUnsupported,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::TooLarge,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableHostTooLarge,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::NotEmpty,
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableHostNotEmpty,
        trogonai_harness_session::listing::IndexWriteError::Claim(
            trogonai_harness_host::private_state::LockError::Unavailable(
                trogonai_harness_host::private_state::DurableError::Host(
                    trogonai_harness_host::private_state::HostFailureError::Other(v),
                ),
            ),
        ) => wit::InvalidateError::ClaimUnavailableHostOther(v),
    }
}
pub(crate) fn history_error(e: trogonai_harness_session::history_page::LoadHistoryPageError) -> wit::HistoryError {
    match e {
        trogonai_harness_session::history_page::LoadHistoryPageError::InvalidSessionId => {
            wit::HistoryError::InvalidSessionId
        }
        trogonai_harness_session::history_page::LoadHistoryPageError::InvalidHistoryPageLimit => {
            wit::HistoryError::InvalidHistoryPageLimit
        }
        trogonai_harness_session::history_page::LoadHistoryPageError::InvalidHistoryPageCursor => {
            wit::HistoryError::InvalidHistoryPageCursor
        }
        trogonai_harness_session::history_page::LoadHistoryPageError::StaleHistoryPageCursor => {
            wit::HistoryError::StaleHistoryPageCursor
        }
        trogonai_harness_session::history_page::LoadHistoryPageError::SessionNotFound => {
            wit::HistoryError::SessionNotFound
        }
        trogonai_harness_session::history_page::LoadHistoryPageError::SessionPathUnsafe => {
            wit::HistoryError::SessionPathUnsafe
        }
        trogonai_harness_session::history_page::LoadHistoryPageError::SessionStoreUnavailable => {
            wit::HistoryError::SessionStoreUnavailable
        }
        trogonai_harness_session::history_page::LoadHistoryPageError::UnsupportedSessionFormat => {
            wit::HistoryError::UnsupportedSessionFormat
        }
        trogonai_harness_session::history_page::LoadHistoryPageError::CorruptSession => {
            wit::HistoryError::CorruptSession
        }
    }
}
