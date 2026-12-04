use std::num::NonZeroU64;

use super::MaxBytes;

#[test]
fn a_limit_is_a_positive_count_of_bytes() {
    assert_eq!(MaxBytes::new(NonZeroU64::MIN).get(), 1);
    assert_eq!("1024".parse::<MaxBytes>().expect("a limit").get(), 1024);
    for bad in ["0", "-1", "ten", "1.5"] {
        assert!(bad.parse::<MaxBytes>().is_err(), "{bad} is not a limit");
    }
}
