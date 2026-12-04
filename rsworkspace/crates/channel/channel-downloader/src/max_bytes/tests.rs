use std::num::NonZeroU64;

use trogon_std::env::InMemoryEnv;

use super::MaxBytes;

#[test]
fn a_platform_default_is_whole_mebibytes() {
    assert_eq!(MaxBytes::mebibytes(20).get(), 20 * 1024 * 1024);
    assert_eq!(MaxBytes::mebibytes(0).get(), 1);
}

#[test]
fn a_limit_is_a_positive_count_of_bytes() {
    assert_eq!(MaxBytes::new(NonZeroU64::MIN).get(), 1);
    assert_eq!("1024".parse::<MaxBytes>().expect("a limit").get(), 1024);
    for bad in ["0", "-1", "ten", "1.5"] {
        assert!(bad.parse::<MaxBytes>().is_err(), "{bad} is not a limit");
    }
}

#[test]
fn the_limit_is_read_from_the_environment_or_defaults() {
    let default = MaxBytes::new(NonZeroU64::MIN);
    let env = InMemoryEnv::new();
    assert_eq!(MaxBytes::from_env(&env, default).expect("unset"), default);
    env.set("CHANNEL_MEDIA_MAX_BYTES", "2048");
    assert_eq!(MaxBytes::from_env(&env, default).expect("set").get(), 2048);
    env.set("CHANNEL_MEDIA_MAX_BYTES", "0");
    assert!(MaxBytes::from_env(&env, default).is_err());
}
