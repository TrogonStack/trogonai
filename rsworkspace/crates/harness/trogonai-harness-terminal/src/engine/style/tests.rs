use super::*;

#[test]
fn every_flag_round_trips_through_its_own_bit() {
    let flags = StyleFlags {
        bold: true,
        dim: false,
        italic: true,
        underline: false,
        reverse: true,
        strike: false,
    };
    assert_eq!(StyleFlags::from_byte(flags.to_byte()), flags);
}

#[test]
fn a_byte_naming_no_flag_reads_as_no_flags() {
    assert_eq!(StyleFlags::from_byte(0b1100_0000), StyleFlags::default());
}
