//! Container-local loopback relay. The host owns every outbound connection.

#![forbid(unsafe_code)]

#[path = "../../relay_protocol/mod.rs"]
mod protocol;

mod constants;

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use constants::{CA_PATH, GUEST_PORT, READY_PATH};
use protocol::{Frame, MAX_CONNECTIONS, MAX_FRAME};

type Connections = Arc<Mutex<HashMap<u32, TcpStream>>>;

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("--serve") if args.len() == 1 => serve(),
        Some("--install-ca") if args.len() == 1 => install_ca(),
        Some("--wait-exec") if args.len() >= 2 => execute(&args[1..]),
        _ => Err(io::Error::other("invalid egress relay mode")),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "trogonai-egress-relay: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn install_ca() -> io::Result<()> {
    let mut certificate = Vec::new();
    io::stdin().take(65_537).read_to_end(&mut certificate)?;
    if certificate.len() > 65_536 || !certificate.starts_with(b"-----BEGIN CERTIFICATE-----") {
        return Err(io::Error::other("invalid public CA certificate"));
    }
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(CA_PATH)?;
    file.write_all(&certificate)
}

fn execute(arguments: &[String]) -> io::Result<()> {
    let started = Instant::now();
    while !std::path::Path::new(READY_PATH).exists() {
        if started.elapsed() > Duration::from_secs(15) {
            return Err(io::Error::other("egress relay did not become ready"));
        }
        thread::sleep(Duration::from_millis(10));
    }
    let mut command = std::process::Command::new(&arguments[0]);
    command.args(&arguments[1..]);
    for name in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        command.env(name, format!("http://127.0.0.1:{GUEST_PORT}"));
    }
    for name in ["NO_PROXY", "no_proxy"] {
        command.env(name, "");
    }
    for name in [
        "SSL_CERT_FILE",
        "CURL_CA_BUNDLE",
        "REQUESTS_CA_BUNDLE",
        "NODE_EXTRA_CA_CERTS",
    ] {
        command.env(name, CA_PATH);
    }
    #[cfg(unix)]
    {
        Err(command.exec())
    }
    #[cfg(not(unix))]
    {
        let _ = command;
        Err(io::Error::other("the guest relay requires Linux"))
    }
}

fn serve() -> io::Result<()> {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, GUEST_PORT))?;
    listener.set_nonblocking(true)?;
    let output = Arc::new(Mutex::new(io::stdout()));
    let stopping = Arc::new(AtomicBool::new(false));
    let connections: Connections = Arc::new(Mutex::new(HashMap::new()));
    let accepted = Arc::clone(&connections);
    let accepting_stop = Arc::clone(&stopping);
    let accepting_output = Arc::clone(&output);
    let accept = thread::spawn(move || -> io::Result<()> {
        let next = AtomicU32::new(1);
        let mut workers = Vec::<thread::JoinHandle<()>>::new();
        while !accepting_stop.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    workers.retain(|worker| !worker.is_finished());
                    let id = next.fetch_add(1, Ordering::Relaxed);
                    if id == 0
                        || accepted.lock().map_err(poisoned)?.len() >= MAX_CONNECTIONS
                        || workers.len() >= MAX_CONNECTIONS
                    {
                        let _ = stream.shutdown(Shutdown::Both);
                        continue;
                    }
                    stream.set_read_timeout(Some(Duration::from_millis(250)))?;
                    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
                    accepted.lock().map_err(poisoned)?.insert(id, stream.try_clone()?);
                    protocol::write(&mut *accepting_output.lock().map_err(poisoned)?, &Frame::Open(id))?;
                    let output = Arc::clone(&accepting_output);
                    let connections = Arc::clone(&accepted);
                    let stop = Arc::clone(&accepting_stop);
                    workers.push(thread::spawn(move || {
                        let mut buffer = [0; MAX_FRAME];
                        while !stop.load(Ordering::Acquire) {
                            match stream.read(&mut buffer) {
                                Ok(0) => break,
                                Ok(length) => {
                                    if output.lock().ok().is_none_or(|mut output| {
                                        protocol::write(&mut *output, &Frame::Data(id, buffer[..length].to_vec()))
                                            .is_err()
                                    }) {
                                        break;
                                    }
                                }
                                Err(error)
                                    if matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {}
                                Err(_) => break,
                            }
                        }
                        if let Ok(mut connections) = connections.lock() {
                            connections.remove(&id);
                        }
                        if let Ok(mut output) = output.lock() {
                            let _ = protocol::write(&mut *output, &Frame::Close(id));
                        }
                    }));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(10)),
                Err(error) => return Err(error),
            }
        }
        for worker in workers {
            let _ = worker.join();
        }
        Ok(())
    });
    protocol::write(&mut *output.lock().map_err(poisoned)?, &Frame::Ready)?;
    std::fs::write(READY_PATH, b"ready")?;
    let result = receive(&connections);
    stopping.store(true, Ordering::Release);
    for stream in connections.lock().map_err(poisoned)?.values() {
        let _ = stream.shutdown(Shutdown::Both);
    }
    let _ = accept.join();
    let _ = std::fs::remove_file(READY_PATH);
    result
}

fn receive(connections: &Connections) -> io::Result<()> {
    let mut input = io::stdin().lock();
    loop {
        match protocol::read(&mut input) {
            Ok(Frame::Data(id, bytes)) => {
                let stream = connections
                    .lock()
                    .map_err(poisoned)?
                    .get(&id)
                    .map(TcpStream::try_clone)
                    .transpose()?;
                if let Some(mut stream) = stream
                    && stream.write_all(&bytes).is_err()
                {
                    let _ = stream.shutdown(Shutdown::Both);
                }
            }
            Ok(Frame::Close(id)) => {
                if let Some(stream) = connections.lock().map_err(poisoned)?.remove(&id) {
                    let _ = stream.shutdown(Shutdown::Both);
                }
            }
            Ok(_) => return Err(io::Error::other("unexpected host relay frame")),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => return Err(error),
        }
    }
}

fn poisoned<T>(_: std::sync::PoisonError<T>) -> io::Error {
    io::Error::other("relay lock poisoned")
}
