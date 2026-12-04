use super::*;
use crate::authority::{
    OwnerCatalogAuthorityClaim, OwnerCatalogPrincipal, OwnerCatalogProof, TerminalLifetime, TransportRole,
};
use crate::cursor::RawCursor;
use crate::input::{Signal, WritePayload};
use crate::monitor::{MonitorLifetime, NotifySchedule};
use crate::request::{CloseRequest, SignalRequest, StartRequest, StartTarget};
use crate::request::{InspectRequest, ListFilters, ReadRequest, ScreenRequest, WriteIntent, WriteRequest};
use crate::shell::{Backend, PollSchedule, ShellSpec};
use crate::text::{AbsolutePath, AuthorityText, CommandText};

use std::num::{NonZeroU32, NonZeroU64};

/// A source that hands out whatever it was told to, in order.
struct Handed(Vec<[u8; 32]>);

impl ProofSource for Handed {
    fn proof_bytes(&mut self) -> [u8; 32] {
        if self.0.is_empty() {
            return [0; 32];
        }
        self.0.remove(0)
    }
}

fn principal() -> Principal {
    Principal {
        profile_user: AuthorityText::new("profile-user").expect("a profile"),
        durable_session_id: SessionId::new("terminal-owner").expect("a session name"),
        workspace_root: AuthorityText::new("/workspace").expect("a workspace"),
        cwd: AuthorityText::new("/workspace/project").expect("a directory"),
        transport_role: TransportRole::Interactive,
        backend: Backend::Native,
        lifetime: TerminalLifetime::Session,
    }
}

fn preparation() -> AuthorityPreparation {
    AuthorityPreparation {
        principal: principal(),
        actor: ActorRole::Agent,
        controls: AllowedControls::full(),
        repeated_probes: Vec::new(),
    }
}

fn probe() -> RepeatedProbeAuthority {
    RepeatedProbeAuthority {
        command: CommandText::new("test -f ready").expect("a command"),
        cwd: AbsolutePath::new("/workspace/project").expect("a directory"),
        check_schedule: PollSchedule::every_ms(NonZeroU64::new(25).expect("an interval")),
        notify_schedule: NotifySchedule::EveryNChecks(NonZeroU32::new(2).expect("a count")),
        lifetime: MonitorLifetime::DurationMs(NonZeroU64::new(500).expect("a duration")),
    }
}

fn session() -> SessionId {
    SessionId::new("r-terminal").expect("a session name")
}

fn a_claim() -> AuthorityClaim {
    AuthorityClaim {
        principal: principal(),
        actor: ActorRole::Agent,
        generation: AuthorityGeneration::first(),
        proof: HolderProof::new([7; 32]).expect("bytes nobody else can guess"),
        process_owner: None,
    }
}

#[test]
fn a_minted_grant_is_always_the_first_of_its_line() {
    let mut entropy = Handed(vec![[0; 32], [3; 32]]);
    let mut input = preparation();
    input.controls = AllowedControls::full().with(AllowedControls::MONITOR);
    input.repeated_probes = vec![probe()];
    let persistence = mint_start_persistence(&mut entropy, input).expect("authority for a new session");

    assert_eq!(persistence.grant().generation(), AuthorityGeneration::first());
    assert_eq!(
        persistence.proof(),
        HolderProof::new([3; 32]).expect("bytes nobody else can guess"),
        "proof of nothing is skipped rather than handed out"
    );
    assert_eq!(persistence.grant().repeated_probes(), &[probe()]);
    assert_eq!(persistence.grant().principal().lifetime, TerminalLifetime::Session);
}

#[test]
fn a_source_that_only_answers_zeroes_is_broken_rather_than_unlucky() {
    let mut entropy = Handed(Vec::new());
    assert_eq!(
        mint_start_persistence(&mut entropy, preparation()),
        Err(UnmintableAuthorityError::NoProof)
    );
}

const READ_ONLY: AllowedControls = AllowedControls::READ
    .with(AllowedControls::SCREEN)
    .with(AllowedControls::INSPECT)
    .with(AllowedControls::LIST);

#[test]
fn a_grant_that_allows_nothing_is_refused_before_a_proof_is_spent() {
    let mut input = preparation();
    input.controls = READ_ONLY.without(READ_ONLY);
    assert_eq!(
        mint_start_persistence(&mut Handed(vec![[9; 32]]), input),
        Err(UnmintableAuthorityError::Grant(InvalidAuthorityGrantError::NoControls))
    );
}

#[test]
fn a_claim_worth_holding_allows_something() {
    assert_eq!(
        HeldClaim::new(a_claim(), AllowedControls::full())
            .expect("a claim that allows something")
            .controls(),
        AllowedControls::full()
    );
    assert_eq!(
        HeldClaim::new(a_claim(), READ_ONLY.without(READ_ONLY)),
        Err(InvalidAuthorityGrantError::NoControls)
    );
}

#[test]
fn every_action_is_taken_under_authority_and_one_that_shows_none_is_refused() {
    let shown = ActionRequest::Screen(ScreenRequest {
        session_id: session(),
        authority: None,
    });
    assert_eq!(shown.shows_authority(), Err(MissingTerminalAuthorityError));
    assert_eq!(
        ActionRequest::List(ListFilters::default()).shows_authority(),
        Err(MissingTerminalAuthorityError)
    );

    let held = ActionRequest::Screen(ScreenRequest {
        session_id: session(),
        authority: Some(a_claim()),
    });
    assert_eq!(held.shows_authority(), Ok(()));
    assert_eq!(
        ActionRequest::List(ListFilters {
            owner_authority: Some(OwnerCatalogAuthorityClaim {
                principal: OwnerCatalogPrincipal {
                    profile_user: AuthorityText::new("profile-user").expect("a profile"),
                    durable_session_id: SessionId::new("terminal-owner").expect("a session name"),
                    workspace_root: AbsolutePath::new("/workspace").expect("a workspace"),
                    transport_role: TransportRole::Interactive,
                },
                actor: ActorRole::Agent,
                proof: OwnerCatalogProof::new([4; 32]).expect("bytes nobody else can guess"),
            }),
            ..ListFilters::default()
        })
        .shows_authority(),
        Ok(())
    );
}

#[test]
fn an_action_names_the_session_its_authority_is_for_and_who_is_holding_it() {
    let mut request = ActionRequest::Read(ReadRequest {
        session_id: session(),
        cursor: RawCursor::new(NonZeroU64::new(1).expect("a segment past zero"), 0),
        authority: Some(a_claim()),
    });
    assert_eq!(request.authority_session_id(), Some(&session()));
    assert_eq!(request.claim().and_then(|claim| claim.process_owner.as_ref()), None);

    let owner = ProcessOwner::new(41, "process-token").expect("a process holding it");
    request.attach_process_owner(owner.clone());
    assert_eq!(
        request.claim().and_then(|claim| claim.process_owner.as_ref()),
        Some(&owner)
    );

    let mut listing = ActionRequest::List(ListFilters::default());
    listing.attach_process_owner(owner);
    assert_eq!(listing.authority_session_id(), None);
    assert_eq!(listing.claim(), None, "a listing shows no claim to attach to");
}

#[test]
fn what_changes_a_session_runs_in_turn_and_what_only_looks_does_not() {
    assert!(
        ActionRequest::Write(WriteRequest {
            session_id: session(),
            intent: WriteIntent::Use(WritePayload::Text("input".into())),
            authority: None,
        })
        .requires_ordered_mutation()
    );
    assert!(
        !ActionRequest::Inspect(InspectRequest {
            session_id: session(),
            authority: None,
        })
        .requires_ordered_mutation()
    );
    assert!(
        !ActionRequest::Screen(ScreenRequest {
            session_id: session(),
            authority: None,
        })
        .requires_ordered_mutation()
    );
}

#[test]
fn nothing_runs_that_has_not_shown_its_authority() {
    struct Counting(usize);

    #[derive(Debug, PartialEq, Eq, thiserror::Error)]
    enum RefusedError {
        #[error(transparent)]
        Authority(#[from] MissingTerminalAuthorityError),
    }

    #[async_trait(?Send)]
    impl TerminalBackend for Counting {
        type Error = RefusedError;
        type Pending = std::convert::Infallible;
        type Polled = std::convert::Infallible;

        async fn begin_authorized(
            &mut self,
            _request: &ActionRequest,
            _cancelled: &CancelToken,
        ) -> Result<Step<Self::Pending>, Self::Error> {
            self.0 += 1;
            unreachable!("nothing in this test reaches a backend");
        }

        async fn poll_pending(_pending: &mut Self::Pending, _cancelled: &CancelToken) -> PollStep<Self::Polled> {
            unreachable!("nothing in this test ever begins an action")
        }

        fn finish_authorized<'life0, 'async_trait>(
            &'life0 mut self,
            pending: Self::Pending,
            _polled: Self::Polled,
        ) -> futures_util::future::LocalBoxFuture<'async_trait, Result<ActionOutcome, Self::Error>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            match pending {}
        }
    }

    let mut backend = Counting(0);
    let cancelled = CancelToken::new();
    let unheld = ActionRequest::Screen(ScreenRequest {
        session_id: session(),
        authority: None,
    });
    assert_eq!(
        futures_executor::block_on(backend.execute(&unheld, &cancelled)),
        Err(RefusedError::Authority(MissingTerminalAuthorityError))
    );
    assert_eq!(backend.0, 0, "a refusal never reaches the backend");
}

#[test]
fn every_action_asks_for_the_capabilities_its_own_policy_needs() {
    let authority = ProtocolCapabilities::AUTHORITY_GENERATIONS;
    let signals = ProtocolCapabilities::COMPLETE_PROCESS_TREE_SIGNALS;
    let tmux = ProtocolCapabilities::TMUX_RECOVERY;

    let start = |backend| {
        ActionRequest::Start(Box::new(
            StartRequest::new(
                AbsolutePath::new("/workspace").expect("an absolute path"),
                StartTarget::Shell { wait: None },
                ShellSpec::UserLogin,
                backend,
                None,
                None,
                None,
            )
            .expect("a start with no persistence is never misplaced"),
        ))
    };

    assert_eq!(start(Backend::Native).required_capabilities(), authority.with(signals));
    assert_eq!(
        start(Backend::Tmux).required_capabilities(),
        authority.with(signals).with(tmux)
    );
    assert_eq!(
        ActionRequest::Signal(SignalRequest {
            session_id: session(),
            signal: Signal::Interrupt,
            authority: None,
        })
        .required_capabilities(),
        authority.with(signals)
    );
    assert_eq!(
        ActionRequest::Close(CloseRequest {
            session_id: session(),
            policy: ClosePolicy::Force,
            authority: None,
        })
        .required_capabilities(),
        authority.with(signals)
    );
    assert_eq!(
        ActionRequest::Close(CloseRequest {
            session_id: session(),
            policy: ClosePolicy::Graceful,
            authority: None,
        })
        .required_capabilities(),
        authority
    );
    assert_eq!(
        ActionRequest::Screen(ScreenRequest {
            session_id: session(),
            authority: None,
        })
        .required_capabilities(),
        authority
    );
    assert_eq!(
        ActionRequest::Inspect(InspectRequest {
            session_id: session(),
            authority: None,
        })
        .required_capabilities(),
        authority
    );
    assert_eq!(
        ActionRequest::List(ListFilters::default()).required_capabilities(),
        authority
    );
}
