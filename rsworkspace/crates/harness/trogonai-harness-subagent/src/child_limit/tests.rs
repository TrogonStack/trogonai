use super::*;

#[test]
fn every_limit_is_read_back_from_the_code_it_is_reported_under() {
    for limit in ChildLimit::ALL {
        assert_eq!(ChildLimit::from_code(limit.code()), Some(limit));
    }
    assert_eq!(ChildLimit::from_code("host_failure"), None);
}

#[test]
fn every_limit_tells_the_model_what_to_do_instead() {
    for limit in ChildLimit::ALL {
        assert!(!limit.guidance().is_empty());
    }
}
