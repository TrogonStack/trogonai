use super::Args;
use clap::{Parser as _, error::ErrorKind};
use std::net::SocketAddr;

const CHANNELS: [&str; 4] = [
    "--reverse-control",
    "127.0.0.1:8110",
    "--bootstrap-address",
    "127.0.0.1:8111",
];

fn parse(options: &[&str]) -> Result<Args, clap::Error> {
    Args::try_parse_from(std::iter::once("actor-agent").chain(options.iter().copied()))
}

#[test]
fn reverse_control_requires_both_typed_channel_addresses() -> Result<(), Box<dyn std::error::Error>> {
    for options in [&CHANNELS[..2], &CHANNELS[2..]] {
        assert_eq!(
            parse(options).err().map(|error| error.kind()),
            Some(ErrorKind::MissingRequiredArgument)
        );
    }
    for options in [
        ["--reverse-control", "invalid", "--bootstrap-address", "127.0.0.1:8111"],
        ["--reverse-control", "127.0.0.1:8110", "--bootstrap-address", "invalid"],
    ] {
        assert!(parse(&options).is_err());
    }
    let parsed = parse(&CHANNELS)?;
    assert_eq!(parsed.reverse_control, Some("127.0.0.1:8110".parse::<SocketAddr>()?));
    assert_eq!(parsed.bootstrap_address, Some("127.0.0.1:8111".parse::<SocketAddr>()?));
    Ok(())
}

#[test]
fn reverse_control_refuses_native_control_modes_in_either_argument_order() {
    for native in [
        vec!["--control-tls-dir", "not-opened"],
        vec!["--control-disk", "not-opened"],
        vec!["--discover-control-disk"],
        vec!["--vsock-port", "5000"],
    ] {
        for native_first in [false, true] {
            let options: Vec<_> = if native_first {
                native.iter().copied().chain(CHANNELS).collect()
            } else {
                CHANNELS.into_iter().chain(native.iter().copied()).collect()
            };
            assert_eq!(
                parse(&options).err().map(|error| error.kind()),
                Some(ErrorKind::ArgumentConflict)
            );
        }
    }
}

#[test]
fn native_control_modes_remain_available_without_reverse_transport() -> Result<(), Box<dyn std::error::Error>> {
    for native in [
        vec![],
        vec!["--control-tls-dir", "not-opened"],
        vec!["--control-disk", "not-opened"],
        vec!["--discover-control-disk"],
        vec!["--vsock-port", "5000"],
    ] {
        let parsed = parse(&native)?;
        assert!(parsed.reverse_control.is_none());
        assert!(parsed.bootstrap_address.is_none());
    }
    Ok(())
}
