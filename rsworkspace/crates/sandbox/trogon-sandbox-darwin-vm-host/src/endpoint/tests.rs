use super::*;

#[test]
fn rejects_aliases_and_cross_subnet_destinations() -> io::Result<()> {
    let host = Ipv4Addr::new(192, 0, 2, 1);
    for guest in [host, Ipv4Addr::new(192, 0, 3, 2), Ipv4Addr::new(192, 0, 2, 255)] {
        let (port, _) = UnixDatagram::pair()?;
        assert!(Endpoint::new(port, host, guest, NonZeroU16::MIN).is_err());
    }
    Ok(())
}

#[test]
fn exchanges_bytes_with_only_the_configured_guest_listener() -> io::Result<()> {
    let (host_wire, guest_wire) = UnixDatagram::pair()?;
    let host_ip = Ipv4Addr::new(192, 0, 2, 1);
    let guest_ip = Ipv4Addr::new(192, 0, 2, 2);
    let port = NonZeroU16::MIN;
    let mut host = Endpoint::new(host_wire, host_ip, guest_ip, port)?;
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
