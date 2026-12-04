use std::collections::BTreeMap;
use std::hash::BuildHasher as _;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddrV4, TcpListener};
use std::num::NonZeroU16;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::time::Instant as Clock;

use smoltcp::iface::{Config, Interface, PollIngressSingleResult, SocketHandle, SocketSet};
use smoltcp::socket::tcp;
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, IpCidr};
use socket2::Socket;

use crate::ethernet::Ethernet;

use crate::constants::{BUFFER_SIZE, FIRST_CONTROL_PORT, MAX_CONNECTIONS};

mod guest_tcp_relay;
use guest_tcp_relay::{GuestTcpRelay, RelayDestination};

pub(crate) struct Endpoint {
    network: Ethernet,
    iface: Interface,
    sockets: SocketSet<'static>,
    clients: BTreeMap<u16, Client>,
    listener: TcpListener,
    destination: (Ipv4Addr, u16),
    start: Clock,
    next_port: u16,
    relays: Vec<GuestTcpRelay>,
}

struct Client {
    socket: Socket,
    handle: SocketHandle,
    write_closed: bool,
}

impl Endpoint {
    pub(crate) fn new(
        socket: UnixDatagram,
        host: Ipv4Addr,
        guest: Ipv4Addr,
        port: NonZeroU16,
        model_relay_ports: Option<(NonZeroU16, NonZeroU16)>,
    ) -> io::Result<Self> {
        if host == guest
            || host.octets()[..3] != guest.octets()[..3]
            || [host, guest].iter().any(|ip| {
                ip.is_multicast()
                    || ip.is_unspecified()
                    || ip.is_broadcast()
                    || ip.is_loopback()
                    || matches!(ip.octets()[3], 0 | 255)
            })
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "guest and host need separate usable addresses in the same /24",
            ));
        }
        let mut network = Ethernet::new(socket)?;
        let mut config = Config::new(EthernetAddress([0x02, 0, 0, 0, 0, 1]).into());
        config.random_seed = std::hash::RandomState::new().hash_one(guest);
        let mut iface = Interface::new(config, &mut network, Instant::from_millis(0));
        assign_address(&mut iface, host)?;
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let mut sockets = SocketSet::new(Vec::new());
        let mut relays = Vec::new();
        if let Some((guest_port, host_port)) = model_relay_ports {
            relays.push(GuestTcpRelay::new(
                &mut sockets,
                host,
                guest,
                guest_port,
                RelayDestination::Loopback(host_port),
            )?);
        }
        Ok(Self {
            network,
            iface,
            sockets,
            clients: BTreeMap::new(),
            listener,
            destination: (guest, port.get()),
            start: Clock::now(),
            next_port: FIRST_CONTROL_PORT,
            relays,
        })
    }

    pub(crate) fn attach_unix_relay(
        &mut self,
        host: Ipv4Addr,
        guest_port: NonZeroU16,
        socket: PathBuf,
    ) -> io::Result<()> {
        let guest = self.destination.0;
        if !socket.is_absolute()
            || guest_port.get() == self.destination.1
            || self.relays.iter().any(|relay| relay.guest_port() == guest_port.get())
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid Unix relay path or port",
            ));
        }
        socket2::SockAddr::unix(&socket)?;
        self.relays.push(GuestTcpRelay::new(
            &mut self.sockets,
            host,
            guest,
            guest_port,
            RelayDestination::Unix(socket),
        )?);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn has_open_streams(&self) -> bool {
        self.clients.values().any(|client| {
            !matches!(
                self.sockets.get::<tcp::Socket>(client.handle).state(),
                tcp::State::Closed | tcp::State::TimeWait
            )
        })
    }

    pub(crate) fn port(&self) -> io::Result<u16> {
        Ok(self.listener.local_addr()?.port())
    }

    pub(crate) fn poll(&mut self) -> io::Result<()> {
        let now = Instant::from_millis(self.start.elapsed().as_millis() as i64);
        self.iface.poll_maintenance(now);
        for _ in 0..64 {
            if self
                .iface
                .poll_ingress_single(now, &mut self.network, &mut self.sockets)
                == PollIngressSingleResult::None
            {
                break;
            }
        }
        for relay in &mut self.relays {
            relay.poll(&mut self.sockets)?;
        }
        for _ in self.clients.len()..MAX_CONNECTIONS {
            let tcp = match self.listener.accept() {
                Ok((tcp, _)) => tcp,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            };
            tcp.set_nonblocking(true)?;
            tcp.set_nodelay(true)?;
            let local = loop {
                let candidate = self.next_port;
                self.next_port = self.next_port.checked_add(1).unwrap_or(FIRST_CONTROL_PORT);
                if !self.clients.contains_key(&candidate) {
                    break candidate;
                }
            };
            let buffer = || tcp::SocketBuffer::new(vec![0; BUFFER_SIZE]);
            let mut outbound = tcp::Socket::new(buffer(), buffer());
            outbound.set_timeout(Some(smoltcp::time::Duration::from_secs(30)));
            outbound
                .connect(self.iface.context(), self.destination, local)
                .map_err(io::Error::other)?;
            self.clients.insert(
                local,
                Client {
                    socket: tcp.into(),
                    handle: self.sockets.add(outbound),
                    write_closed: false,
                },
            );
        }
        self.clients.retain(|_, client| {
            let guest = self.sockets.get_mut::<tcp::Socket>(client.handle);
            if transfer(client, guest).is_err() {
                guest.abort();
            }
            if guest.state() == tcp::State::Closed {
                self.sockets.remove(client.handle);
                false
            } else {
                true
            }
        });
        self.iface.poll_egress(now, &mut self.network, &mut self.sockets);
        self.network.check()
    }
}

fn assign_address(iface: &mut Interface, address: Ipv4Addr) -> io::Result<()> {
    let mut assigned = false;
    iface.update_ip_addrs(|addrs| assigned = addrs.push(IpCidr::new(address.into(), 24)).is_ok());
    if assigned {
        Ok(())
    } else {
        Err(io::Error::other("interface has no free address slot"))
    }
}

fn transfer(client: &mut Client, guest: &mut tcp::Socket<'_>) -> io::Result<()> {
    if guest.can_recv() {
        guest
            .recv(|bytes| match client.socket.write(bytes) {
                Ok(n) => (n, Ok(())),
                Err(e) if e.kind() == ErrorKind::WouldBlock => (0, Ok(())),
                Err(e) => (0, Err(e)),
            })
            .map_err(io::Error::other)??;
    }
    if !guest.may_recv()
        && !client.write_closed
        && !matches!(guest.state(), tcp::State::SynSent | tcp::State::SynReceived)
    {
        client.socket.shutdown(Shutdown::Write)?;
        client.write_closed = true;
    }
    if guest.can_send() {
        let eof = guest
            .send(|bytes| match client.socket.read(bytes) {
                Ok(n) => (n, Ok(n == 0)),
                Err(e) if e.kind() == ErrorKind::WouldBlock => (0, Ok(false)),
                Err(e) => (0, Err(e)),
            })
            .map_err(io::Error::other)??;
        if eof {
            guest.close();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
