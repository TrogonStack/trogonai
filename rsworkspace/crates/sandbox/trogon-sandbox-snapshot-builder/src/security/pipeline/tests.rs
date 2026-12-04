use super::*;

#[test]
fn a_failed_sbom_fails_the_pipeline_by_default() {
    for error in [SyftError::NotInstalled, SyftError::Failed("boom".to_string())] {
        assert!(matches!(
            sbom_or_skip(Err(error), SbomRequirement::Required),
            Err(SecurityError::Syft(_))
        ));
    }
}

#[test]
fn a_failed_sbom_is_skipped_only_when_the_operator_allows_it() {
    assert!(matches!(
        sbom_or_skip(Err(SyftError::NotInstalled), SbomRequirement::Optional),
        Ok(None)
    ));
}

#[test]
fn a_generated_sbom_is_attached_under_either_requirement() {
    for requirement in [SbomRequirement::Required, SbomRequirement::Optional] {
        assert!(matches!(sbom_or_skip(Ok(vec![1]), requirement), Ok(Some(_))));
    }
}
