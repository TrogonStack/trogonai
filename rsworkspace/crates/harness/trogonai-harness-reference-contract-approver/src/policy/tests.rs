use super::*;

fn draft<'a>(programs: &'a [&'a str], protected: usize, max_attempts: u8) -> Draft<'a> {
    Draft {
        programs,
        protected,
        max_attempts,
    }
}

#[test]
fn a_bounded_contract_over_build_tools_is_approved() {
    assert_eq!(review(&draft(&["cargo", "npm"], 1, 3)), Ok(()));
}

#[test]
fn a_check_that_runs_an_unlisted_program_is_refused() {
    let reason = review(&draft(&["cargo", "sh"], 1, 3)).unwrap_err();
    assert!(reason.contains("`sh`"), "{reason}");
}

#[test]
fn a_contract_that_protects_nothing_is_refused() {
    assert!(review(&draft(&["cargo"], 0, 3)).is_err());
}

#[test]
fn a_contract_with_too_many_claims_is_refused() {
    assert!(review(&draft(&["cargo"], 1, MAX_ATTEMPTS + 1)).is_err());
}
