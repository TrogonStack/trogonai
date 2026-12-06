use super::*;

#[test]
fn reconstruction_budget_bounds_distinct_candidates_and_both_file_reads() {
    let mut budget = ReconstructionBudget::default();
    for index in 0..129 {
        let source = format!("r{index}");
        let admission = budget.admit_candidate(&source);
        if index < RECONSTRUCTION_CANDIDATE_LIMIT {
            assert_eq!(admission, ReconstructionAdmission::Admitted);
        } else {
            assert_eq!(admission, ReconstructionAdmission::Exhausted);
        }
    }
    assert_eq!(budget.admit_candidate("r0"), ReconstructionAdmission::Duplicate);
    assert!(budget.admit_reads(RECONSTRUCTION_READ_LIMIT - 4, 3));
    assert!(!budget.admit_reads(1, 1));
    assert_eq!(budget.admitted_read_bytes(), RECONSTRUCTION_READ_LIMIT - 1);
    assert!(budget.admit_reads(1, 0));
}

#[test]
fn native_hosts_still_load_project_instruction_files() {
    if cfg!(target_arch = "wasm32") {
        assert!(!loads_project_instruction_files());
    } else {
        assert!(loads_project_instruction_files());
    }
}
