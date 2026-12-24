use super::Attributes;

#[test]
fn disabled_translation_fetch_defaults_follow_instruction_cache_control() {
    assert_eq!(Attributes::instruction_default(false).par(), 0x4400_0000_0000_0100);
    assert_eq!(Attributes::instruction_default(true).par(), 0xaa00_0000_0000_0100);
    assert_eq!(Attributes::device().par(), 0x100);
}
