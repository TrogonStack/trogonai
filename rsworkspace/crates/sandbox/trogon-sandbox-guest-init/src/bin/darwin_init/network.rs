#[path = "managed_interface.rs"]
mod managed_interface;

use managed_interface::ManagedInterface;

use std::io::{self, Read as _, Write as _};
use std::mem::{size_of, zeroed};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::time::{Duration, Instant};

const GET_FLAGS: libc::c_ulong = 0xc020_6911;
const SET_FLAGS: libc::c_ulong = 0x8020_6910;
const ADD_ADDRESS: libc::c_ulong = 0x8040_691a;
const CONTROL: [u8; 4] = [192, 0, 2, 1];
const GATEWAY: [u8; 4] = [10, 0, 2, 2];

#[repr(C)]
struct Alias {
    name: [libc::c_char; libc::IFNAMSIZ],
    address: libc::sockaddr_in,
    broadcast: libc::sockaddr_in,
    mask: libc::sockaddr_in,
}

fn name(profile: ManagedInterface) -> [libc::c_char; libc::IFNAMSIZ] {
    let mut name = [0; libc::IFNAMSIZ];
    for (output, input) in name.iter_mut().zip(profile.name().to_bytes()) {
        *output = *input as libc::c_char;
    }
    name
}

fn address(bytes: [u8; 4]) -> libc::sockaddr_in {
    // All padding must be initialized before passing the Darwin ABI structure.
    let mut value: libc::sockaddr_in = unsafe { zeroed() };
    value.sin_len = size_of::<libc::sockaddr_in>() as u8;
    value.sin_family = libc::AF_INET as u8;
    value.sin_addr.s_addr = u32::from_ne_bytes(bytes);
    value
}

fn socket(family: libc::c_int, kind: libc::c_int) -> io::Result<OwnedFd> {
    let fd = unsafe { libc::socket(family, kind, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn enabled_flags(flags: libc::c_short) -> libc::c_short {
    flags | libc::IFF_UP as libc::c_short
}

fn interface(profile: ManagedInterface) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while unsafe { libc::if_nametoindex(profile.name().as_ptr()) } == 0 {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "managed guest interface is unavailable",
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let fd = socket(libc::AF_INET, libc::SOCK_DGRAM)?;
    let mut flags: libc::ifreq = unsafe { zeroed() };
    flags.ifr_name = name(profile);
    if unsafe { libc::ioctl(fd.as_raw_fd(), GET_FLAGS, &mut flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    flags.ifr_ifru.ifru_flags = enabled_flags(unsafe { flags.ifr_ifru.ifru_flags });
    if unsafe { libc::ioctl(fd.as_raw_fd(), SET_FLAGS, &flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let alias = alias(profile);
    if unsafe { libc::ioctl(fd.as_raw_fd(), ADD_ADDRESS, &alias) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn route_request(kind: u8, sequence: i32, pid: i32) -> Vec<u8> {
    let mut header: libc::rt_msghdr = unsafe { zeroed() };
    header.rtm_msglen = (size_of::<libc::rt_msghdr>() + 2 * size_of::<libc::sockaddr_in>()) as u16;
    header.rtm_version = libc::RTM_VERSION as u8;
    header.rtm_type = kind;
    header.rtm_flags = libc::RTF_UP | libc::RTF_HOST | libc::RTF_GATEWAY | libc::RTF_STATIC;
    header.rtm_addrs = libc::RTA_DST | libc::RTA_GATEWAY;
    header.rtm_seq = sequence;
    header.rtm_pid = pid;
    let mut bytes = vec![0; usize::from(header.rtm_msglen)];
    bytes[0..2].copy_from_slice(&header.rtm_msglen.to_ne_bytes());
    bytes[2] = header.rtm_version;
    bytes[3] = header.rtm_type;
    for (offset, value) in [
        (std::mem::offset_of!(libc::rt_msghdr, rtm_flags), header.rtm_flags),
        (std::mem::offset_of!(libc::rt_msghdr, rtm_addrs), header.rtm_addrs),
        (std::mem::offset_of!(libc::rt_msghdr, rtm_pid), header.rtm_pid),
        (std::mem::offset_of!(libc::rt_msghdr, rtm_seq), header.rtm_seq),
    ] {
        bytes[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
    }
    for (index, endpoint) in [CONTROL, GATEWAY].into_iter().enumerate() {
        let offset = size_of::<libc::rt_msghdr>() + index * size_of::<libc::sockaddr_in>();
        bytes[offset] = 16;
        bytes[offset + 1] = libc::AF_INET as u8;
        bytes[offset + 4..offset + 8].copy_from_slice(&endpoint);
    }
    bytes
}

fn reply(bytes: &[u8], sequence: i32, pid: i32) -> io::Result<Option<libc::rt_msghdr>> {
    if bytes.len() < size_of::<libc::rt_msghdr>() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "short route response"));
    }
    let header = unsafe { bytes.as_ptr().cast::<libc::rt_msghdr>().read_unaligned() };
    if usize::from(header.rtm_msglen) != bytes.len() || header.rtm_version != libc::RTM_VERSION as u8 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid route response"));
    }
    Ok((header.rtm_seq == sequence && header.rtm_pid == pid).then_some(header))
}

fn exchange(stream: &mut std::fs::File, kind: u8, sequence: i32) -> io::Result<Vec<u8>> {
    let pid = unsafe { libc::getpid() };
    stream.write_all(&route_request(kind, sequence, pid))?;
    let mut bytes = [0; 4096];
    for _ in 0..32 {
        let count = stream.read(&mut bytes)?;
        if let Some(header) = reply(&bytes[..count], sequence, pid)? {
            if header.rtm_errno != 0 {
                return Err(io::Error::from_raw_os_error(header.rtm_errno));
            }
            return Ok(bytes[..count].to_vec());
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "route response count exceeded",
    ))
}

fn verify_route(bytes: &[u8]) -> io::Result<()> {
    if bytes.len() < size_of::<libc::rt_msghdr>() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "short route response"));
    }
    let header = unsafe { bytes.as_ptr().cast::<libc::rt_msghdr>().read_unaligned() };
    let mut cursor = size_of::<libc::rt_msghdr>();
    let mut actual = [None, None];
    for bit in 0..libc::RTAX_MAX {
        if header.rtm_addrs & (1 << bit) == 0 {
            continue;
        }
        let length = usize::from(
            *bytes
                .get(cursor)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing route address"))?,
        );
        if length < 2 || cursor + length > bytes.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid route address"));
        }
        if bit < 2 && length == 16 && bytes[cursor + 1] == libc::AF_INET as u8 {
            actual[bit as usize] = Some(&bytes[cursor + 4..cursor + 8]);
        }
        cursor += (length + 3) & !3;
    }
    let required = libc::RTF_UP | libc::RTF_HOST | libc::RTF_GATEWAY;
    let unusable = libc::RTF_REJECT | libc::RTF_BLACKHOLE;
    if actual != [Some(CONTROL.as_slice()), Some(GATEWAY.as_slice())]
        || header.rtm_flags & required != required
        || header.rtm_flags & unusable != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "existing control route differs",
        ));
    }
    Ok(())
}

fn alias(profile: ManagedInterface) -> Alias {
    Alias {
        name: name(profile),
        address: address(profile.address().octets()),
        broadcast: profile
            .broadcast()
            .map_or_else(|| unsafe { zeroed() }, |value| address(value.octets())),
        mask: address(profile.netmask().octets()),
    }
}

fn configure_interfaces(mut configure: impl FnMut(ManagedInterface) -> io::Result<()>) -> io::Result<()> {
    configure(ManagedInterface::Loopback)?;
    configure(ManagedInterface::Ethernet)
}

pub(super) fn configure() -> io::Result<()> {
    configure_interfaces(interface)?;
    let fd = socket(libc::PF_ROUTE, libc::SOCK_RAW)?;
    let timeout = libc::timeval { tv_sec: 1, tv_usec: 0 };
    if unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&raw const timeout).cast(),
            size_of::<libc::timeval>() as _,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut stream = std::fs::File::from(fd);
    ensure_control_route(|kind, sequence| exchange(&mut stream, kind, sequence))
}

fn ensure_control_route(mut request: impl FnMut(u8, i32) -> io::Result<Vec<u8>>) -> io::Result<()> {
    match request(libc::RTM_ADD as u8, 1) {
        Ok(_) => {}
        Err(error) if error.raw_os_error() == Some(libc::EEXIST) => {}
        Err(error) => return Err(error),
    }
    verify_route(&request(libc::RTM_GET as u8, 2)?)
}

#[cfg(test)]
mod tests {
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
}
