use std::net::TcpStream;
use std::os::fd::OwnedFd;

use super::*;

#[test]
fn rejects_aliases_and_cross_subnet_destinations() -> io::Result<()> {
    let host = Ipv4Addr::new(192, 0, 2, 1);
    for guest in [host, Ipv4Addr::new(192, 0, 3, 2), Ipv4Addr::new(192, 0, 2, 255)] {
        let (port, _) = UnixDatagram::pair()?;
        assert!(Endpoint::new(port, host, guest, NonZeroU16::MIN, None).is_err());
    }
    Ok(())
}

#[test]
fn exchanges_bytes_with_only_the_configured_guest_listener() -> io::Result<()> {
    let (host_wire, guest_wire) = UnixDatagram::pair()?;
    let host_ip = Ipv4Addr::new(192, 0, 2, 1);
    let guest_ip = Ipv4Addr::new(192, 0, 2, 2);
    let port = NonZeroU16::MIN;
    let mut host = Endpoint::new(host_wire, host_ip, guest_ip, port, None)?;
    let mut nic = Ethernet::new(guest_wire)?;
    let mut guest = Interface::new(
        Config::new(EthernetAddress([2, 0, 0, 0, 0, 2]).into()),
        &mut nic,
        Instant::from_millis(0),
    );
    assign_address(&mut guest, guest_ip)?;
    let mut sockets = SocketSet::new(Vec::new());
    let buf = || tcp::SocketBuffer::new(vec![0; 1024]);
    let mut server = tcp::Socket::new(buf(), buf());
    server.listen(port.get()).map_err(io::Error::other)?;
    let handle = sockets.add(server);
    let mut caller = TcpStream::connect(host.listener.local_addr()?)?;
    assert_eq!(caller.peer_addr()?.ip(), Ipv4Addr::LOCALHOST);
    caller.write_all(b"ping")?;
    caller.shutdown(Shutdown::Write)?;
    caller.set_nonblocking(true)?;
    let start = Clock::now();
    let mut sent = Vec::new();
    let mut received = Vec::new();
    let mut eof = false;
    while start.elapsed().as_secs() < 2 && !eof {
        host.poll()?;
        guest.poll(
            Instant::from_millis(start.elapsed().as_millis() as i64),
            &mut nic,
            &mut sockets,
        );
        let s = sockets.get_mut::<tcp::Socket>(handle);
        if s.can_recv() {
            let mut bytes = [0; 16];
            let n = s.recv_slice(&mut bytes).map_err(io::Error::other)?;
            sent.extend_from_slice(&bytes[..n]);
        }
        if s.state() == tcp::State::CloseWait && s.can_send() {
            assert_eq!(sent, b"ping");
            s.send_slice(b"pong").map_err(io::Error::other)?;
            s.close();
        }
        let mut bytes = [0; 16];
        match caller.read(&mut bytes) {
            Ok(0) => eof = true,
            Ok(n) => received.extend_from_slice(&bytes[..n]),
            Err(err) if err.kind() == ErrorKind::WouldBlock => (),
            Err(err) => return Err(err),
        }
        std::thread::yield_now();
    }
    assert!(eof);
    assert_eq!(received, b"pong");
    Ok(())
}

#[test]
fn configured_guest_listener_forwards_bytes_and_half_close_to_host_loopback() -> io::Result<()> {
    let relay = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    relay.set_nonblocking(true)?;
    let relay_port = NonZeroU16::new(relay.local_addr()?.port()).ok_or_else(|| io::Error::other("zero port"))?;
    let guest_port = NonZeroU16::new(8180).ok_or_else(|| io::Error::other("zero port"))?;
    let guest = begin_guest_connection(Some((guest_port, relay_port)), guest_port.get())?;
    assert_guest_relay_round_trip(guest, || {
        let (peer, address) = relay.accept()?;
        assert_eq!(address.ip(), Ipv4Addr::LOCALHOST);
        Ok(peer.into())
    })
}

#[test]
fn configured_guest_listener_forwards_bytes_and_half_close_to_private_unix_socket() -> io::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("git.sock");
    let relay = std::os::unix::net::UnixListener::bind(&path)?;
    relay.set_nonblocking(true)?;
    let port = NonZeroU16::new(8181).ok_or_else(|| io::Error::other("zero port"))?;
    let mut guest = begin_guest_connection(None, port.get())?;
    guest
        .0
        .attach_unix_relay(Ipv4Addr::new(192, 0, 2, 1), port, path.clone())?;
    assert!(
        guest
            .0
            .attach_unix_relay(Ipv4Addr::new(192, 0, 2, 1), port, path)
            .is_err()
    );
    assert_guest_relay_round_trip(guest, || relay.accept().map(|(peer, _)| OwnedFd::from(peer).into()))
}

fn assert_guest_relay_round_trip(
    (mut endpoint, mut nic, mut guest, mut sockets, handle): (
        Endpoint,
        Ethernet,
        Interface,
        SocketSet<'static>,
        SocketHandle,
    ),
    accept: impl Fn() -> io::Result<Socket>,
) -> io::Result<()> {
    let start = Clock::now();
    let mut connection: Option<Socket> = None;
    let mut requested = false;
    let mut replied = false;
    let mut request = Vec::new();
    let mut response = Vec::new();
    while start.elapsed().as_secs() < 2 && response != b"fixture" {
        endpoint.poll()?;
        guest.poll(
            Instant::from_millis(start.elapsed().as_millis() as i64),
            &mut nic,
            &mut sockets,
        );
        let caller = sockets.get_mut::<tcp::Socket>(handle);
        if !requested && caller.can_send() {
            assert_eq!(caller.send_slice(&[0, 128, 255]).map_err(io::Error::other)?, 3);
            caller.close();
            requested = true;
        }
        if caller.can_recv() {
            let mut bytes = [0; 16];
            let n = caller.recv_slice(&mut bytes).map_err(io::Error::other)?;
            response.extend_from_slice(&bytes[..n]);
        }
        if connection.is_none() {
            match accept() {
                Ok(peer) => {
                    peer.set_nonblocking(true)?;
                    connection = Some(peer);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }
        if let Some(peer) = connection.as_mut()
            && !replied
        {
            let mut bytes = [0; 16];
            match peer.read(&mut bytes) {
                Ok(0) => {
                    assert_eq!(request, [0, 128, 255]);
                    peer.write_all(b"fixture")?;
                    peer.shutdown(Shutdown::Write)?;
                    replied = true;
                }
                Ok(n) => request.extend_from_slice(&bytes[..n]),
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(response, b"fixture");
    Ok(())
}

#[test]
fn denied_endpoint_does_not_connect_to_the_operator_relay() -> io::Result<()> {
    let relay = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    relay.set_nonblocking(true)?;
    let relay_port = NonZeroU16::new(relay.local_addr()?.port()).ok_or_else(|| io::Error::other("zero port"))?;
    let guest_port = NonZeroU16::new(8180).ok_or_else(|| io::Error::other("zero port"))?;
    for (ports, requested) in [
        (None, guest_port.get()),
        (Some((guest_port, relay_port)), guest_port.get() + 1),
    ] {
        let (mut endpoint, mut nic, mut guest, mut sockets, handle) = begin_guest_connection(ports, requested)?;
        let start = Clock::now();
        while start.elapsed().as_millis() < 100 {
            endpoint.poll()?;
            guest.poll(
                Instant::from_millis(start.elapsed().as_millis() as i64),
                &mut nic,
                &mut sockets,
            );
            assert!(!sockets.get::<tcp::Socket>(handle).can_send());
            assert_eq!(
                relay.accept().err().map(|error| error.kind()),
                Some(ErrorKind::WouldBlock)
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    Ok(())
}

fn begin_guest_connection(
    relay: Option<(NonZeroU16, NonZeroU16)>,
    port: u16,
) -> io::Result<(Endpoint, Ethernet, Interface, SocketSet<'static>, SocketHandle)> {
    let (host_wire, guest_wire) = UnixDatagram::pair()?;
    let host_ip = Ipv4Addr::new(192, 0, 2, 1);
    let guest_ip = Ipv4Addr::new(192, 0, 2, 2);
    let endpoint = Endpoint::new(host_wire, host_ip, guest_ip, NonZeroU16::MIN, relay)?;
    let mut nic = Ethernet::new(guest_wire)?;
    let mut guest = Interface::new(
        Config::new(EthernetAddress([2, 0, 0, 0, 0, 2]).into()),
        &mut nic,
        Instant::from_millis(0),
    );
    assign_address(&mut guest, guest_ip)?;
    let mut sockets = SocketSet::new(Vec::new());
    let buf = || tcp::SocketBuffer::new(vec![0; 1024]);
    let mut caller = tcp::Socket::new(buf(), buf());
    caller
        .connect(guest.context(), (host_ip, port), 12000)
        .map_err(io::Error::other)?;
    let handle = sockets.add(caller);
    Ok((endpoint, nic, guest, sockets, handle))
}
