use std::sync::Arc;

use trogonai_harness_host::trace::{CapturingTraceSink, Tracer};

use super::*;

#[test]
fn reconstruction_budget_logs_when_the_candidate_cap_is_full() {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled().with_sink(sink.clone());
    let mut budget = ReconstructionBudget::default();
    for index in 0..CANDIDATE_LIMIT {
        assert_eq!(
            budget.admit_candidate(&format!("r{index}"), Some(&tracer)),
            Admission::Admitted
        );
    }
    assert_eq!(budget.admit_candidate("overflow", Some(&tracer)), Admission::Exhausted);
    assert!(
        sink.written()
            .contains("reconstruction_work_omitted reason=selection_cap candidates=128")
    );
}

#[test]
fn reconstruction_budget_logs_when_read_work_no_longer_fits() {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled().with_sink(sink.clone());
    let mut budget = ReconstructionBudget::default();
    assert!(!budget.admit_reads(READ_LIMIT, 1, Some(&tracer)));
    assert!(
        sink.written()
            .contains("reconstruction_work_omitted reason=oversized admitted_read_bytes=0 validation_bytes=")
    );
}

#[test]
fn reconstruction_budget_bounds_distinct_candidates_and_both_file_reads() {
    let mut budget = ReconstructionBudget::default();
    for index in 0..129 {
        let source = format!("r{index}");
        let admission = budget.admit_candidate(&source, None);
        if index < 128 {
            assert_eq!(admission, Admission::Admitted);
        } else {
            assert_eq!(admission, Admission::Exhausted);
        }
    }
    assert_eq!(budget.admit_candidate("r0", None), Admission::Duplicate);
    assert!(budget.admit_reads(READ_LIMIT - 4, 3, None));
    assert!(!budget.admit_reads(1, 1, None));
    assert_eq!(budget.admitted_read_bytes(), READ_LIMIT - 1);
    assert!(budget.admit_reads(1, 0, None));
}
