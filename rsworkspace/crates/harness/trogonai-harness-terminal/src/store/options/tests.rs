use super::*;

#[test]
fn defaults_validate() {
    assert_eq!(Options::default().validate(), Ok(()));
}

#[test]
fn a_zero_limit_is_refused() {
    assert_eq!(
        Options {
            per_session_limit: 0,
            ..Options::default()
        }
        .validate(),
        Err(InvalidStoreOptionsError)
    );
    assert_eq!(
        Options {
            profile_limit: 0,
            ..Options::default()
        }
        .validate(),
        Err(InvalidStoreOptionsError)
    );
    assert_eq!(
        Options {
            segment_bytes: 0,
            ..Options::default()
        }
        .validate(),
        Err(InvalidStoreOptionsError)
    );
}

#[test]
fn a_per_session_limit_over_the_profile_limit_is_refused() {
    assert_eq!(
        Options {
            per_session_limit: 2,
            profile_limit: 1,
            ..Options::default()
        }
        .validate(),
        Err(InvalidStoreOptionsError)
    );
    assert_eq!(
        Options {
            per_session_limit: 1,
            profile_limit: 1,
            ..Options::default()
        }
        .validate(),
        Ok(())
    );
}
