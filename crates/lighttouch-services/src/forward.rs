//! The SSH forward (the Tools view's SSH tab): a local TCP port that is an SSH server in front of the device's own
//! OpenSSH, reached over the USB cable as iproxy does (see `sshproxy` for why it is not a plain pipe). Both apps use it
//! (Android through `lt_appservice forward`).
use crate::sshproxy;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

/// A running forward; dropping it stops listening and ends its connections.
pub struct Forwarder {
    stop: Arc<AtomicBool>,
    open: Arc<AtomicUsize>,
    runtime: Option<tokio::runtime::Runtime>,
}

impl Forwarder {
    pub fn connections(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Ends every connection's task; not a plain drop, which would wait for them from a non-async thread.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Listen on 127.0.0.1:`port`, and for each connection log in to the device's port 22 with the client's password.
/// `host_key` is where the server's own key is kept between runs. `on_change` gets the number of open connections
/// whenever it changes.
pub fn start(
    socket: PathBuf,
    port: u16,
    host_key: PathBuf,
    on_change: Arc<dyn Fn(usize) + Send + Sync>,
) -> Result<Forwarder, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("Port {port} is taken or can't be used ({e}). Try another."))?;
    let _ = listener.set_nonblocking(true);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("ssh-proxy")
        .enable_all()
        .build()
        .map_err(|e| format!("Can't start the SSH forward ({e})."))?;
    let config = sshproxy::server_config(sshproxy::host_key(&host_key));
    let stop = Arc::new(AtomicBool::new(false));
    let open = Arc::new(AtomicUsize::new(0));
    let handle = runtime.handle().clone();
    let forwarder = Forwarder { stop: stop.clone(), open: open.clone(), runtime: Some(runtime) };
    let _ = std::thread::Builder::new().name("ssh-forward".into()).spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((client, _)) => {
                    let (socket, stop, open, on_change, config) =
                        (socket.clone(), stop.clone(), open.clone(), on_change.clone(), config.clone());
                    let _ = client.set_nonblocking(true);
                    let _ = client.set_nodelay(true);
                    handle.spawn(async move {
                        on_change(open.fetch_add(1, Ordering::SeqCst) + 1);
                        if let Err(e) = serve(client, socket, config, stop).await {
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

/// One client connection until it ends.
async fn serve(
    client: std::net::TcpStream,
    socket: PathBuf,
    config: Arc<russh::server::Config>,
    stop: Arc<AtomicBool>,
) -> Result<(), String> {
    let client = tokio::net::TcpStream::from_std(client).map_err(|e| e.to_string())?;
    let front = sshproxy::Front::new(socket, stop).await;
    let session = russh::server::run_stream(config, client, front).await.map_err(|e| e.to_string())?;
    session.await.map_err(|e| e.to_string())
}
