use crate::snapshot::Request;
use std::fs::File;
use std::io::{self, BufRead, Read};
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};

use socket2::SockRef;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    request_stop();
}

pub(crate) fn request_stop() {
    STOP.store(true, Ordering::Relaxed);
}

pub(crate) fn stopping() -> bool {
    STOP.load(Ordering::Relaxed)
}

pub(crate) struct Owner {
    _lock: Option<File>,
    pub(crate) commands: Receiver<Request>,
}

pub(crate) fn watch_owner(directory: &Path) -> io::Result<Owner> {
    let lock = match File::open(directory.join("owner.lock")) {
        Ok(file) => {
            fs2::FileExt::try_lock_shared(&file)?;
            Some(file)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    // The handlers only set a lock-free flag and never invoke VM APIs.
    unsafe {
        for signal in [libc::SIGTERM, libc::SIGINT] {
            if libc::signal(signal, stop as *const () as libc::sighandler_t) == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
        }
    }
    let (send, commands) = sync_channel(1);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut line = Vec::new();
            if input.by_ref().take(513).read_until(b'\n', &mut line).is_err()
                || line.last() != Some(&b'\n')
                || line.len() > 512
            {
                break;
            }
            let Ok(request) = serde_json::from_slice::<Request>(&line) else {
                break;
            };
            if send.try_send(request).is_err() {
                break;
            }
        }
        STOP.store(true, Ordering::Relaxed);
    });
    Ok(Owner { _lock: lock, commands })
}

pub(crate) fn network_pair() -> io::Result<(UnixDatagram, UnixDatagram)> {
    let pair = UnixDatagram::pair()?;
    for socket in [&pair.0, &pair.1] {
        let socket = SockRef::from(socket);
        socket.set_send_buffer_size(128 * 1024)?;
        socket.set_recv_buffer_size(512 * 1024)?;
    }
    Ok(pair)
}

pub(crate) fn private_directory(parent: &Path) -> io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt as _;
    tempfile::Builder::new()
        .prefix("vm-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
}
