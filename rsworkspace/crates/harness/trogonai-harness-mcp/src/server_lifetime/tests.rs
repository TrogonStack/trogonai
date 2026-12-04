use super::*;

#[test]
fn identities_are_never_zero_and_never_reused() {
    let first = allocate_identity();
    let second = allocate_identity();
    assert_ne!(first, 0);
    assert_ne!(second, 0);
    assert_ne!(first, second);
}

#[test]
fn retiring_one_server_cancels_its_leases_without_retiring_another() {
    let first = Lifetime::default();
    let second = Lifetime::default();

    assert!(first.acquire());
    first.retire();
    assert!(!first.acquire());
    assert!(second.acquire());

    first.release();
    first.wait();
    assert!(first.settled());

    second.release();
    second.retire();
    second.wait();
    assert!(second.settled());
}
