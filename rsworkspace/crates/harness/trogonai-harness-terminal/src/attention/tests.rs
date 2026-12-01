use super::*;

#[test]
fn a_person_holding_the_terminal_holds_the_right_to_type_into_it() {
    assert!(AttentionState::new(Attention::UserTakeover, WriteLease::Human).is_ok());
    assert_eq!(
        AttentionState::new(Attention::UserTakeover, WriteLease::Agent),
        Err(InvalidAttentionStateError)
    );
    assert_eq!(
        AttentionState::new(Attention::Background, WriteLease::Human),
        Err(InvalidAttentionStateError)
    );
    assert!(AttentionState::new(Attention::AgentWait, WriteLease::Agent).is_ok());
}

#[test]
fn giving_up_a_terminal_gives_up_only_what_the_one_giving_it_up_held() {
    let taken_over =
        AttentionState::new(Attention::UserTakeover, WriteLease::Human).expect("a person holding the terminal");
    assert_eq!(taken_over.cancelled_by(ActorRole::Human), AttentionState::idle());
    assert_eq!(taken_over.cancelled_by(ActorRole::Agent), taken_over);

    let waiting =
        AttentionState::new(Attention::AgentWait, WriteLease::Agent).expect("the model waiting on the terminal");
    assert_eq!(waiting.cancelled_by(ActorRole::Agent), AttentionState::idle());
    assert_eq!(waiting.cancelled_by(ActorRole::Human), waiting);
}

#[test]
fn an_idle_terminal_stays_idle_however_many_times_it_is_given_up() {
    for actor in [ActorRole::Human, ActorRole::Agent] {
        assert_eq!(AttentionState::idle().cancelled_by(actor), AttentionState::idle());
    }
}
