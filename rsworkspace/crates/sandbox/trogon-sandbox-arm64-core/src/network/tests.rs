use super::*;
use std::net::Ipv4Addr;

struct Guest {
    iface: Interface,
    ethernet: Ethernet,
    sockets: SocketSet<'static>,
    handle: SocketHandle,
}

impl Guest {
    fn open(destination: Ipv4Addr, port: u16) -> Result<Self, Fault> {
        let mut ethernet = Ethernet::default();
        let mut iface = Interface::new(Config::new(GUEST_MAC.into()), &mut ethernet, Instant::from_millis(0));
        iface.update_ip_addrs(|addrs| addrs.extend([IpCidr::new(GUEST.into(), 24)]));
        iface
            .routes_mut()
            .add_default_ipv4_route(GATEWAY)
            .map_err(|_| Fault::Device)?;
        let mut sockets = SocketSet::new(Vec::new());
        let buffer = || tcp::SocketBuffer::new(vec![0; WINDOW]);
        let mut socket = tcp::Socket::new(buffer(), buffer());
        socket
            .connect(iface.context(), (destination, port), 52500)
            .map_err(|_| Fault::Device)?;
        let handle = sockets.add(socket);
        Ok(Self {
            iface,
            ethernet,
            sockets,
            handle,
        })
    }

    fn socket(&mut self) -> &mut tcp::Socket<'static> {
        self.sockets.get_mut(self.handle)
    }

    fn exchange(&mut self, network: &mut Network, clock: i64) {
        let now = Instant::from_millis(clock);
        while let Some(frame) = network.guest_output().pop_front() {
            self.ethernet.input = Some(frame);
            self.iface
                .poll_ingress_single(now, &mut self.ethernet, &mut self.sockets);
        }
        self.iface.poll(now, &mut self.ethernet, &mut self.sockets);
        while let Some(frame) = self.ethernet.output.pop_front() {
            network.receive(frame);
        }
        network.poll(clock as f64);
    }
}

#[test]
fn denied_relay_stream_resets_the_guest_connection() -> Result<(), Fault> {
    let mut network = Network::new(2)?;
    let mut guest = Guest::open(GATEWAY, 8080)?;
    for tick in 0..15 {
        guest.exchange(&mut network, tick * 20);
    }
    let connect = network.outbound.pop_front().ok_or(Fault::Device)?;
    assert_eq!(connect[0], 1);
    network.push(&wisp(4, 1, &[0x48]));
    for tick in 15..30 {
        guest.exchange(&mut network, tick * 20);
    }
    assert_eq!(guest.socket().state(), tcp::State::Closed);
    assert!(!network.busy());
    Ok(())
}

#[test]
fn restored_dns_addresses_keep_the_same_relay_destination() -> Result<(), Fault> {
    let mut saved = vec!["build.example".to_owned()];
    let mut network = Network::new(1)?;
    network.exchange_names(&mut saved);
    let ip = Ipv4Addr::new(198, 18, 0, 1);
    assert_eq!(network.names.destination(ip).as_deref(), Some("build.example"));
    assert!(saved.is_empty());
    network.exchange_names(&mut saved);
    assert_eq!(saved, ["build.example"]);
    Ok(())
}

#[test]
fn ethernet_tcp_reaches_only_the_wisp_host_and_respects_credit() -> Result<(), Fault> {
    let mut network = Network::new(42)?;
    let mut guest = Guest::open(Ipv4Addr::new(192, 0, 2, 1), 8110)?;
    for step in 0..20 {
        guest.exchange(&mut network, step * 25);
    }
    let connect = network.outbound.pop_front().ok_or(Fault::Device)?;
    assert_eq!(&connect[..8], &[1, 1, 0, 0, 0, 1, 0xae, 0x1f]);
    assert_eq!(&connect[8..], b"192.0.2.1");
    assert!(network.busy());
    assert_eq!(guest.socket().send_slice(b"lease").map_err(|_| Fault::Device)?, 5);
    for step in 20..30 {
        guest.exchange(&mut network, step * 25);
    }
    assert!(network.outbound.is_empty());
    network.push(&wisp(3, 1, &1u32.to_le_bytes()));
    guest.exchange(&mut network, 750);
    assert_eq!(network.outbound.pop_front(), Some(wisp(2, 1, b"lease")));
    assert!(network.room(1) >= 6);
    network.push(&wisp(2, 1, b"result"));
    network.push(&wisp(4, 1, &[2]));
    for step in 31..60 {
        guest.exchange(&mut network, step * 25);
    }
    let mut bytes = [0; 10];
    let got = guest.socket().recv_slice(&mut bytes).map_err(|_| Fault::Device)?;
    assert_eq!(&bytes[..got], b"result");
    assert_eq!(network.room(1), -1);
    guest.socket().close();
    for step in 60..90 {
        guest.exchange(&mut network, step * 25);
    }
    assert!(!network.busy());
    Ok(())
}
