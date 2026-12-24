use super::*;

fn request() -> Request {
    Request {
        query: String::from("query"),
        allowed_domains: vec![String::from("allowed")],
        ..Request::default()
    }
}

#[test]
fn the_limit_is_met_by_the_bytes_that_were_counted_and_not_one_more() {
    let overhead = "system".len();

    assert!(search_worker_input_fits(overhead, &request(), 18));
    assert!(!search_worker_input_fits(overhead, &request(), 17));
}

#[test]
fn a_total_too_large_to_add_up_is_over_every_limit() {
    assert!(!search_worker_input_fits(usize::MAX, &request(), usize::MAX));
}
