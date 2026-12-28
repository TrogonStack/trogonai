use std::time::Duration;

use super::{DEFAULT_SCRIPT_COMMAND_TIMEOUT, MAX_SCRIPT_COMMAND_TIMEOUT, ScriptCommand};

#[test]
fn a_command_always_has_an_end() {
    let unbounded = ScriptCommand::new("make", None).expect("a command");
    assert_eq!(unbounded.timeout(), DEFAULT_SCRIPT_COMMAND_TIMEOUT);
    let named = ScriptCommand::new("make", Some(Duration::from_secs(3_600))).expect("a command");
    assert_eq!(named.timeout(), Duration::from_secs(3_600));
    let longest = ScriptCommand::new("make", Some(MAX_SCRIPT_COMMAND_TIMEOUT));
    assert!(longest.is_ok());
    let refused = ScriptCommand::new("make", Some(MAX_SCRIPT_COMMAND_TIMEOUT + Duration::from_secs(1)));
    assert!(refused.is_err_and(|reason| reason.contains("86400 seconds")));
}
