use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use smoltcp::iface::{SocketHandle, SocketSet};
use smoltcp::socket::tcp;
use smoltcp::wire::{IpAddress, IpListenEndpoint};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};

use super::{Client, transfer};
use crate::constants::{BUFFER_SIZE, FIRST_CONTROL_PORT};

const MAX_RELAY_CONNECTIONS: usize = 8;
const CONNECT_BUDGET: Duration = Duration::from_secs(2);
const IDLE_TIMEOUT: smoltcp::time::Duration = smoltcp::time::Duration::from_secs(60);

pub(super) enum RelayDestination {
    Loopback(NonZeroU16),
    Unix(PathBuf),
}

pub(super) struct GuestTcpRelay {
    listener: IpListenEndpoint,
    guest: IpAddress,
    destination: RelayDestination,
    sockets: Vec<RelaySocket>,
}

struct RelaySocket {
    handle: SocketHandle,
    client: Option<RelayClient>,
}

struct RelayClient {
    peer: Client,
    pending_since: Option<Instant>,
}

impl GuestTcpRelay {
    pub(super) fn guest_port(&self) -> u16 {
        self.listener.port
    }

    pub(super) fn new(
        sockets: &mut SocketSet<'_>,
        host: Ipv4Addr,
        guest: Ipv4Addr,
        guest_port: NonZeroU16,
        destination: RelayDestination,
    ) -> io::Result<Self> {
        if guest_port.get() >= FIRST_CONTROL_PORT {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "relay port overlaps the control source range",
            ));
        }
        let listener = IpListenEndpoint {
            addr: Some(host.into()),
            port: guest_port.get(),
        };
        let mut pool = Vec::with_capacity(MAX_RELAY_CONNECTIONS);
        for _ in 0..MAX_RELAY_CONNECTIONS {
            let buffer = || tcp::SocketBuffer::new(vec![0; BUFFER_SIZE]);
            let mut socket = tcp::Socket::new(buffer(), buffer());
            socket.set_timeout(Some(IDLE_TIMEOUT));
            socket.listen(listener).map_err(io::Error::other)?;
            pool.push(RelaySocket {
                handle: sockets.add(socket),
                client: None,
            });
        }
        Ok(Self {
            listener,
            guest: guest.into(),
            destination,
            sockets: pool,
        })
    }

    pub(super) fn poll(&mut self, sockets: &mut SocketSet<'_>) -> io::Result<()> {
        for entry in &mut self.sockets {
            let socket = sockets.get_mut::<tcp::Socket>(entry.handle);
            match socket.state() {
                tcp::State::Closed => {
                    entry.client = None;
                    socket.listen(self.listener).map_err(io::Error::other)?;
                    continue;
                }
                tcp::State::Listen => {
                    entry.client = None;
                    continue;
                }
                tcp::State::TimeWait => {
                    entry.client = None;
                    continue;
                }
                _ => {}
            }
            if socket.remote_endpoint().is_none_or(|remote| remote.addr != self.guest) {
                entry.client = None;
                socket.abort();
                continue;
            }
            if socket.state() == tcp::State::SynReceived {
                continue;
            }
            if entry.forward(socket, &self.destination).is_err() {
                entry.client = None;
                socket.abort();
            }
        }
        Ok(())
    }
}

impl RelaySocket {
    fn forward(&mut self, guest: &mut tcp::Socket<'_>, destination: &RelayDestination) -> io::Result<()> {
        if self.client.is_none() {
            self.client = Some(RelayClient::connect(destination, self.handle)?);
        }
        let Some(client) = self.client.as_mut() else {
            return Ok(());
        };
        if client.ready()? {
            transfer(&mut client.peer, guest)?;
        }
        Ok(())
    }
}

impl RelayClient {
    fn connect(destination: &RelayDestination, handle: SocketHandle) -> io::Result<Self> {
        let (socket, address) = match destination {
            RelayDestination::Loopback(port) => {
                let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
                socket.set_tcp_nodelay(true)?;
                (socket, SocketAddrV4::new(Ipv4Addr::LOCALHOST, port.get()).into())
            }
            RelayDestination::Unix(path) => (Socket::new(Domain::UNIX, Type::STREAM, None)?, SockAddr::unix(path)?),
        };
        socket.set_nonblocking(true)?;
        let pending_since = match socket.connect(&address) {
            Ok(()) => None,
            Err(error) if error.raw_os_error() == Some(libc::EINPROGRESS) => Some(Instant::now()),
            Err(error) => return Err(error),
        };
        Ok(Self {
            peer: Client {
                socket,
                handle,
                write_closed: false,
            },
            pending_since,
        })
    }

    fn ready(&mut self) -> io::Result<bool> {
        let Some(started) = self.pending_since else {
            return Ok(true);
        };
        if let Some(error) = self.peer.socket.take_error()? {
            return Err(error);
        }
        match self.peer.socket.peer_addr() {
            Ok(_) => {
                self.pending_since = None;
                Ok(true)
            }
            Err(error) if error.kind() == ErrorKind::NotConnected && started.elapsed() < CONNECT_BUDGET => Ok(false),
            Err(error) => Err(error),
        }
    }
}
