use super::*;
use crate::attention::Attention;
use std::num::{NonZeroU32, NonZeroU64};

#[test]
fn controls_are_written_as_the_contract_writes_them() {
    let controls = AllowedControls::READ.with(AllowedControls::CLOSE);
    let written = serde_json::to_string(&controls).expect("controls write down");
    assert_eq!(
        written,
        r#"{"read":true,"screen":false,"write":false,"wait":false,"monitor":false,"inspect":false,"list":false,"resize":false,"signal":false,"close":true}"#
    );
    assert_eq!(
        serde_json::from_str::<AllowedControls>(&written).expect("and read back"),
        controls
    );
}

#[test]
fn a_proof_is_written_as_the_bytes_it_is_named_by() {
    let mut bytes = [0u8; 32];
    bytes[0] = 1;
    let proof = HolderProof::new(bytes).expect("a proof of something");
    let written = serde_json::to_string(&proof).expect("a proof writes down");
    assert!(written.starts_with(r#"{"bytes":[1,0,"#), "{written}");
    assert_eq!(
        serde_json::from_str::<HolderProof>(&written).expect("and reads back"),
        proof
    );
}

#[test]
fn a_proof_of_nothing_is_refused_on_the_way_in() {
    let written = serde_json::to_string(&ProofWire { bytes: [0; 32] }).expect("bytes write down");
    assert!(serde_json::from_str::<HolderProof>(&written).is_err());
}

fn principal() -> Principal {
    Principal {
        profile_user: AuthorityText::new("someone").expect("a bounded profile"),
        durable_session_id: SessionId::new("r-session").expect("a session name"),
        workspace_root: AuthorityText::new("/workspace").expect("a bounded root"),
        cwd: AuthorityText::new("/workspace").expect("a bounded directory"),
        transport_role: TransportRole::Interactive,
        backend: Backend::Native,
        lifetime: TerminalLifetime::Session,
    }
}

fn probe() -> RepeatedProbeAuthority {
    RepeatedProbeAuthority {
        command: CommandText::new("curl -fsS http://127.0.0.1:3000").expect("a command"),
        cwd: AbsolutePath::new("/workspace").expect("an absolute directory"),
        check_schedule: PollSchedule::every_ms(NonZeroU64::new(250).expect("an interval")),
        notify_schedule: NotifySchedule::EveryNChecks(NonZeroU32::new(2).expect("a count")),
        lifetime: MonitorLifetime::UntilMatch,
    }
}

#[test]
fn starting_is_never_something_a_grant_allows() {
    assert!(!AllowedControls::full().allows(Action::Start));
}

#[test]
fn a_closed_session_can_only_be_looked_at() {
    assert_eq!(
        AllowedControls::during(Lifecycle::Closed),
        AllowedControls::READ
            .with(AllowedControls::SCREEN)
            .with(AllowedControls::INSPECT)
            .with(AllowedControls::LIST),
    );
    assert!(!AllowedControls::during(Lifecycle::Exited).allows(Action::Write));
    assert!(AllowedControls::during(Lifecycle::Exited).allows(Action::Close));
}

#[test]
fn a_lease_the_other_side_holds_takes_writing_off_the_list() {
    let taken_over =
        AttentionState::new(Attention::UserTakeover, WriteLease::Human).expect("a takeover held by the person");
    let projected = AllowedControls::full().projected(Lifecycle::Running, ActorRole::Agent, taken_over);
    assert!(!projected.allows(Action::Write));
    assert!(projected.allows(Action::Read));
}

#[test]
fn the_side_holding_the_lease_keeps_writing() {
    let taken_over =
        AttentionState::new(Attention::UserTakeover, WriteLease::Human).expect("a takeover held by the person");
    let projected = AllowedControls::full().projected(Lifecycle::Running, ActorRole::Human, taken_over);
    assert!(projected.allows(Action::Write));
}

#[test]
fn a_grant_that_allows_nothing_is_not_a_grant() {
    assert_eq!(
        AuthorityGrant::new(
            principal(),
            ActorRole::Agent,
            AllowedControls::NONE,
            AuthorityGeneration::first(),
            Vec::new(),
        ),
        Err(InvalidAuthorityGrantError::NoControls),
    );
}

#[test]
fn probes_need_the_right_to_run_monitors() {
    assert_eq!(
        AuthorityGrant::new(
            principal(),
            ActorRole::Agent,
            AllowedControls::READ
                .with(AllowedControls::SCREEN)
                .with(AllowedControls::INSPECT)
                .with(AllowedControls::LIST),
            AuthorityGeneration::first(),
            vec![probe()],
        ),
        Err(InvalidAuthorityGrantError::ProbesWithoutMonitor),
    );
}

#[test]
fn more_probes_than_a_session_holds_are_refused() {
    let probes = (0..=MAX_MONITOR_DEFINITIONS).map(|_| probe()).collect();
    assert_eq!(
        AuthorityGrant::new(
            principal(),
            ActorRole::Agent,
            AllowedControls::full().with(AllowedControls::MONITOR),
            AuthorityGeneration::first(),
            probes,
        ),
        Err(InvalidAuthorityGrantError::TooManyProbes),
    );
}

#[test]
fn generations_run_forward_and_run_out() {
    let first = AuthorityGeneration::first();
    assert_eq!(first.next().expect("a next generation").value(), 2);
    assert_eq!(
        AuthorityGeneration::new(NonZeroU64::MAX).next(),
        Err(AuthorityGenerationExhaustedError),
    );
}

#[test]
fn a_proof_of_nothing_is_not_a_proof() {
    assert_eq!(HolderProof::new([0; 32]), Err(EmptyProofError));
    assert_eq!(OwnerCatalogProof::new([0; 32]), Err(EmptyProofError));
    assert!(HolderProof::new([7; 32]).is_ok());
}

#[test]
fn a_process_owner_names_a_process_and_shows_a_token() {
    assert_eq!(ProcessOwner::new(0, "token"), Err(InvalidProcessOwnerError::Pid));
    assert_eq!(ProcessOwner::new(9, ""), Err(InvalidProcessOwnerError::Token));
    assert_eq!(
        ProcessOwner::new(9, "a".repeat(ProcessOwner::MAX_TOKEN_BYTES + 1)),
        Err(InvalidProcessOwnerError::Token),
    );
    let owner = ProcessOwner::new(9, "token").expect("a process and a token");
    assert_eq!(owner.pid(), 9);
    assert_eq!(owner.token(), "token");
}

#[test]
fn a_stringified_claim_keeps_the_holding_process_to_itself() {
    let claim = AuthorityClaim {
        principal: principal(),
        actor: ActorRole::Agent,
        generation: AuthorityGeneration::first(),
        proof: HolderProof::new([7; 32]).expect("a proof"),
        process_owner: Some(ProcessOwner::new(9, "token").expect("a process and a token")),
    };
    let written = serde_json::to_value(&claim).expect("a claim writes out");
    assert!(written.get("process_owner").is_none());
    assert_eq!(
        written
            .get("actor")
            .and_then(serde_json::Value::as_str)
            .expect("an actor"),
        "agent",
    );
}
