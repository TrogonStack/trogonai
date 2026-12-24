use super::*;

#[test]
fn byte_limits_preserve_zero_and_the_full_supported_range() {
    for bytes in [0, 1, 4096, usize::MAX] {
        assert_eq!(FileReadLimit::new(bytes).get(), bytes);
    }
}
