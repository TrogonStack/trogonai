use std::io::{self, ErrorKind};
use std::os::unix::net::UnixDatagram;

use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;

use crate::constants::MAX_FRAME;

pub(crate) struct Ethernet {
    socket: UnixDatagram,
    io_error: Option<io::Error>,
}

impl Ethernet {
    pub(crate) fn new(socket: UnixDatagram) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        Ok(Self { socket, io_error: None })
    }

    pub(crate) fn check(&mut self) -> io::Result<()> {
        self.io_error.take().map_or(Ok(()), Err)
    }
}

pub(crate) struct Received(Vec<u8>);

impl RxToken for Received {
    fn consume<R, F>(self, consume: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        consume(&self.0)
    }
}

pub(crate) struct Transmit<'a>(&'a mut Ethernet);

impl TxToken for Transmit<'_> {
    fn consume<R, F>(self, len: usize, fill: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut frame = vec![0; len];
        let result = fill(&mut frame);
        if let Err(error) = self.0.socket.send(&frame)
            && error.kind() != ErrorKind::WouldBlock
            && error.raw_os_error() != Some(libc::ENOBUFS)
        {
            self.0.io_error = Some(error);
        }
        result
    }
}

impl Device for Ethernet {
    type RxToken<'a> = Received;
    type TxToken<'a> = Transmit<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let mut bytes = [0; MAX_FRAME + 1];
        match self.socket.recv(&mut bytes) {
            Ok(len) if len <= MAX_FRAME => Some((Received(bytes[..len].to_vec()), Transmit(self))),
            Ok(_) => None,
            Err(error) if error.kind() == ErrorKind::WouldBlock => None,
            Err(error) => {
                self.io_error = Some(error);
                None
            }
        }
    }

    fn transmit(&mut self, _: Instant) -> Option<Self::TxToken<'_>> {
        Some(Transmit(self))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = MAX_FRAME;
        caps
    }
}
