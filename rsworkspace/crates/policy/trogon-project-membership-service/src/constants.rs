//! Names the service publishes under.

use std::num::NonZeroU32;
use std::time::Duration;

use trogon_decider_runtime::ConflictRetryLimit;

/// JetStream stream that holds every project membership event.
pub const EVENTS_STREAM: &str = "PROJECT_MEMBERSHIP_EVENTS";
/// Subjects the events stream captures.
pub const EVENTS_SUBJECTS: &str = "project_membership.events.>";
/// Subject tree every event subject lives under, without the trailing dot.
pub const EVENT_SUBJECT_ROOT: &str = "project_membership.events";
/// Subject prefix of the project stream; the token after it is the hex of the
/// project id, because a project id may hold dots and wildcards.
pub const PROJECT_SUBJECT_PREFIX: &str = "project_membership.events.project.";
/// Decider snapshot bucket the event store is opened with.
pub const SNAPSHOT_BUCKET: &str = "PROJECT_MEMBERSHIP_SNAPSHOTS";

/// Key-value bucket the projector maintains and the Agent Vault service reads:
/// `{hex(project)}.{hex(principal)}` to the role text, put on a grant and
/// deleted on a revoke. Both services name it by this literal; the end-to-end
/// test in the vault service keeps them equal.
pub use trogon_project_membership_domain::PROJECT_MEMBERSHIP_BUCKET;
/// Key-value bucket that holds the projector's checkpoint.
pub const PROJECTOR_CHECKPOINT_BUCKET: &str = "PROJECT_MEMBERSHIP_CHECKPOINTS";
/// The membership bucket projector's key in [`PROJECTOR_CHECKPOINT_BUCKET`].
pub const PROJECTOR_CHECKPOINT_KEY: &str = "projector";
/// The projector's name in the decider runtime.
pub const PROJECTOR_NAME: &str = "project-membership-bucket";

/// First token of every request subject:
/// `project_membership.{kind}.{id}.{service}.{method}`.
pub const REQUEST_SUBJECT_PREFIX: &str = "project_membership";
/// The protobuf service the endpoint belongs to.
pub const SERVICE_NAME: &str = "ProjectMembershipService";
/// The command endpoint: one `ProjectMembershipRequest`, answered by
/// `ProjectMembershipAccepted`.
pub const EXECUTE_METHOD_NAME: &str = "Execute";
/// Queue group the instances share, so one instance answers each request.
pub const QUEUE_GROUP: &str = "project-membership-service";

/// The `ErrorInfo.domain` of a refusal.
pub use trogon_project_membership_domain::PROJECT_MEMBERSHIP_ERROR_DOMAIN as ERROR_DOMAIN;

pub const MAX_IN_FLIGHT_REQUESTS: usize = 64;
pub const SHUTDOWN_DRAIN: Duration = Duration::from_secs(10);
pub const MAX_ERROR_TEXT_BYTES: usize = 1024;
pub const EVENTS_DUPLICATE_WINDOW: Duration = Duration::from_secs(15 * 60);
/// How often the projector catches up without a command prompting it, so a
/// restart or a second instance's writes reach the bucket promptly.
pub const PROJECTOR_TICK: Duration = Duration::from_millis(500);

/// How often a command re-decides after losing an append race.
pub const CONFLICT_RETRIES: ConflictRetryLimit = match NonZeroU32::new(3) {
    Some(limit) => ConflictRetryLimit::new(limit),
    None => unreachable!(),
};

/// Header marking a NATS service error response.
pub const NATS_SERVICE_ERROR_CODE_HEADER: &str = "Nats-Service-Error-Code";
/// Content type used by the protobuf command endpoint.
pub const PROTOBUF_CONTENT_TYPE: &str = "application/protobuf";
/// Maximum time to wait for a command reply.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Stable refusal code for repeated project establishment.
pub const ALREADY_ESTABLISHED: &str = "MEMBERSHIP_ALREADY_ESTABLISHED";
