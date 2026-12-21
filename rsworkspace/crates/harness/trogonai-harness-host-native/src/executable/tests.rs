use super::*;

#[test]
fn this_program_can_report_its_own_executable_path() {
    NativeRunningExecutable::new()
        .path()
        .expect("a running process can find its own executable");
}
