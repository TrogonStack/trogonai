use super::*;

#[test]
fn route_uses_one_host_destination_and_its_exact_gateway() {
    let bytes = route_request(libc::RTM_GET as u8, 42, 123);
    assert_eq!(bytes.len(), 124);
    assert_eq!(&bytes[92..100], &[16, 2, 0, 0, 192, 0, 2, 1]);
    assert_eq!(&bytes[108..116], &[16, 2, 0, 0, 10, 0, 2, 2]);
    assert!(verify_route(&bytes).is_ok());
    let mut wrong = bytes;
    wrong[115] = 3;
    assert!(verify_route(&wrong).is_err());
}

#[test]
fn route_acknowledgement_requires_pid_sequence_version_and_complete_frame() {
    let bytes = route_request(libc::RTM_ADD as u8, 42, 123);
    assert!(matches!(reply(&bytes, 42, 123), Ok(Some(_))));
    assert!(matches!(reply(&bytes, 43, 123), Ok(None)));
    assert!(matches!(reply(&bytes, 42, 124), Ok(None)));
    assert!(reply(&bytes[..123], 42, 123).is_err());
    let mut invalid = bytes;
    invalid[2] = 0;
    assert!(reply(&invalid, 42, 123).is_err());
}

#[test]
fn bringing_up_interface_preserves_all_prior_flags() {
    for flags in [0, 0x2, 0x40, 0x8000_u16 as i16, -1] {
        assert_eq!(enabled_flags(flags) & !1, flags & !1);
        assert_ne!(enabled_flags(flags) & 1, 0);
    }
}

#[test]
fn existing_route_requires_readback_of_the_expected_gateway() {
    let mut operations = Vec::new();
    let result = ensure_control_route(|kind, sequence| {
        operations.push(kind);
        if kind == libc::RTM_ADD as u8 {
            return Err(io::Error::from_raw_os_error(libc::EEXIST));
        }
        Ok(route_request(kind, sequence, 1))
    });
    assert!(result.is_ok());
    assert_eq!(operations, [libc::RTM_ADD as u8, libc::RTM_GET as u8]);
    let result = ensure_control_route(|kind, sequence| {
        if kind == libc::RTM_ADD as u8 {
            return Err(io::Error::from_raw_os_error(libc::EEXIST));
        }
        let mut bytes = route_request(kind, sequence, 1);
        bytes[115] = 3;
        Ok(bytes)
    });
    assert!(result.is_err());
}

#[test]
fn existing_route_must_be_up_and_forward_through_the_gateway() {
    for flags in [
        libc::RTF_HOST | libc::RTF_GATEWAY,
        libc::RTF_UP | libc::RTF_HOST,
        libc::RTF_UP | libc::RTF_HOST | libc::RTF_GATEWAY | libc::RTF_REJECT,
        libc::RTF_UP | libc::RTF_HOST | libc::RTF_GATEWAY | libc::RTF_BLACKHOLE,
    ] {
        let result = ensure_control_route(|kind, sequence| {
            if kind == libc::RTM_ADD as u8 {
                return Err(io::Error::from_raw_os_error(libc::EEXIST));
            }
            let mut bytes = route_request(kind, sequence, 1);
            bytes[8..12].copy_from_slice(&flags.to_ne_bytes());
            Ok(bytes)
        });
        assert!(result.is_err(), "unusable route flags {flags:#x} accepted");
    }
}

#[test]
fn route_failure_cannot_be_accepted_as_a_running_guest() {
    let mut operations = 0;
    let result = ensure_control_route(|_, _| {
        operations += 1;
        Err(io::Error::from_raw_os_error(libc::EPERM))
    });
    assert_eq!(result.err().and_then(|error| error.raw_os_error()), Some(libc::EPERM));
    assert_eq!(operations, 1);
}

#[test]
fn local_preview_address_is_configured_before_ethernet() -> io::Result<()> {
    let mut configured = Vec::new();
    configure_interfaces(|profile| {
        configured.push(profile);
        let alias = alias(profile);
        if profile == ManagedInterface::Loopback {
            assert_eq!(&alias.name[..4], &[b'l' as _, b'o' as _, b'0' as _, 0]);
            assert_eq!(alias.address.sin_addr.s_addr.to_ne_bytes(), [127, 0, 0, 1]);
            assert_eq!(alias.mask.sin_addr.s_addr.to_ne_bytes(), [255, 0, 0, 0]);
            assert_eq!(alias.broadcast.sin_family, 0);
            assert_eq!(alias.broadcast.sin_len, 0);
        }
        Ok(())
    })?;
    assert_eq!(configured, [ManagedInterface::Loopback, ManagedInterface::Ethernet]);
    Ok(())
}

#[test]
fn failed_loopback_configuration_prevents_ethernet_and_actor_startup() {
    let mut configured = Vec::new();
    let result = configure_interfaces(|profile| {
        configured.push(profile);
        Err(io::Error::from_raw_os_error(libc::EPERM))
    });
    assert_eq!(result.err().and_then(|error| error.raw_os_error()), Some(libc::EPERM));
    assert_eq!(configured, [ManagedInterface::Loopback]);
}

#[test]
fn address_has_darwin_length_and_network_byte_order() {
    let value = address(CONTROL);
    assert_eq!(value.sin_len, 16);
    assert_eq!(value.sin_family, 2);
    assert_eq!(value.sin_addr.s_addr.to_ne_bytes(), CONTROL);
    assert_eq!(size_of::<Alias>(), 64);
    assert_eq!(size_of::<libc::ifreq>(), 32);
}
