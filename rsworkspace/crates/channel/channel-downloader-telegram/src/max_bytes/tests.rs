use super::MaxBytes;

#[test]
fn the_limit_defaults_to_the_bot_apis_and_refuses_anything_but_a_positive_count() {
    assert_eq!(MaxBytes::default().get(), 20 * 1024 * 1024);
    assert_eq!("1024".parse::<MaxBytes>().expect("a limit").get(), 1024);
    for bad in ["0", "-1", "ten", "1.5"] {
        assert!(bad.parse::<MaxBytes>().is_err(), "{bad} is not a limit");
    }
}
