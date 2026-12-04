use super::*;

#[test]
fn a_host_with_no_process_groups_says_so_rather_than_failing_obscurely() {
    let spawned = futures_executor::block_on(NoForegroundChildren.spawn(Command::new("zsh")));
    assert_eq!(spawned.err(), Some(ForegroundChildError::Unsupported));
}
