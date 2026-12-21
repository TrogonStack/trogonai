use super::*;

#[test]
fn a_condition_that_carries_nothing_is_still_written_as_an_object() {
    assert_eq!(
        serde_json::to_string(&ReturnCondition::Started).expect("a condition writes down"),
        r#"{"started":{}}"#
    );
    assert_eq!(
        serde_json::to_string(&ReturnCondition::Exit).expect("a condition writes down"),
        r#"{"exit":{}}"#
    );
}

#[test]
fn a_condition_that_carries_something_is_written_beside_its_name() {
    let quiet = ReturnCondition::Quiet(NonZeroU64::new(250).expect("a quiet spell"));
    let written = serde_json::to_string(&quiet).expect("a condition writes down");
    assert_eq!(written, r#"{"quiet":250}"#);
    assert_eq!(
        serde_json::from_str::<ReturnCondition>(&written).expect("and reads back"),
        quiet
    );
}

#[test]
fn a_quiet_spell_of_no_length_is_refused_on_the_way_in() {
    assert!(serde_json::from_str::<ReturnCondition>(r#"{"quiet":0}"#).is_err());
}

#[test]
fn a_shell_is_written_the_way_the_contract_writes_it() {
    assert_eq!(
        serde_json::to_string(&ShellSpec::UserLogin).expect("a shell writes down"),
        r#"{"user_login":{}}"#
    );
    let named = ShellSpec::Executable {
        path: ShellPath::new("/bin/sh").expect("a shell that lives somewhere"),
        clean_start: true,
    };
    let written = serde_json::to_string(&named).expect("a shell writes down");
    assert_eq!(written, r#"{"executable":{"path":"/bin/sh","clean_start":true}}"#);
    assert_eq!(
        serde_json::from_str::<ShellSpec>(&written).expect("and reads back"),
        named
    );
}

#[test]
fn a_schedule_is_the_milliseconds_between_checks() {
    let schedule = PollSchedule::every_ms(NonZeroU64::new(10).expect("a gap"));
    let written = serde_json::to_string(&schedule).expect("a schedule writes down");
    assert_eq!(written, r#"{"interval_ms":10}"#);
    assert_eq!(
        serde_json::from_str::<PollSchedule>(&written).expect("and reads back"),
        schedule
    );
    assert!(serde_json::from_str::<PollSchedule>(r#"{"interval_ms":0}"#).is_err());
}

fn ms(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("a duration that is not zero")
}

#[test]
fn only_starting_answers_without_waiting() {
    assert!(ReturnCondition::Started.is_immediate());
    assert!(!ReturnCondition::Exit.is_immediate());
    assert!(!ReturnCondition::Quiet(ms(500)).is_immediate());
    assert!(!ReturnCondition::Match(MatchPattern::new("$ ").expect("a pattern")).is_immediate());
}

#[test]
fn a_schedule_reads_back_the_interval_it_was_given() {
    assert_eq!(PollSchedule::every_ms(ms(250)).interval_ms(), 250);
}

#[test]
fn a_backend_is_written_under_its_name() {
    assert_eq!(Backend::Native.label(), "native");
    assert_eq!(Backend::Tmux.label(), "tmux");
}
