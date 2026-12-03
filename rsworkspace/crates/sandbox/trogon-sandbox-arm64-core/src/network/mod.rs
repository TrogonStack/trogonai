mod ethernet;
mod services;

use crate::Fault;
use ethernet::{Ethernet, QUEUE_LIMIT};
use services::{DNS, GATEWAY, GUEST, GUEST_MAC, HOST_MAC, Names};
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::socket::tcp;
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{EthernetFrame, EthernetProtocol, IpCidr, IpProtocol, Ipv4Packet, TcpPacket};
use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddrV4;

const MAX_STREAMS: usize = 32;
const WINDOW: usize = 32 * 1024;
const CHUNK: usize = 8192;

struct Stream {
    handle: SocketHandle,
    source: u16,
    destination: SocketAddrV4,
    opened: bool,
    closed: bool,
    credits: u32,
    started: Instant,
}

pub(crate) struct Network {
    ethernet: Ethernet,
    iface: Interface,
    sockets: SocketSet<'static>,
    names: Names,
    streams: BTreeMap<u32, Stream>,
    next_id: u32,
    initial_credits: u32,
    now: Instant,
    pub(crate) outbound: VecDeque<Vec<u8>>,
}

fn wisp(kind: u8, id: u32, data: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(5 + data.len());
    frame.push(kind);
    frame.extend(id.to_le_bytes());
    frame.extend(data);
    frame
}

fn syn(frame: &[u8]) -> Option<(u16, SocketAddrV4)> {
    let link = EthernetFrame::new_checked(frame).ok()?;
    if link.ethertype() != EthernetProtocol::Ipv4 || link.src_addr() != GUEST_MAC || link.dst_addr() != HOST_MAC {
        return None;
    }
    let ip = Ipv4Packet::new_checked(link.payload()).ok()?;
    let dst = ip.dst_addr();
    if ip.src_addr() != GUEST
        || dst.is_unspecified()
        || dst.is_multicast()
        || dst.is_broadcast()
        || ip.next_header() != IpProtocol::Tcp
        || ip.more_frags()
        || ip.frag_offset() != 0
        || !ip.verify_checksum()
    {
        return None;
    }
    let tcp = TcpPacket::new_checked(ip.payload()).ok()?;
    if !tcp.syn()
        || tcp.ack()
        || tcp.rst()
        || tcp.fin()
        || tcp.src_port() == 0
        || tcp.dst_port() == 0
        || !tcp.verify_checksum(&GUEST.into(), &dst.into())
    {
        return None;
    }
    Some((tcp.src_port(), SocketAddrV4::new(dst, tcp.dst_port())))
}

impl Network {
    pub(crate) fn new(seed: u64) -> Result<Self, Fault> {
        let mut ethernet = Ethernet::default();
        let mut config = Config::new(HOST_MAC.into());
        config.random_seed = seed;
        let now = Instant::from_millis(0);
        let mut iface = Interface::new(config, &mut ethernet, now);
        iface.update_ip_addrs(|addrs| addrs.extend([IpCidr::new(GATEWAY.into(), 24), IpCidr::new(DNS.into(), 32)]));
        iface
            .routes_mut()
            .add_default_ipv4_route(GATEWAY)
            .map_err(|_| Fault::Device)?;
        iface.set_any_ip(true);
        Ok(Self {
            iface,
            ethernet,
            now,
            names: Names::default(),
            sockets: SocketSet::new(Vec::new()),
            streams: BTreeMap::new(),
            next_id: 1,
            initial_credits: 0,
            outbound: VecDeque::new(),
        })
    }

    pub(crate) fn exchange_names(&mut self, saved: &mut Vec<String>) {
        std::mem::swap(&mut self.names.0, saved);
    }

    pub(crate) fn can_receive(&self) -> bool {
        self.ethernet.input.is_none() && self.ethernet.output.len() < QUEUE_LIMIT
    }
    pub(crate) fn guest_output(&mut self) -> &mut VecDeque<Vec<u8>> {
        &mut self.ethernet.output
    }

    pub(crate) fn receive(&mut self, frame: Vec<u8>) {
        if !self.can_receive() || frame.len() > 1518 {
            return;
        }
        if let Some(reply) = self.names.local_response(&frame) {
            self.ethernet.output.push_back(reply);
            return;
        }
        let Ok(link) = EthernetFrame::new_checked(&frame) else {
            return;
        };
        if link.src_addr() != GUEST_MAC {
            return;
        }
        if let Some((source, destination)) = syn(&frame) {
            self.listen(source, destination);
        }
        self.ethernet.input = Some(frame);
        self.iface
            .poll_ingress_single(self.now, &mut self.ethernet, &mut self.sockets);
    }

    fn listen(&mut self, source: u16, destination: SocketAddrV4) {
        if self.streams.len() >= MAX_STREAMS
            || self
                .streams
                .values()
                .any(|s| (s.source, s.destination) == (source, destination))
        {
            return;
        }
        let buffer = || tcp::SocketBuffer::new(vec![0; WINDOW]);
        let mut socket = tcp::Socket::new(buffer(), buffer());
        if socket.listen((*destination.ip(), destination.port())).is_err() {
            return;
        }
        let id = self.next_id;
        while self.streams.contains_key(&self.next_id) || self.next_id == id {
            self.next_id = self.next_id.wrapping_add(1).max(1);
        }
        self.streams.insert(
            id,
            Stream {
                handle: self.sockets.add(socket),
                source,
                destination,
                opened: false,
                closed: false,
                credits: self.initial_credits,
                started: self.now,
            },
        );
    }

    pub(crate) fn poll(&mut self, elapsed_ms: f64) {
        if elapsed_ms.is_finite() {
            self.now = self.now.max(Instant::from_millis(elapsed_ms.clamp(0.0, 1e12) as i64));
        }
        self.iface.poll_maintenance(self.now);
        self.streams.retain(|&id, stream| {
            let socket = self.sockets.get_mut::<tcp::Socket>(stream.handle);
            if self.outbound.len() < QUEUE_LIMIT {
                if !stream.opened && matches!(socket.state(), tcp::State::Established | tcp::State::CloseWait) {
                    if let Some(host) = self.names.destination(*stream.destination.ip()) {
                        let mut target = vec![1];
                        target.extend(stream.destination.port().to_le_bytes());
                        target.extend(host.bytes());
                        self.outbound.push_back(wisp(1, id, &target));
                        stream.opened = true;
                    } else {
                        socket.abort();
                    }
                } else if stream.opened && !stream.closed && socket.can_recv() && stream.credits > 0 {
                    if let Ok(frame) = socket.recv(|data| {
                        let len = data.len().min(CHUNK);
                        (len, wisp(2, id, &data[..len]))
                    }) {
                        stream.credits -= 1;
                        self.outbound.push_back(frame);
                    }
                } else if stream.opened && !stream.closed && !socket.may_recv() {
                    self.outbound.push_back(wisp(4, id, &[2]));
                    stream.closed = true;
                    socket.close();
                }
            }
            if !stream.opened && self.now - stream.started >= Duration::from_secs(30) {
                socket.abort();
            }
            if (socket.state() == tcp::State::TimeWait
                || (socket.state() == tcp::State::Closed && socket.remote_endpoint().is_none()))
                && (!stream.opened || stream.closed)
            {
                self.sockets.remove(stream.handle);
                false
            } else {
                true
            }
        });
        self.iface.poll_egress(self.now, &mut self.ethernet, &mut self.sockets);
    }

    pub(crate) fn room(&self, id: u32) -> i32 {
        let Some(stream) = self.streams.get(&id).filter(|s| s.opened && !s.closed) else {
            return -1;
        };
        let socket = self.sockets.get::<tcp::Socket>(stream.handle);
        if !socket.may_send() {
            return -1;
        }
        (socket.send_capacity() - socket.send_queue()) as i32
    }

    pub(crate) fn push(&mut self, packet: &[u8]) {
        let [kind, a, b, c, d, body @ ..] = packet else { return };
        let id = u32::from_le_bytes([*a, *b, *c, *d]);
        let credit = || body.try_into().ok().map(u32::from_le_bytes);
        if id == 0 {
            if *kind == 3
                && let Some(count) = credit()
            {
                self.initial_credits = count;
            }
            return;
        }
        let Some(stream) = self.streams.get_mut(&id).filter(|s| s.opened && !s.closed) else {
            return;
        };
        let socket = self.sockets.get_mut::<tcp::Socket>(stream.handle);
        match (*kind, body) {
            (2, _) if body.len() <= socket.send_capacity() - socket.send_queue() && socket.send_slice(body).is_ok() => {
            }
            (3, [a, b, c, d]) => stream.credits = u32::from_le_bytes([*a, *b, *c, *d]),
            (4, [2]) => {
                stream.closed = true;
                socket.close();
            }
            _ => {
                stream.closed = true;
                socket.abort();
            }
        }
    }

    pub(crate) fn busy(&self) -> bool {
        !self.streams.is_empty() || !self.outbound.is_empty() || !self.ethernet.output.is_empty()
    }
}

#[cfg(test)]
mod tests {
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
}
