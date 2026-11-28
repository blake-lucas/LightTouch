//! The SSH forward (the Tools view's SSH tab): a local TCP port whose connections go to a port inside the guest over
//! the USB cable, as iproxy does. Both apps use it (Android through `lt_appservice forward`).
use crate::apps::Guest;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

const CONNECT: Duration = Duration::from_secs(30);

/// A running forward; dropping it stops listening and ends its connections.
pub struct Forwarder {
    stop: Arc<AtomicBool>,
    open: Arc<AtomicUsize>,
}

impl Forwarder {
    pub fn connections(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Listen on 127.0.0.1:`port`, passing each connection to the guest's port 22. `on_change` gets the number of open
/// connections whenever it changes.
pub fn start(socket: PathBuf, port: u16, on_change: Arc<dyn Fn(usize) + Send + Sync>) -> Result<Forwarder, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("Port {port} is taken or can't be used ({e}). Try another."))?;
    let _ = listener.set_nonblocking(true);
    let stop = Arc::new(AtomicBool::new(false));
    let open = Arc::new(AtomicUsize::new(0));
    let forwarder = Forwarder { stop: stop.clone(), open: open.clone() };
    let _ = std::thread::Builder::new().name("ssh-forward".into()).spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((client, _)) => {
                    let (socket, stop, open, on_change) =
                        (socket.clone(), stop.clone(), open.clone(), on_change.clone());
                    let _ = std::thread::Builder::new().name("ssh-forward-conn".into()).spawn(move || {
                        on_change(open.fetch_add(1, Ordering::SeqCst) + 1);
                        if let Err(e) = pipe(client, &socket, &stop) {
                            eprintln!("ssh forward: {e}");
                        }
                        on_change(open.fetch_sub(1, Ordering::SeqCst) - 1);
                    });
                }
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    });
    Ok(forwarder)
}

/// One forwarded connection: the client and the guest's port 22, each way on its own thread until either closes.
fn pipe(client: std::net::TcpStream, socket: &Path, stop: &Arc<AtomicBool>) -> Result<(), String> {
    let mut guest = Guest::connect(socket, CONNECT).map_err(|e| e.to_string())?;
    // LT_FORWARD_GUEST_PORT (tests): another guest port, e.g. lockdownd's 62078 on a device without OpenSSH.
    let port = std::env::var("LT_FORWARD_GUEST_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(22);
    let remote = guest.connect_port(port, Duration::from_secs(10)).map_err(|e| {
        if e.0.contains("refused") {
            "Nothing answers on the device's port 22: install OpenSSH from Cydia.".to_string()
        } else {
            e.to_string()
        }
    })?;
    let _ = client.set_nodelay(true);
    let (mut client_in, mut remote_out) =
        (client.try_clone().map_err(|e| e.to_string())?, remote.try_clone().map_err(|e| e.to_string())?);
    let (mut remote_in, mut client_out) = (remote, client);
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut client_in, &mut remote_out);
        remote_out.shutdown();
    });
    // Polled so a forward turned off ends its connections too.
    let _ = remote_in.set_read_timeout(Some(Duration::from_millis(250)));
    let mut buffer = [0u8; 32 << 10];
    let result = loop {
        if stop.load(Ordering::Relaxed) {
            break Ok(());
        }
        use std::io::{Read, Write};
        match remote_in.read(&mut buffer) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                if let Err(e) = client_out.write_all(&buffer[..n]) {
                    break Err(e.to_string());
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                if up.is_finished() {
                    break Ok(());
                }
            }
            Err(e) => break Err(e.to_string()),
        }
    };
    let _ = client_out.shutdown(std::net::Shutdown::Both);
    remote_in.shutdown();
    let _ = up.join();
    result
}
