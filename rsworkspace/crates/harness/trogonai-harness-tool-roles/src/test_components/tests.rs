use super::constants::{ARTIFACTS, shared::TOOL_COMPONENTS};

#[test]
fn artifacts_name_exactly_the_shared_tool_components() {
    let mut artifacts: Vec<&str> = ARTIFACTS.iter().map(|(_, component)| *component).collect();
    artifacts.sort_unstable();
    let mut shared = TOOL_COMPONENTS.to_vec();
    shared.sort_unstable();
    assert_eq!(artifacts, shared);
}
