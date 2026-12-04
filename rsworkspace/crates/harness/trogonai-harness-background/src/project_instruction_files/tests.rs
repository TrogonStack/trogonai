use super::*;

#[test]
fn native_hosts_still_load_project_instruction_files() {
    if cfg!(target_arch = "wasm32") {
        assert!(!loads_project_instruction_files());
    } else {
        assert!(loads_project_instruction_files());
    }
}
