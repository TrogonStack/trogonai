use super::*;

fn parse(extra: &[&str]) -> Result<Args, clap::Error> {
    let origin = ["worker", "--endpoint-origin", "https://sandbox.example"];
    Args::try_parse_from(origin.iter().chain(extra))
}

#[test]
fn the_guest_architecture_is_unset_by_default_and_must_be_known() -> Result<(), clap::Error> {
    assert_eq!(parse(&[])?.guest_architecture, None);
    for (name, architecture) in [("arm64", GuestArchitecture::Arm64), ("amd64", GuestArchitecture::Amd64)] {
        let args = parse(&["--guest-architecture", name])?;
        assert_eq!(args.guest_architecture, Some(architecture));
    }
    assert!(parse(&["--guest-architecture", "riscv64"]).is_err());
    Ok(())
}
