use super::{ProcessCapabilities, parse_status};

#[test]
fn parses_every_capability_mask_of_a_proc_status_body() {
    let status = "Name:\tcat\nUmask:\t0022\nCapInh:\t0000000000000000\nCapPrm:\t00000000000000fb\n\
                  CapEff:\t00000000000000fb\nCapBnd:\t00000000000000fb\nCapAmb:\t0000000000000000\n";
    assert_eq!(
        parse_status(status),
        Some(ProcessCapabilities {
            effective: 0xfb,
            permitted: 0xfb,
            inheritable: 0,
            bounding: 0xfb,
            ambient: 0,
        })
    );
}

#[test]
fn a_missing_or_wider_mask_is_not_accepted() {
    for status in [
        "CapEff:\t00000000000000fb\nCapInh:\t0\nCapBnd:\t00000000000000fb\nCapAmb:\t0\n",
        "CapPrm:\t00000000000000fb\nCapEff:\t00000000000000fb\nCapBnd:\t00000000000000fb\nCapAmb:\t0\n",
        "CapPrm:\t00000000000000fb\nCapEff:\t00000000000000fb\nCapInh:\t0\nCapBnd:\t00000000000000fb\n",
        "CapPrm:\t00000000000000fb\nCapEff:\t00000000000000fb\nCapInh:\t0\nCapBnd:\t00000000000000fb\nCapAmb:\t\n",
        "CapPrm:\t00000000000000fb\nCapEff:\t00000000000000fb\nCapInh:\t0\nCapBnd:\t00000000000000fg\nCapAmb:\t0000000000000000\n",
        "CapPrm:\t10000000000000000\nCapEff:\t00000000000000fb\nCapInh:\t0\nCapBnd:\t00000000000000fb\nCapAmb:\t0\n",
        "CapPrm:\tzzzzzzzzzzzzzzzz\nCapEff:\t00000000000000fb\nCapInh:\t0\nCapBnd:\t00000000000000fb\nCapAmb:\t0\n",
    ] {
        assert_eq!(parse_status(status), None, "accepted {status:?}");
    }
}

#[test]
fn a_mask_that_appears_twice_is_not_evidence() {
    for status in [
        "CapInh:\t0000000000000000\nCapPrm:\t00000000000000fb\nCapEff:\t00000000000000fb\n\
         CapEff:\t0000000000000000\nCapBnd:\t00000000000000fb\nCapAmb:\t0000000000000000\n",
        "CapInh:\t0000000000000000\nCapInh:\t0000000000000000\nCapPrm:\t00000000000000fb\n\
         CapEff:\t00000000000000fb\nCapBnd:\t00000000000000fb\nCapAmb:\t0000000000000000\n",
        "CapInh:\t0\nCapPrm:\t00000000000000fb\nCapEff:\t00000000000000fb\n\
         CapBnd:\t00000000000000fb\nCapBnd:\t0000000000000000\nCapAmb:\t0\n",
    ] {
        assert_eq!(parse_status(status), None, "accepted {status:?}");
    }
}
