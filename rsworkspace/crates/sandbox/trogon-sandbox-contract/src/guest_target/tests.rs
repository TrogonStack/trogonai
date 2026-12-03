use super::*;

#[test]
fn software_emulation_requires_an_explicit_request() {
    let soft = GuestRuntime {
        os: GuestOs::Darwin,
        architecture: GuestArchitecture::Arm64,
        execution_mode: GuestExecutionMode::Emulated,
        accelerator: None,
    };
    let mut target = GuestTarget {
        os: soft.os,
        architecture: soft.architecture,
        execution_mode: None,
        accelerator: None,
    };
    for mode in [None, Some(GuestExecutionMode::Native), Some(GuestExecutionMode::Wasm)] {
        target.execution_mode = mode;
        assert!(!target.matches(soft));
    }
    target.execution_mode = Some(GuestExecutionMode::Emulated);
    assert!(target.matches(soft));
    for mode in [GuestExecutionMode::Native, GuestExecutionMode::Wasm] {
        assert!(!target.matches(GuestRuntime {
            execution_mode: mode,
            ..soft
        }));
    }
    target.accelerator = Some(GuestAccelerator::Metal);
    assert!(!target.matches(soft));
}
