use super::*;

#[test]
fn a_machine_with_accounts_answers_its_own() {
    let user = NativeCurrentProcess.user();
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        user.expect("a machine with accounts");
    } else {
        assert_eq!(user, Err(CurrentProcessError::Unsupported));
    }
}
