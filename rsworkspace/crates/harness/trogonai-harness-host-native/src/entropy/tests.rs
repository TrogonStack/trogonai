use super::*;

#[test]
fn the_kernel_fills_every_byte_it_was_asked_for() {
    let entropy = SystemEntropy::open().expect("a machine has an entropy device");
    let mut bytes = [0_u8; 64];
    entropy.fill(&mut bytes);

    assert!(
        bytes.iter().any(|byte| *byte != 0),
        "sixty-four zeroes is what an unfilled buffer looks like"
    );
}

#[test]
fn two_names_asked_for_in_a_row_are_not_the_same_name() {
    let entropy = SystemEntropy::open().expect("a machine has an entropy device");
    let mut first = [0_u8; 16];
    let mut second = [0_u8; 16];
    entropy.fill(&mut first);
    entropy.fill(&mut second);

    assert_ne!(first, second);
}

#[test]
fn a_caller_that_wants_nothing_gets_nothing() {
    let entropy = SystemEntropy::open().expect("a machine has an entropy device");
    entropy.fill(&mut []);
}
