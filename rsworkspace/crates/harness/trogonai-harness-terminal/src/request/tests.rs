use super::*;
use crate::attention::ActorRole;
use crate::authority::{AllowedControls, AuthorityGeneration, Principal, TerminalLifetime, TransportRole};

fn principal(cwd: &str, backend: Backend) -> Principal {
    Principal {
        profile_user: AuthorityText::new("someone").expect("a bounded profile"),
        durable_session_id: SessionId::new("r-session").expect("a session name"),
        workspace_root: AuthorityText::new("/workspace").expect("a bounded root"),
        cwd: AuthorityText::new(cwd).expect("a bounded directory"),
        transport_role: TransportRole::Interactive,
        backend,
        lifetime: TerminalLifetime::Session,
    }
}

fn grant(cwd: &str, backend: Backend, actor: ActorRole) -> AuthorityGrant {
    AuthorityGrant::new(
        principal(cwd, backend),
        actor,
        AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a grant that allows something")
}

fn proof() -> HolderProof {
    HolderProof::new([7; 32]).expect("a proof")
}

fn start(
    cwd: &str,
    backend: Backend,
    persistence: Option<StartPersistence>,
) -> Result<StartRequest, MisplacedPersistenceError> {
    StartRequest::new(
        AbsolutePath::new(cwd).expect("an absolute directory"),
        StartTarget::Shell { wait: None },
        ShellSpec::UserLogin,
        backend,
        None,
        None,
        persistence,
    )
}

#[test]
fn a_grant_for_another_directory_does_not_persist_this_session() {
    let persistence = StartPersistence::new(grant("/elsewhere", Backend::Native, ActorRole::Agent), proof());
    assert_eq!(
        start("/workspace", Backend::Native, Some(persistence)),
        Err(MisplacedPersistenceError),
    );
}

#[test]
fn a_grant_for_another_backend_does_not_persist_this_session() {
    let persistence = StartPersistence::new(grant("/workspace", Backend::Tmux, ActorRole::Agent), proof());
    assert_eq!(
        start("/workspace", Backend::Native, Some(persistence)),
        Err(MisplacedPersistenceError),
    );
}

#[test]
fn a_grant_for_this_session_persists_it() {
    let persistence = StartPersistence::new(grant("/workspace", Backend::Native, ActorRole::Agent), proof());
    assert!(start("/workspace", Backend::Native, Some(persistence)).is_ok());
}

#[test]
fn a_request_says_which_action_it_is() {
    let request = ActionRequest::Close(CloseRequest {
        session_id: SessionId::new("r-session").expect("a session name"),
        policy: ClosePolicy::Graceful,
        authority: None,
    });
    assert_eq!(request.action(), Action::Close);
}

#[test]
fn a_session_timeout_is_never_zero_and_never_past_what_a_clock_counts() {
    assert_eq!(SessionTimeout::new(0), Err(InvalidSessionTimeoutError));
    assert_eq!(
        SessionTimeout::new(SessionTimeout::LONGEST_MS + 1),
        Err(InvalidSessionTimeoutError)
    );
    assert_eq!(
        SessionTimeout::new(SessionTimeout::LONGEST_MS)
            .expect("the longest is still one a clock counts")
            .millis(),
        SessionTimeout::LONGEST_MS
    );
    assert_eq!(SessionTimeout::new(1).expect("a millisecond is a length").millis(), 1);
}
