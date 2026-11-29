//! The SSH forward's front end: an SSH server on the host's loopback that logs in to the device's own OpenSSH for
//! whoever connects, and relays their channels (shell, exec, SFTP, port forwards) to it.
//!
//! Why not a plain TCP pipe: Cydia's OpenSSH is old and can only offer `ssh-rsa`/`ssh-dss` host keys, SHA-1 key
//! exchange and CBC ciphers. Current clients refuse those (or their crypto library can't verify SHA-1 signatures at
//! all: "error in libcrypto: invalid digest"), and no client option fixes the second case. Here the client sees a
//! modern ed25519 host key, and the old algorithms are spoken only on the device's side, in pure Rust.
//!
//! Only password logins are relayed (the client's password goes straight to the device; nothing is stored or guessed,
//! since any app on a phone can reach loopback). Key logins can't be, so publickey is not offered and clients fall back
//! to the password.
use crate::apps::Guest;
use russh::keys::{Algorithm, PrivateKey, PublicKeyOrCertificate, ssh_key::LineEnding};
use russh::server::{Auth, Handler, Msg, Session};
use russh::{Channel, ChannelId, ChannelMsg, ChannelOpenFailure, Pty, Sig, cipher, client, kex, mac};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CONNECT: Duration = Duration::from_secs(30);

/// The host key shown to clients: read from `path`, or made and saved there so the client's known-hosts entry keeps
/// matching across restarts. If it can't be saved the key lives only as long as this run.
pub fn host_key(path: &Path) -> PrivateKey {
    if let Ok(key) = PrivateKey::read_openssh_file(path) {
        return key;
    }
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).expect("ed25519 key");
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = key.write_openssh_file(path, LineEnding::LF);
    key
}

/// The server's settings: password logins only, and no idle cut-off (a shell can sit unused for hours).
pub fn server_config(key: PrivateKey) -> Arc<russh::server::Config> {
    Arc::new(russh::server::Config {
        keys: vec![key],
        methods: russh::MethodSet::from(&[russh::MethodKind::Password][..]),
        inactivity_timeout: None,
        auth_rejection_time: Duration::from_millis(500),
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..Default::default()
    })
}

/// The device side's settings: today's algorithms first, then the old ones its OpenSSH needs.
fn upstream_config() -> Arc<client::Config> {
    let mut preferred = russh::Preferred::DEFAULT;
    let mut kexes = preferred.kex.to_vec();
    kexes.extend([kex::DH_G14_SHA1, kex::DH_GEX_SHA1, kex::DH_G1_SHA1]);
    preferred.kex = kexes.into();
    let mut ciphers = preferred.cipher.to_vec();
    ciphers.extend([cipher::AES_128_CBC, cipher::AES_192_CBC, cipher::AES_256_CBC]);
    preferred.cipher = ciphers.into();
    let mut macs = preferred.mac.to_vec();
    macs.extend([mac::HMAC_SHA1, mac::HMAC_SHA1_ETM]);
    preferred.mac = macs.into();
    // Its host key is `ssh-rsa` (SHA-1), kept at the end of the default list.
    Arc::new(client::Config { preferred, inactivity_timeout: None, ..Default::default() })
}

/// The device side's callbacks.
struct Upstream;

impl client::Handler for Upstream {
    type Error = russh::Error;

    /// Any host key: the link is the emulated USB cable to this device, not a network that can be impersonated.
    async fn check_server_key(&mut self, _: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

/// A connection to the device's port 22, as an async stream: the blocking USB-mux stream is moved by two threads
/// through an in-memory pipe (the same shape `forward::pipe` had, each way on its own thread).
async fn dial(socket: PathBuf, stop: Arc<AtomicBool>) -> Result<client::Handle<Upstream>, String> {
    // LT_FORWARD_GUEST_PORT (tests): another guest port, e.g. lockdownd's 62078 on a device without OpenSSH.
    // LT_FORWARD_UPSTREAM=host:port (tests): a local SSH server stands in for the device, no USB link needed.
    let port = std::env::var("LT_FORWARD_GUEST_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(22);
    let remote = tokio::task::spawn_blocking(move || {
        if let Ok(address) = std::env::var("LT_FORWARD_UPSTREAM") {
            return std::net::TcpStream::connect(address)
                .map(crate::usbmux::Stream::Tcp)
                .map_err(|e| format!("The stand-in SSH server: {e}"));
        }
        let mut guest = Guest::connect(&socket, CONNECT).map_err(|e| e.to_string())?;
        guest.connect_port(port, Duration::from_secs(10)).map_err(|e| {
            if e.0.contains("refused") {
                "Nothing answers on the device's port 22: install OpenSSH from Cydia.".to_string()
            } else {
                e.to_string()
            }
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    let (near, far) = tokio::io::duplex(64 << 10);
    let (mut far_in, mut far_out) = tokio::io::split(far);
    let (to_guest, mut guest_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
    let (from_guest, mut from_guest_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
    let mut remote_in = remote.try_clone().map_err(|e| e.to_string())?;
    let mut remote_out = remote.try_clone().map_err(|e| e.to_string())?;
    // Guest -> pipe: polled so a stopped forward ends it.
    let _ = remote_in.set_read_timeout(Some(Duration::from_millis(250)));
    let reader_stop = stop.clone();
    std::thread::Builder::new()
        .name("ssh-proxy-read".into())
        .spawn(move || {
            use std::io::Read;
            let mut buffer = vec![0u8; 32 << 10];
            while !reader_stop.load(Ordering::Relaxed) {
                match remote_in.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        if from_guest.blocking_send(buffer[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                    Err(_) => break,
                }
            }
        })
        .map_err(|e| e.to_string())?;
    // Pipe -> guest.
    std::thread::Builder::new()
        .name("ssh-proxy-write".into())
        .spawn(move || {
            use std::io::Write;
            while let Some(chunk) = guest_rx.blocking_recv() {
                if remote_out.write_all(&chunk).is_err() {
                    break;
                }
            }
            remote_out.shutdown();
        })
        .map_err(|e| e.to_string())?;
    tokio::spawn(async move {
        while let Some(chunk) = from_guest_rx.recv().await {
            if far_out.write_all(&chunk).await.is_err() {
                break;
            }
        }
        let _ = far_out.shutdown().await;
    });
    tokio::spawn(async move {
        let mut buffer = vec![0u8; 32 << 10];
        loop {
            match far_in.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if to_guest.send(buffer[..n].to_vec()).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    client::connect_stream(upstream_config(), near, Upstream).await.map_err(|e| format!("The device's SSH: {e}"))
}

/// One client connection: its login relay and the channels open on it.
pub struct Front {
    upstream: Result<client::Handle<Upstream>, String>,
    writers: HashMap<ChannelId, Device>,
}

/// The device's end of a client's channel: where to write, and who waits for the answers to requests sent on it.
struct Device {
    write: russh::ChannelWriteHalf<client::Msg>,
    replies: Replies,
}

/// Senders for the answers to requests sent to the device, oldest first (the device answers in order).
type Replies = Arc<std::sync::Mutex<VecDeque<tokio::sync::oneshot::Sender<bool>>>>;

impl Front {
    /// Connect to the device first, so a missing SSH server can be told to the client as the login banner.
    pub async fn new(socket: PathBuf, stop: Arc<AtomicBool>) -> Front {
        let upstream = dial(socket, stop).await;
        if let Err(e) = &upstream {
            eprintln!("ssh forward: {e}");
        }
        Front { upstream, writers: HashMap::new() }
    }

    fn up(&self) -> Option<&client::Handle<Upstream>> {
        self.upstream.as_ref().ok()
    }

    /// Send one request to the device on `channel` and answer the client with what the device says (a failure when
    /// the channel is gone or the device is silent for too long). `send` gets the device's end and is given the
    /// request to make with its want-reply flag set.
    async fn ask<'a, F, Fut>(&'a self, channel: ChannelId, session: &mut Session, send: F) -> Result<(), russh::Error>
    where
        F: FnOnce(&'a russh::ChannelWriteHalf<client::Msg>) -> Fut,
        Fut: std::future::Future<Output = Result<(), russh::Error>>,
    {
        let ok = match self.writers.get(&channel) {
            None => false,
            Some(device) => {
                let (tx, rx) = tokio::sync::oneshot::channel();
                device.replies.lock().unwrap().push_back(tx);
                if send(&device.write).await.is_err() {
                    false
                } else {
                    matches!(tokio::time::timeout(Duration::from_secs(30), rx).await, Ok(Ok(true)))
                }
            }
        };
        if ok { session.channel_success(channel) } else { session.channel_failure(channel) }
    }
}

/// Relays what the device's channel says to the client's, in order (exit status before end of file before close).
async fn pump(mut from: russh::ChannelReadHalf, to: russh::server::Handle, id: ChannelId, replies: Replies) {
    // Answers to requests go to the request handlers waiting on them (`Front::ask`), which reply to the client one
    // request at a time: the server library keeps a single "client wants a reply" flag per channel, so replies sent
    // from here while the client's next request is already in would be dropped or misattributed.
    let answer = |ok: bool| {
        if let Some(waiting) = replies.lock().unwrap().pop_front() {
            let _ = waiting.send(ok);
        }
    };
    while let Some(message) = from.wait().await {
        let sent = match message {
            ChannelMsg::Data { data } => to.data(id, data).await.map_err(|_| ()),
            ChannelMsg::ExtendedData { data, ext } => to.extended_data(id, ext, data).await.map_err(|_| ()),
            ChannelMsg::Eof => to.eof(id).await,
            ChannelMsg::Close => break,
            ChannelMsg::ExitStatus { exit_status } => to.exit_status_request(id, exit_status).await,
            ChannelMsg::ExitSignal { signal_name, core_dumped, error_message, lang_tag } => {
                to.exit_signal_request(id, signal_name, core_dumped, error_message, lang_tag).await
            }
            ChannelMsg::Success => Ok(answer(true)),
            ChannelMsg::Failure => Ok(answer(false)),
            _ => Ok(()),
        };
        if sent.is_err() {
            break;
        }
    }
    // Nobody is answered any more: the handlers waiting see a failure.
    replies.lock().unwrap().clear();
    let _ = to.close(id).await;
}

impl Handler for Front {
    type Error = russh::Error;

    async fn authentication_banner(&mut self) -> Result<Option<String>, Self::Error> {
        Ok(self.upstream.as_ref().err().map(|e| format!("LightTouch: {e}\n")))
    }

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        let Ok(up) = self.upstream.as_mut() else { return Ok(Auth::reject()) };
        match up.authenticate_password(user, password).await {
            Ok(result) if result.success() => Ok(Auth::Accept),
            _ => Ok(Auth::reject()),
        }
    }

    async fn auth_publickey_offered(
        &mut self,
        _user: &str,
        _offer: russh::server::PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(Auth::reject())
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let opened = match self.up() {
            Some(up) => up.channel_open_session().await.ok(),
            None => None,
        };
        let Some(device_channel) = opened else {
            reply.reject(ChannelOpenFailure::ConnectFailed).await;
            return Ok(());
        };
        let id = channel.id();
        let (read, write) = device_channel.split();
        let replies = Replies::default();
        self.writers.insert(id, Device { write, replies: replies.clone() });
        tokio::spawn(pump(read, session.handle(), id, replies));
        reply.accept().await;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        originator_address: &str,
        originator_port: u32,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let opened = match self.up() {
            Some(up) => up
                .channel_open_direct_tcpip(host_to_connect, port_to_connect, originator_address, originator_port)
                .await
                .ok(),
            None => None,
        };
        let Some(device_channel) = opened else {
            reply.reject(ChannelOpenFailure::ConnectFailed).await;
            return Ok(());
        };
        reply.accept().await;
        tokio::spawn(async move {
            let (mut near, mut far) = (channel.into_stream(), device_channel.into_stream());
            let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
        });
        Ok(())
    }

    async fn data(&mut self, channel: ChannelId, data: &[u8], _session: &mut Session) -> Result<(), Self::Error> {
        if let Some(write) = self.writers.get(&channel) {
            write.write.data_bytes(bytes::Bytes::copy_from_slice(data)).await?;
        }
        Ok(())
    }

    async fn channel_eof(&mut self, channel: ChannelId, _session: &mut Session) -> Result<(), Self::Error> {
        if let Some(device) = self.writers.get(&channel) {
            let _ = device.write.eof().await;
        }
        Ok(())
    }

    async fn channel_close(&mut self, channel: ChannelId, _session: &mut Session) -> Result<(), Self::Error> {
        if let Some(device) = self.writers.remove(&channel) {
            let _ = device.write.close().await;
        }
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        col_width: u32,
        row_height: u32,
        pix_width: u32,
        pix_height: u32,
        modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.ask(channel, session, |w| w.request_pty(true, term, col_width, row_height, pix_width, pix_height, modes))
            .await
    }

    async fn env_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        value: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.ask(channel, session, |w| w.set_env(true, name, value)).await
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        self.ask(channel, session, |w| w.request_shell(true)).await
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.ask(channel, session, |w| w.exec(true, data.to_vec())).await
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.ask(channel, session, |w| w.request_subsystem(true, name)).await
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        col_width: u32,
        row_height: u32,
        pix_width: u32,
        pix_height: u32,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(device) = self.writers.get(&channel) {
            device.write.window_change(col_width, row_height, pix_width, pix_height).await?;
        }
        Ok(())
    }

    async fn signal(&mut self, channel: ChannelId, signal: Sig, _session: &mut Session) -> Result<(), Self::Error> {
        if let Some(device) = self.writers.get(&channel) {
            device.write.signal(signal).await?;
        }
        Ok(())
    }

    async fn x11_request(
        &mut self,
        channel: ChannelId,
        _single_connection: bool,
        _protocol: &str,
        _cookie: &str,
        _screen: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host key is made once and read back, so a client's known-hosts entry keeps matching across restarts.
    #[test]
    fn the_host_key_is_kept() {
        let dir = std::env::temp_dir().join(format!("lt-sshkey-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("host-key");
        let first = host_key(&path);
        let second = host_key(&path);
        assert_eq!(first.public_key().to_bytes().unwrap(), second.public_key().to_bytes().unwrap());
        assert_eq!(first.algorithm(), Algorithm::Ed25519);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The device's side offers the old algorithms its OpenSSH needs, after today's.
    #[test]
    fn the_device_side_speaks_the_old_algorithms() {
        let config = upstream_config();
        assert!(config.preferred.kex.contains(&kex::DH_G14_SHA1));
        assert!(config.preferred.mac.contains(&mac::HMAC_SHA1));
        assert!(config.preferred.cipher.contains(&cipher::AES_128_CBC));
        assert!(config.preferred.key.contains(&Algorithm::Rsa { hash: None }));
        assert!(
            config.preferred.kex.iter().position(|k| *k == kex::DH_G14_SHA1)
                > config.preferred.kex.iter().position(|k| *k == kex::CURVE25519)
        );
    }
}
