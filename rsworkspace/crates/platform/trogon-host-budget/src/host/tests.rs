#[test]
fn reads_psi_some_avg10() {
    let text = "some avg10=12.50 avg60=3.00 avg300=1.00 total=1\nfull avg10=1.00 avg60=0 avg300=0 total=1\n";
    assert_eq!(super::parse_psi_some_avg10(text), Some(12.5));
}
