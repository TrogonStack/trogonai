mod constants;

use constants::{CHUNK, MAX_STREAMS, WINDOW};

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
mod tests;
