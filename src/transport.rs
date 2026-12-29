//! Transport layer (Tokio runtime only; never imports Rune, never runs on the UI thread).
//!
//! `russh` session, shell channel with PTY. All async SSH I/O runs on a dedicated Tokio
//! runtime on a background thread. Communication with UI/VT goes exclusively through channels:
//! - UI -> transport: `tokio::sync::mpsc::UnboundedSender<TransportCommand>` (`send` is sync).
//! - transport -> UI: `std::sync::mpsc::Sender<TransportEvent>` (`send` is sync and non-blocking).
//! - wake notification: optional boxed `Fn()` callback so the transport stays Rune-agnostic.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect};
use russh::{MethodKind, MethodSet};
use russh_sftp::client::SftpSession;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::{Notify, watch};

use crate::known_hosts::{
    HostKeyCheckResult, HostKeyPolicy, KnownHosts, key_fingerprint, server_key_parts,
};
use crate::zmodem::{
    ZmCtrl, ZmEngineMode, ZmEngineMsg, ZmInitKind, ZmLink, ZmTransportEvent, holdback_len,
    scan_zmodem, spawn_zmodem_engine,
};

#[derive(Clone, Debug)]
pub enum SshAuth {
    Password(String),
    KeyFile {
        path: PathBuf,
        passphrase: Option<String>,
    },
    Agent,
}

#[derive(Clone, Debug)]
pub struct SshTarget {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: SshAuth,
    pub cols: u32,
    pub rows: u32,
    pub keepalive_secs: Option<u64>,
    /// Allows terminal-interactive login prompts (password, keyboard-interactive/OTP,
    /// private-key passphrase) when non-interactive credentials are missing or rejected.
    pub interactive: bool,
    /// Optional ProxyJump bastion (supports nested chains up to 4 hops).
    /// Connected via `direct-tcpip` and `client::connect_stream`; the bastion session
    /// is kept alive for the lifetime of the target session.
    pub jump: Option<Box<SshTarget>>,
    /// Host key checking policy for this connection.
    pub host_key_policy: HostKeyPolicy,
    /// Optional proxy: "socks5://host:port" or "http://host:port" (CONNECT method).
    /// When set, the TCP connection to the target host is established through this proxy.
    pub proxy: Option<String>,
    /// Local/remote/dynamic port forwarding specifications. See `parse_forward_spec` for the
    /// supported forms (`local_port:host:port`, `L:...`, `R:...`, `D:port`).
    pub port_forwards: Vec<String>,
    /// Optional command sent to the remote shell right after the PTY starts (with `\r`).
    pub startup_command: Option<String>,
    /// Request SSH agent forwarding (`auth-agent-req@openssh.com`) on shell channels.
    pub agent_forwarding: bool,
    /// known_hosts path captured on the spawning (UI) thread so per-thread config
    /// overrides are visible to the dedicated transport runtime thread.
    pub known_hosts_path: Option<PathBuf>,
    /// Shared host-key check result slot so rejections are reported even when
    /// authentication fails after the handshake.
    pub host_key_result: Arc<Mutex<Option<HostKeyCheckResult>>>,
}

impl SshTarget {
    pub fn simple(
        host: impl Into<String>,
        port: u16,
        username: impl Into<String>,
        auth: SshAuth,
    ) -> Self {
        Self {
            host: host.into(),
            port,
            username: username.into(),
            auth,
            cols: 100,
            rows: 30,
            keepalive_secs: Some(30),
            interactive: true,
            jump: None,
            host_key_policy: HostKeyPolicy::default(),
            proxy: None,
            port_forwards: Vec::new(),
            startup_command: None,
            agent_forwarding: false,
            known_hosts_path: None,
            host_key_result: Arc::new(Mutex::new(None)),
        }
    }

    /// Binds the resolved known_hosts path and host-key result slot onto this target
    /// and its entire jump chain.
    pub fn bind_session_context(
        &mut self,
        path: PathBuf,
        result: Arc<Mutex<Option<HostKeyCheckResult>>>,
    ) {
        self.known_hosts_path = Some(path.clone());
        self.host_key_result = result.clone();
        if let Some(jump) = self.jump.as_mut() {
            jump.bind_session_context(path, result);
        }
    }
}

#[derive(Debug)]
pub enum TransportCommand {
    Input(Vec<u8>),
    Resize {
        cols: u32,
        rows: u32,
    },
    Disconnect,
    ZmodemConfig {
        enabled: bool,
        download_dir: PathBuf,
    },
    ZmodemSendFile {
        path: PathBuf,
    },
    ZmodemCancel,
}

#[derive(Debug)]
pub enum TransportEvent {
    Connected,
    Output(Vec<u8>),
    Disconnected(String),
    Error(String),
    /// Non-fatal session notice (e.g. a port-forward listener failure or startup command
    /// error) that must not change the connection status shown to the user.
    Notice(String),
    Zmodem(ZmTransportEvent),
    /// Host key check result from the SSH handshake. Emitted after a successful connection
    /// so the UI can show a fingerprint toast when a key was newly accepted or warn on mismatch.
    HostKey(HostKeyCheckResult),
}

pub type WakeCallback = Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>;

/// Transport-level SFTP entry (UI layer converts this into its own `FileEntry`).
#[derive(Clone, Debug, PartialEq)]
pub struct SftpEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub mtime: Option<u32>,
}

/// Commands for the independent SFTP subsystem channel on the same russh session.
#[derive(Debug)]
pub enum SftpCommand {
    List {
        path: String,
    },
    Upload {
        id: u64,
        local: PathBuf,
        remote: String,
        overwrite: bool,
    },
    Download {
        id: u64,
        remote: String,
        local: PathBuf,
        download_root: PathBuf,
    },
    Cancel {
        id: u64,
    },
    Mkdir {
        path: String,
    },
    Rename {
        from: String,
        to: String,
    },
    Remove {
        path: String,
        is_dir: bool,
    },
    Chmod {
        path: String,
        mode: u32,
    },
}

/// Events emitted from the SFTP subsystem worker; independent from terminal read loop.
#[derive(Debug)]
pub enum SftpEvent {
    Ready {
        home: String,
    },
    List {
        path: String,
        entries: Vec<SftpEntry>,
    },
    Progress {
        id: u64,
        transferred: u64,
        total: u64,
        speed_bps: f64,
    },
    Done {
        id: u64,
    },
    Cancelled {
        id: u64,
    },
    Failed {
        context: String,
        id: Option<u64>,
        error: String,
    },
    /// A one-shot filesystem operation (mkdir/rename/remove) succeeded.
    OperationOk {
        context: String,
    },
}

/// Shared entry to an authenticated SSH session so new shell channels can be opened on the
/// same `russh` connection (new SSH channel cloning) without re-authenticating.
#[derive(Clone)]
struct SessionCloner {
    rt: tokio::runtime::Handle,
    ssh: Arc<client::Handle<SshClientHandler>>,
    /// Keeps bastion handles alive until all cloned shell channels have finished.
    _jump_keepalive: Arc<Vec<client::Handle<SshClientHandler>>>,
    /// Number of live shell channels (primary + cloned) on this runtime; keeps the runtime alive.
    active_channels: Arc<Mutex<usize>>,
    /// Signaled when `active_channels` drops to zero, so `run_session` can stop polling.
    channel_closed: Arc<Notify>,
    /// Agent forwarding requested for this session (inherited by cloned channels).
    agent_forwarding: bool,
}

struct ActiveChannelGuard {
    active_channels: Arc<Mutex<usize>>,
    channel_closed: Arc<Notify>,
}

impl Drop for ActiveChannelGuard {
    fn drop(&mut self) {
        if let Ok(mut n) = self.active_channels.lock() {
            *n = n.saturating_sub(1);
            if *n == 0 {
                // `notify_one` stores a permit when no waiter is registered yet, so the
                // last channel closing between `run_session`'s check and `notified().await`
                // cannot lose the wakeup and leak the runtime.
                self.channel_closed.notify_one();
            }
        }
    }
}

type SessionClonerSlot = Arc<Mutex<Option<SessionCloner>>>;

pub struct SshSessionHandle {
    pub cmd_tx: UnboundedSender<TransportCommand>,
    pub event_rx: std::sync::mpsc::Receiver<TransportEvent>,
    pub sftp_tx: UnboundedSender<SftpCommand>,
    pub sftp_event_rx: std::sync::mpsc::Receiver<SftpEvent>,
    pub wake_cb: WakeCallback,
    cloner: SessionClonerSlot,
}

struct SessionChannelParts {
    handle: SshSessionHandle,
    cmd_rx: UnboundedReceiver<TransportCommand>,
    event_tx: std::sync::mpsc::Sender<TransportEvent>,
    sftp_rx: UnboundedReceiver<SftpCommand>,
    sftp_event_tx: std::sync::mpsc::Sender<SftpEvent>,
}

fn make_session_parts(cloner: SessionClonerSlot) -> SessionChannelParts {
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (event_tx, event_rx) = std::sync::mpsc::channel();
    let (sftp_tx, sftp_rx) = tokio::sync::mpsc::unbounded_channel();
    let (sftp_event_tx, sftp_event_rx) = std::sync::mpsc::channel();
    SessionChannelParts {
        handle: SshSessionHandle {
            cmd_tx,
            event_rx,
            sftp_tx,
            sftp_event_rx,
            wake_cb: Arc::new(Mutex::new(None)),
            cloner,
        },
        cmd_rx,
        event_tx,
        sftp_rx,
        sftp_event_tx,
    }
}

/// Creates a detached session handle for unit tests that only inspect outbound commands.
#[cfg(test)]
pub fn test_session_handle() -> (
    SshSessionHandle,
    UnboundedReceiver<TransportCommand>,
    UnboundedReceiver<SftpCommand>,
) {
    let (handle, cmd_rx, sftp_rx, _event_tx) = test_session_handle_with_events();
    (handle, cmd_rx, sftp_rx)
}

/// Like [`test_session_handle`], also returning the transport event sender so tests can
/// inject `TransportEvent`s into a `TermHandle`.
#[cfg(test)]
pub fn test_session_handle_with_events() -> (
    SshSessionHandle,
    UnboundedReceiver<TransportCommand>,
    UnboundedReceiver<SftpCommand>,
    std::sync::mpsc::Sender<TransportEvent>,
) {
    let parts = make_session_parts(Arc::new(Mutex::new(None)));
    (parts.handle, parts.cmd_rx, parts.sftp_rx, parts.event_tx)
}

/// Opens a new SSH session channel (PTY + shell, plus its own SFTP channel loop) on an existing
/// authenticated SSH session without a fresh TCP connection or re-authentication.
/// Returns `None` if the source session has not finished connecting yet.
pub fn spawn_channel_clone(
    source: &SshSessionHandle,
    cols: u32,
    rows: u32,
) -> Option<SshSessionHandle> {
    let cloner = source.cloner.lock().ok()?.as_ref()?.clone();
    if let Ok(mut n) = cloner.active_channels.lock() {
        *n += 1;
    } else {
        return None;
    }
    let slot = source.cloner.clone();
    let parts = make_session_parts(slot);
    let SessionCloner {
        rt,
        ssh,
        _jump_keepalive,
        active_channels,
        channel_closed,
        agent_forwarding,
    } = cloner;
    let task_jumps = _jump_keepalive.clone();
    let wake_cb = parts.handle.wake_cb.clone();
    let handle = parts.handle;
    rt.spawn(async move {
        let _guard = ActiveChannelGuard {
            active_channels,
            channel_closed,
        };
        run_shell_channel(ShellChannelTask {
            handle: ssh,
            cols,
            rows,
            cmd_rx: parts.cmd_rx,
            event_tx: parts.event_tx,
            sftp_rx: parts.sftp_rx,
            sftp_event_tx: parts.sftp_event_tx,
            wake_cb: wake_cb.clone(),
            jump_keepalive: task_jumps,
            startup_command: None,
            agent_forwarding,
        })
        .await;
        if let Ok(mut guard) = wake_cb.lock() {
            *guard = None;
        }
    });
    Some(handle)
}

impl SshSessionHandle {
    /// Whether the underlying SSH session is authenticated and can open new shell channels.
    pub fn can_clone_channel(&self) -> bool {
        self.cloner.lock().map(|g| g.is_some()).unwrap_or(false)
    }

    /// True when both handles belong to the same underlying SSH connection/runtime group
    /// (e.g. a tab cloned via "new SSH channel" rather than a fresh TCP connection).
    pub fn shares_connection_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.cloner, &other.cloner)
    }

    pub fn send_input(&self, bytes: Vec<u8>) {
        let _ = self.cmd_tx.send(TransportCommand::Input(bytes));
    }

    pub fn send_resize(&self, cols: u32, rows: u32) {
        let _ = self.cmd_tx.send(TransportCommand::Resize { cols, rows });
    }

    pub fn disconnect(&self) {
        let _ = self.cmd_tx.send(TransportCommand::Disconnect);
    }

    pub fn sftp_list(&self, path: String) {
        let _ = self.sftp_tx.send(SftpCommand::List { path });
    }

    pub fn sftp_upload(&self, id: u64, local: PathBuf, remote: String, overwrite: bool) {
        let _ = self.sftp_tx.send(SftpCommand::Upload {
            id,
            local,
            remote,
            overwrite,
        });
    }

    pub fn sftp_download(&self, id: u64, remote: String, local: PathBuf, download_root: PathBuf) {
        let _ = self.sftp_tx.send(SftpCommand::Download {
            id,
            remote,
            local,
            download_root,
        });
    }

    pub fn sftp_cancel(&self, id: u64) {
        let _ = self.sftp_tx.send(SftpCommand::Cancel { id });
    }

    pub fn zmodem_config(&self, enabled: bool, download_dir: PathBuf) {
        let _ = self.cmd_tx.send(TransportCommand::ZmodemConfig {
            enabled,
            download_dir,
        });
    }

    pub fn zmodem_send_file(&self, path: PathBuf) {
        let _ = self.cmd_tx.send(TransportCommand::ZmodemSendFile { path });
    }

    pub fn zmodem_cancel(&self) {
        let _ = self.cmd_tx.send(TransportCommand::ZmodemCancel);
    }
}

/// Supported TCP forwarding modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForwardKind {
    Local,
    Remote,
    Dynamic,
}

/// Parsed forwarding specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardSpec {
    pub kind: ForwardKind,
    pub bind_host: String,
    pub listen_port: u16,
    pub target_host: String,
    pub target_port: u16,
}

/// Parses forwarding specs:
/// - `8080:host:80` / `L:8080:host:80` / `L:bind:8080:host:80`
/// - `R:2200:127.0.0.1:22` / `R:bind:2200:127.0.0.1:22`
/// - `D:1080` / `D:bind:1080` (local SOCKS5 proxy over SSH)
pub fn parse_forward_spec(spec: &str) -> Result<ForwardSpec, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("empty port forward spec".into());
    }
    let mut parts: Vec<&str> = trimmed.split(':').collect();
    let first = parts[0].trim();
    let kind = match first.to_ascii_uppercase().as_str() {
        "L" | "-L" => {
            parts.remove(0);
            ForwardKind::Local
        }
        "R" | "-R" => {
            parts.remove(0);
            ForwardKind::Remote
        }
        "D" | "-D" => {
            parts.remove(0);
            ForwardKind::Dynamic
        }
        _ => ForwardKind::Local,
    };
    let parse_port = |s: &str| -> Result<u16, String> {
        s.trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .ok_or_else(|| format!("invalid port in forward spec: {spec}"))
    };
    let valid_host = |h: &str| -> Result<String, String> {
        let h = h.trim();
        if h.is_empty() || h.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(format!("invalid host in forward spec: {spec}"));
        }
        Ok(h.to_string())
    };
    match (kind, parts.as_slice()) {
        (ForwardKind::Local, [lp, th, tp]) => Ok(ForwardSpec {
            kind,
            bind_host: "127.0.0.1".into(),
            listen_port: parse_port(lp)?,
            target_host: valid_host(th)?,
            target_port: parse_port(tp)?,
        }),
        (ForwardKind::Local, [bh, lp, th, tp]) => Ok(ForwardSpec {
            kind,
            bind_host: valid_host(bh)?,
            listen_port: parse_port(lp)?,
            target_host: valid_host(th)?,
            target_port: parse_port(tp)?,
        }),
        (ForwardKind::Remote, [rp, lh, lp]) => Ok(ForwardSpec {
            kind,
            bind_host: "127.0.0.1".into(),
            listen_port: parse_port(rp)?,
            target_host: valid_host(lh)?,
            target_port: parse_port(lp)?,
        }),
        (ForwardKind::Remote, [bh, rp, lh, lp]) => Ok(ForwardSpec {
            kind,
            bind_host: valid_host(bh)?,
            listen_port: parse_port(rp)?,
            target_host: valid_host(lh)?,
            target_port: parse_port(lp)?,
        }),
        (ForwardKind::Dynamic, [lp]) => Ok(ForwardSpec {
            kind,
            bind_host: "127.0.0.1".into(),
            listen_port: parse_port(lp)?,
            target_host: String::new(),
            target_port: 0,
        }),
        (ForwardKind::Dynamic, [bh, lp]) => Ok(ForwardSpec {
            kind,
            bind_host: valid_host(bh)?,
            listen_port: parse_port(lp)?,
            target_host: String::new(),
            target_port: 0,
        }),
        _ => Err(format!("invalid port forward spec: {spec}")),
    }
}

#[derive(Clone, Debug)]
struct RemoteForwardTarget {
    bind_port: u16,
    local_host: String,
    local_port: u16,
}

#[derive(Default)]
struct SshClientHandler {
    known_hosts: Option<Arc<KnownHosts>>,
    check_result: Arc<Mutex<Option<HostKeyCheckResult>>>,
    host_port: String,
    agent_forwarding: bool,
    remote_forwards: Arc<Vec<RemoteForwardTarget>>,
}

impl client::Handler for SshClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let Some((_algorithm, _base64_key, raw)) = server_key_parts(server_public_key) else {
            // Certificates are not verifiable against known_hosts here; fail closed.
            let _ = self.check_result.lock().map(|mut r| {
                *r = Some(HostKeyCheckResult::RejectedUnknown {
                    fingerprint: "unsupported-certificate".to_string(),
                })
            });
            return Ok(false);
        };
        let fingerprint = key_fingerprint(&raw);
        let host_port = self.host_port.clone();
        let (raw_host, port) = match host_port.rsplit_once(':') {
            Some((h, p)) => (h, p.parse::<u16>().unwrap_or(22)),
            None => (host_port.as_str(), 22),
        };
        let host = strip_host_brackets(raw_host);

        let result = self
            .known_hosts
            .as_ref()
            .map(|kh| kh.check(host, port, server_public_key))
            .unwrap_or(HostKeyCheckResult::Accepted { fingerprint });

        let _ = self
            .check_result
            .lock()
            .map(|mut r| *r = Some(result.clone()));

        match &result {
            HostKeyCheckResult::Accepted { .. } | HostKeyCheckResult::Added { .. } => Ok(true),
            HostKeyCheckResult::RejectedMismatch { .. }
            | HostKeyCheckResult::RejectedUnknown { .. }
            | HostKeyCheckResult::PendingConfirmation { .. } => Ok(false),
        }
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<russh::client::Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        let Some(target) = self
            .remote_forwards
            .iter()
            .find(|r| r.bind_port as u32 == connected_port)
            .cloned()
        else {
            drop(reply);
            return Ok(());
        };
        let _ = connected_address;
        match tokio::net::TcpStream::connect(format_host_port(
            &target.local_host,
            target.local_port,
        ))
        .await
        {
            Ok(mut local) => {
                reply.accept().await;
                let mut stream = channel.into_stream();
                tokio::spawn(async move {
                    let _ = tokio::io::copy_bidirectional(&mut local, &mut stream).await;
                });
            }
            Err(_) => {
                drop(reply);
            }
        }
        Ok(())
    }

    async fn server_channel_open_agent_forward(
        &mut self,
        channel: russh::Channel<russh::client::Msg>,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        if !self.agent_forwarding {
            drop(reply);
            return Ok(());
        }
        let Ok(mut agent) = connect_local_agent_stream().await else {
            drop(reply);
            return Ok(());
        };
        reply.accept().await;
        let mut stream = channel.into_stream();
        tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut agent).await;
        });
        Ok(())
    }
}

/// Opens a byte stream to the local SSH agent (Unix `SSH_AUTH_SOCK`, Windows Pageant).
async fn connect_local_agent_stream()
-> Result<Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin>, String> {
    #[cfg(unix)]
    {
        let path =
            std::env::var("SSH_AUTH_SOCK").map_err(|_| "SSH_AUTH_SOCK not set".to_string())?;
        let stream = tokio::net::UnixStream::connect(path)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Box::new(stream))
    }
    #[cfg(windows)]
    {
        let stream = pageant::PageantStream::new()
            .await
            .map_err(|e| format!("pageant connect: {e}"))?;
        Ok(Box::new(stream))
    }
}

fn spawn_runtime_thread<F>(name: &str, f: F) -> bool
where
    F: FnOnce(tokio::runtime::Runtime) + Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("zzzterm-tokio")
                .build()
            {
                Ok(rt) => rt,
                Err(_) => return,
            };
            f(rt);
        })
        .is_ok()
}

/// Spawns a dedicated Tokio runtime thread for this SSH session and returns channel endpoints.
pub fn spawn_ssh(mut target: SshTarget) -> SshSessionHandle {
    target.bind_session_context(
        KnownHosts::default_store().path().clone(),
        Arc::new(Mutex::new(None)),
    );
    let cloner_slot: SessionClonerSlot = Arc::new(Mutex::new(None));
    let parts = make_session_parts(cloner_slot.clone());
    let wake_cb = parts.handle.wake_cb.clone();
    let thread_cloner = cloner_slot;

    let spawned = spawn_runtime_thread("zzzterm-ssh-transport", move |rt| {
        let session_wake = wake_cb.clone();
        rt.block_on(async move {
            run_session(
                target,
                parts.cmd_rx,
                &parts.event_tx,
                parts.sftp_rx,
                &parts.sftp_event_tx,
                &session_wake,
                thread_cloner,
            )
            .await;
        });
        if let Ok(mut guard) = wake_cb.lock() {
            *guard = None;
        }
    });
    if !spawned {
        let fallback = make_session_parts(Arc::new(Mutex::new(None))).handle;
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = tx.send(TransportEvent::Error(
            "failed to spawn transport thread".into(),
        ));
        return SshSessionHandle {
            event_rx: rx,
            ..fallback
        };
    }

    parts.handle
}

/// Runs a short background connect+auth check without opening a shell. Result is sent to `result_tx`
/// and the optional `wake_cb` is invoked so the UI repaints. Never blocks the caller.
pub fn spawn_connection_test(
    mut target: SshTarget,
    result_tx: std::sync::mpsc::Sender<Result<(), String>>,
    wake_cb: WakeCallback,
) {
    target.bind_session_context(
        KnownHosts::default_store().path().clone(),
        Arc::new(Mutex::new(None)),
    );
    std::thread::Builder::new()
        .name("zzzterm-ssh-test".to_string())
        .spawn(move || {
            let outcome = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt.block_on(async move {
                    tokio::time::timeout(Duration::from_secs(8), connect_and_auth(&target))
                        .await
                        .unwrap_or_else(|_| Err("connection timed out (8s)".to_string()))
                        .map(|_| ())
                }),
                Err(e) => Err(format!("tokio runtime: {e}")),
            };
            let _ = result_tx.send(outcome);
            if let Ok(cb) = wake_cb.lock()
                && let Some(cb) = cb.as_ref()
            {
                cb();
            }
        })
        .ok();
}

fn notify(wake_cb: &WakeCallback) {
    if let Ok(cb) = wake_cb.lock()
        && let Some(cb) = cb.as_ref()
    {
        cb();
    }
}

fn emit(tx: &std::sync::mpsc::Sender<TransportEvent>, ev: TransportEvent, wake_cb: &WakeCallback) {
    let _ = tx.send(ev);
    notify(wake_cb);
}

const MAX_JUMP_DEPTH: usize = 4;

fn client_config(target: &SshTarget) -> Arc<client::Config> {
    let mut config = client::Config::default();
    config.nodelay = true;
    config.keepalive_interval = target.keepalive_secs.map(Duration::from_secs);
    // Generous timeout so multi-round MFA / interactive prompts never race a network idle timeout.
    config.inactivity_timeout = Some(Duration::from_secs(600));
    Arc::new(config)
}

/// Removes surrounding `[`/`]` brackets from an IPv6 literal host.
fn strip_host_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host)
}

/// Formats `host:port` for socket APIs / authority strings, bracketing bare IPv6 literals.
fn format_host_port(host: &str, port: u16) -> String {
    let host = host.trim();
    if host.starts_with('[') {
        format!("{host}:{port}")
    } else if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Builds the SOCKS5 CONNECT request bytes for `host:port`, using IP address ATYPs for
/// IPv4/IPv6 literals and DOMAINNAME otherwise.
fn socks5_connect_request(host: &str, port: u16) -> Result<Vec<u8>, String> {
    let bare = strip_host_brackets(host.trim());
    let mut req = vec![0x05, 0x01, 0x00];
    if let Ok(v4) = bare.parse::<std::net::Ipv4Addr>() {
        req.push(0x01);
        req.extend_from_slice(&v4.octets());
    } else if let Ok(v6) = bare.parse::<std::net::Ipv6Addr>() {
        req.push(0x04);
        req.extend_from_slice(&v6.octets());
    } else {
        let bytes = bare.as_bytes();
        if bytes.is_empty() || bytes.len() > 255 {
            return Err("target hostname too long for SOCKS5".to_string());
        }
        req.push(0x03);
        req.push(bytes.len() as u8);
        req.extend_from_slice(bytes);
    }
    req.extend_from_slice(&port.to_be_bytes());
    Ok(req)
}

async fn open_client(
    target: &SshTarget,
) -> Result<
    (
        client::Handle<SshClientHandler>,
        Arc<Mutex<Option<HostKeyCheckResult>>>,
    ),
    String,
> {
    let addr = format_host_port(&target.host, target.port);
    let check_result = target.host_key_result.clone();
    let handler = SshClientHandler {
        known_hosts: Some(Arc::new(KnownHosts::new(
            target
                .known_hosts_path
                .clone()
                .unwrap_or_else(|| KnownHosts::default_store().path().clone()),
            target.host_key_policy,
        ))),
        check_result: check_result.clone(),
        host_port: format_host_port(&target.host, target.port),
        agent_forwarding: target.agent_forwarding,
        remote_forwards: remote_forward_targets(&target.port_forwards),
    };
    // If a proxy is configured, connect through it first, then tunnel SSH over the proxy stream.
    let via_proxy = target.proxy.is_some();
    let stream: tokio::net::TcpStream = if let Some(proxy) = &target.proxy {
        connect_through_proxy(proxy, target.host.as_str(), target.port).await?
    } else {
        tokio::net::TcpStream::connect(&addr)
            .await
            .map_err(|e| format!("connect {addr}: {e}"))?
    };
    let suffix = if via_proxy { " via proxy" } else { "" };
    tokio::time::timeout(
        Duration::from_secs(15),
        client::connect_stream(client_config(target), stream, handler),
    )
    .await
    .map_err(|_| format!("connect {addr}{suffix}: timed out after 15s"))?
    .map_err(|e| format!("connect {addr}{suffix}: {e}"))
    .map(|h| (h, check_result))
}

/// Connects to `proxy` (socks5://host:port or http://host:port) and tunnels a connection to
/// `target_host:target_port`. Returns a `tokio::net::TcpStream` that is already connected
/// through the proxy (the proxy has done the CONNECT/SOCKS5 handshake).
/// Rejects CR/LF, whitespace and control characters in a hostname forwarded to a proxy,
/// preventing HTTP CONNECT request/header injection.
fn validate_tunnel_host(host: &str) -> Result<(), String> {
    if host.is_empty() || host.len() > 255 {
        return Err(format!("invalid proxy target host: {host}"));
    }
    let inner = if let Some(rest) = host.strip_prefix('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| format!("invalid proxy target host: {host}"))?;
        if !rest[end + 1..].is_empty() {
            return Err(format!("invalid proxy target host: {host}"));
        }
        &rest[..end]
    } else {
        host
    };
    if inner.is_empty()
        || !inner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'))
    {
        return Err(format!("invalid proxy target host: {host}"));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProxyConfig {
    scheme: &'static str,
    host_port: String,
    username: Option<String>,
    password: Option<String>,
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| -> Option<u8> {
                match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses `socks5://[user:pass@]host:port` or `http://[user:pass@]host:port`.
fn parse_proxy_url(proxy: &str) -> Result<ProxyConfig, String> {
    let (scheme, rest) = if let Some(rest) = proxy.strip_prefix("socks5://") {
        ("socks5", rest)
    } else if let Some(rest) = proxy.strip_prefix("http://") {
        ("http", rest)
    } else {
        return Err(format!(
            "unsupported proxy scheme: {proxy} (use socks5:// or http://)"
        ));
    };
    let (userinfo, host_port) = match rest.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, rest),
    };
    let host_port = host_port.trim();
    if host_port.is_empty()
        || host_port
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("invalid proxy address: {proxy}"));
    }
    let (username, password) = match userinfo {
        Some(info) => {
            let (u, p) = info.split_once(':').unwrap_or((info, ""));
            (Some(percent_decode(u)), Some(percent_decode(p)))
        }
        None => (None, None),
    };
    Ok(ProxyConfig {
        scheme,
        host_port: host_port.to_string(),
        username,
        password,
    })
}

fn remote_forward_targets(specs: &[String]) -> Arc<Vec<RemoteForwardTarget>> {
    Arc::new(
        specs
            .iter()
            .filter_map(|s| parse_forward_spec(s).ok())
            .filter(|f| f.kind == ForwardKind::Remote)
            .map(|f| RemoteForwardTarget {
                bind_port: f.listen_port,
                local_host: f.target_host,
                local_port: f.target_port,
            })
            .collect(),
    )
}

fn base64_encode_std(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let triple = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
        out.push(TABLE[((triple >> 18) & 63) as usize] as char);
        out.push(TABLE[((triple >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn http_connect_request(authority: &str, username: Option<&str>, password: Option<&str>) -> String {
    let mut head = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: Keep-Alive\r\n"
    );
    if let Some(user) = username {
        let creds = format!("{user}:{}", password.unwrap_or(""));
        head.push_str(&format!(
            "Proxy-Authorization: Basic {}\r\n",
            base64_encode_std(creds.as_bytes())
        ));
    }
    head.push_str("\r\n");
    head
}

fn socks5_greeting(has_credentials: bool) -> Vec<u8> {
    if has_credentials {
        vec![0x05, 0x02, 0x00, 0x02]
    } else {
        vec![0x05, 0x01, 0x00]
    }
}

fn socks5_auth_request(username: &str, password: &str) -> Result<Vec<u8>, String> {
    let u = username.as_bytes();
    let p = password.as_bytes();
    if u.len() > 255 || p.len() > 255 {
        return Err("proxy credentials too long for SOCKS5".to_string());
    }
    let mut req = Vec::with_capacity(3 + u.len() + p.len());
    req.push(0x01);
    req.push(u.len() as u8);
    req.extend_from_slice(u);
    req.push(p.len() as u8);
    req.extend_from_slice(p);
    Ok(req)
}

async fn connect_through_proxy(
    proxy: &str,
    target_host: &str,
    target_port: u16,
) -> Result<tokio::net::TcpStream, String> {
    validate_tunnel_host(target_host)?;
    let cfg = parse_proxy_url(proxy)?;
    let host_port = cfg.host_port;
    tokio::time::timeout(Duration::from_secs(15), async {
        let proxy_stream = tokio::net::TcpStream::connect(&host_port)
            .await
            .map_err(|e| format!("connect proxy {host_port}: {e}"))?;

        match cfg.scheme {
            "socks5" => {
                socks5_handshake(
                    proxy_stream,
                    target_host,
                    target_port,
                    cfg.username.as_deref(),
                    cfg.password.as_deref(),
                )
                .await
            }
            "http" => {
                http_connect_handshake(
                    proxy_stream,
                    target_host,
                    target_port,
                    cfg.username.as_deref(),
                    cfg.password.as_deref(),
                )
                .await
            }
            _ => Err(format!("unsupported proxy scheme: {}", cfg.scheme)),
        }
    })
    .await
    .map_err(|_| format!("proxy {host_port} handshake timed out after 15s"))?
}

/// Performs a SOCKS5 handshake (no-auth or username/password) and returns the tunnelled stream.
async fn socks5_handshake(
    mut stream: tokio::net::TcpStream,
    target_host: &str,
    target_port: u16,
    username: Option<&str>,
    password: Option<&str>,
) -> Result<tokio::net::TcpStream, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // 1. Greeting: version 5, offered methods (no-auth + username/password when configured).
    let has_creds = username.is_some();
    stream
        .write_all(&socks5_greeting(has_creds))
        .await
        .map_err(|e| e.to_string())?;
    let mut buf = [0u8; 2];
    stream
        .read_exact(&mut buf)
        .await
        .map_err(|e| e.to_string())?;
    if buf[0] != 0x05 {
        return Err(format!("socks5 greeting rejected: {:02x?}", buf));
    }
    match buf[1] {
        0x00 => {}
        0x02 => {
            let user = username.ok_or_else(|| {
                "socks5 proxy requested authentication but no credentials provided".to_string()
            })?;
            let req = socks5_auth_request(user, password.unwrap_or(""))?;
            stream.write_all(&req).await.map_err(|e| e.to_string())?;
            let mut auth_resp = [0u8; 2];
            stream
                .read_exact(&mut auth_resp)
                .await
                .map_err(|e| e.to_string())?;
            if auth_resp[0] != 0x01 || auth_resp[1] != 0x00 {
                return Err(format!(
                    "socks5 authentication rejected: {:02x?}",
                    auth_resp
                ));
            }
        }
        other => return Err(format!("socks5 greeting rejected: {:02x?}", [0x05, other])),
    }

    // 2. Connect request: version 5, CMD=CONNECT (0x01), RSV=0x00, ATYP/address/port.
    let req = socks5_connect_request(target_host, target_port)?;
    stream.write_all(&req).await.map_err(|e| e.to_string())?;

    let mut resp = [0u8; 4];
    stream
        .read_exact(&mut resp)
        .await
        .map_err(|e| e.to_string())?;
    if resp[0] != 0x05 || resp[1] != 0x00 {
        return Err(format!("socks5 connect rejected: {:02x?}", resp));
    }
    // Skip the bound address (ATYP + addr + 2-byte BND.PORT)
    let atyp = resp[3];
    let skip = match atyp {
        0x01 => 6, // IPv4 (4 bytes addr + 2 bytes port)
        0x03 => {
            let mut len_buf = [0u8; 1];
            stream
                .read_exact(&mut len_buf)
                .await
                .map_err(|e| e.to_string())?;
            len_buf[0] as usize + 2
        }
        0x04 => 18, // IPv6 (16 bytes addr + 2 bytes port)
        _ => return Err(format!("socks5 unexpected ATYP: {atyp:02x}")),
    };
    let mut skip_buf = vec![0u8; skip];
    stream
        .read_exact(&mut skip_buf)
        .await
        .map_err(|e| e.to_string())?;

    Ok(stream)
}

/// Performs an HTTP CONNECT handshake and returns the tunnelled stream.
async fn http_connect_handshake(
    mut stream: tokio::net::TcpStream,
    target_host: &str,
    target_port: u16,
    username: Option<&str>,
    password: Option<&str>,
) -> Result<tokio::net::TcpStream, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let authority = format_host_port(target_host, target_port);
    let request = http_connect_request(&authority, username, password);
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|e| e.to_string())?;

    // Read one byte at a time so the SSH banner arriving with the CONNECT response
    // is never consumed and discarded along with the headers.
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("proxy closed connection during CONNECT".to_string());
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
        if buf.len() > 64 * 1024 {
            return Err("proxy response too large".to_string());
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let status_line = head.lines().next().unwrap_or("");
    if !(status_line.starts_with("HTTP/1.0 200") || status_line.starts_with("HTTP/1.1 200")) {
        return Err(format!("HTTP CONNECT failed: {status_line}"));
    }

    Ok(stream)
}

async fn open_client_via_stream<R>(
    target: &SshTarget,
    stream: R,
    label: &str,
) -> Result<
    (
        client::Handle<SshClientHandler>,
        Arc<Mutex<Option<HostKeyCheckResult>>>,
    ),
    String,
>
where
    R: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let check_result = target.host_key_result.clone();
    let handler = SshClientHandler {
        known_hosts: Some(Arc::new(KnownHosts::new(
            target
                .known_hosts_path
                .clone()
                .unwrap_or_else(|| KnownHosts::default_store().path().clone()),
            target.host_key_policy,
        ))),
        check_result: check_result.clone(),
        host_port: label.to_string(),
        agent_forwarding: target.agent_forwarding,
        remote_forwards: remote_forward_targets(&target.port_forwards),
    };
    tokio::time::timeout(
        Duration::from_secs(20),
        client::connect_stream(client_config(target), stream, handler),
    )
    .await
    .map_err(|_| format!("connect {label} via jump: SSH handshake timed out after 20s"))?
    .map_err(|e| format!("connect {label} via jump: SSH handshake failed: {e}"))
    .map(|h| (h, check_result))
}

async fn auth_publickey(
    handle: &mut client::Handle<SshClientHandler>,
    user: &str,
    key: russh::keys::PrivateKey,
) -> Result<AuthResult, String> {
    let hash: Option<HashAlg> = if key.algorithm().is_rsa() {
        handle
            .best_supported_rsa_hash()
            .await
            .ok()
            .flatten()
            .flatten()
    } else {
        None
    };
    let pk = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
    handle
        .authenticate_publickey(user, pk)
        .await
        .map_err(|e| format!("publickey auth error: {e}"))
}

async fn auth_agent(
    handle: &mut client::Handle<SshClientHandler>,
    user: &str,
) -> Result<bool, String> {
    #[cfg(unix)]
    let mut agent: AgentClient<tokio::net::UnixStream> = {
        let path =
            std::env::var("SSH_AUTH_SOCK").map_err(|e| format!("SSH_AUTH_SOCK not set: {e}"))?;
        let stream = tokio::net::UnixStream::connect(path)
            .await
            .map_err(|e| format!("ssh-agent connect (SSH_AUTH_SOCK): {e}"))?;
        AgentClient::connect(stream)
    };
    #[cfg(windows)]
    let mut agent: AgentClient<pageant::PageantStream> = {
        let stream = pageant::PageantStream::new()
            .await
            .map_err(|e| format!("pageant connect: {e}"))?;
        AgentClient::connect(stream)
    };
    let identities = agent
        .request_identities()
        .await
        .map_err(|e| format!("ssh-agent identities: {e}"))?;
    for id in identities {
        let pubkey: PublicKey = match id {
            AgentIdentity::PublicKey { key, .. } => key,
            _ => continue,
        };
        let hash: Option<HashAlg> = if pubkey.algorithm().is_rsa() {
            handle
                .best_supported_rsa_hash()
                .await
                .ok()
                .flatten()
                .flatten()
        } else {
            None
        };
        if let Ok(res) = handle
            .authenticate_publickey_with(user, pubkey, hash, &mut agent)
            .await
            && res.success()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn remember_remaining(rem: &mut Option<MethodSet>, res: &AuthResult) {
    if let AuthResult::Failure {
        remaining_methods, ..
    } = res
    {
        *rem = Some(remaining_methods.clone());
    }
}

fn emit_auth_text(
    tx: &std::sync::mpsc::Sender<TransportEvent>,
    text: impl Into<Vec<u8>>,
    wake_cb: &WakeCallback,
) {
    emit(tx, TransportEvent::Output(text.into()), wake_cb);
}

async fn authenticate_non_interactive_on(
    handle: &mut client::Handle<SshClientHandler>,
    target: &SshTarget,
) -> Result<(), String> {
    let auth_result = match &target.auth {
        SshAuth::Password(password) => handle
            .authenticate_password(&target.username, password)
            .await
            .map_err(|e| format!("auth error: {e}"))?,
        SshAuth::KeyFile { path, passphrase } => {
            let key = russh::keys::load_secret_key(path, passphrase.as_deref())
                .map_err(|e| format!("load key {}: {e}", path.display()))?;
            auth_publickey(handle, &target.username, key).await?
        }
        SshAuth::Agent => {
            if auth_agent(handle, &target.username).await? {
                return Ok(());
            }
            return Err("no usable keys in ssh-agent".to_string());
        }
    };
    if auth_result.success() {
        Ok(())
    } else {
        Err(format!(
            "authentication failed for {}@{}",
            target.username, target.host
        ))
    }
}

/// Non-interactive authentication used by `spawn_connection_test` (never prompts or hangs).
/// Supports ProxyJump chains via `direct-tcpip` channels.
async fn connect_and_auth(target: &SshTarget) -> Result<client::Handle<SshClientHandler>, String> {
    let mut keepalive = Vec::new();
    let (handle, _check) = connect_and_auth_chain(target, &mut keepalive, 0).await?;
    Ok(handle)
}

async fn connect_and_auth_chain(
    target: &SshTarget,
    keepalive: &mut Vec<client::Handle<SshClientHandler>>,
    depth: usize,
) -> Result<
    (
        client::Handle<SshClientHandler>,
        Arc<Mutex<Option<HostKeyCheckResult>>>,
    ),
    String,
> {
    if depth > MAX_JUMP_DEPTH {
        return Err(format!("jump chain exceeds max depth ({MAX_JUMP_DEPTH})"));
    }
    if let Some(jump) = target.jump.as_deref() {
        let (jh, _jump_check) =
            Box::pin(connect_and_auth_chain(jump, keepalive, depth + 1)).await?;
        keepalive.push(jh);
        let jh_ref = keepalive.last().expect("just pushed jump handle");
        let label = format!("{}:{}", target.host, target.port);
        let ch = tokio::time::timeout(
            Duration::from_secs(15),
            jh_ref.channel_open_direct_tcpip(&target.host, target.port as u32, "127.0.0.1", 0u32),
        )
        .await
        .map_err(|_| format!("jump direct-tcpip to {label} timed out"))?
        .map_err(|e| format!("jump direct-tcpip to {label} failed: {e}"))?;
        let (mut handle, check_result) =
            open_client_via_stream(target, ch.into_stream(), &label).await?;
        authenticate_non_interactive_on(&mut handle, target).await?;
        Ok((handle, check_result))
    } else {
        let (mut handle, check_result) = open_client(target).await?;
        authenticate_non_interactive_on(&mut handle, target).await?;
        Ok((handle, check_result))
    }
}

async fn load_key_with_optional_prompt(
    target: &SshTarget,
    path: &std::path::Path,
    passphrase: &Option<String>,
    cmd_rx: &mut UnboundedReceiver<TransportCommand>,
    event_tx: &std::sync::mpsc::Sender<TransportEvent>,
    wake_cb: &WakeCallback,
) -> Result<Option<russh::keys::PrivateKey>, String> {
    let mut loaded = russh::keys::load_secret_key(path, passphrase.as_deref());
    if loaded.is_err() && target.interactive {
        for attempt in 1..=3 {
            emit_auth_text(
                event_tx,
                format!("Enter passphrase for key '{}': ", path.display()),
                wake_cb,
            );
            let pw = match read_interactive_line(cmd_rx, event_tx, wake_cb, false).await {
                Ok(p) => p,
                Err(e) => {
                    emit_auth_text(event_tx, "\r\n", wake_cb);
                    return Err(e);
                }
            };
            loaded = russh::keys::load_secret_key(path, Some(&pw));
            if loaded.is_ok() {
                break;
            }
            if attempt < 3 {
                emit_auth_text(
                    event_tx,
                    "Passphrase incorrect, please try again.\r\n",
                    wake_cb,
                );
            }
        }
    }
    match loaded {
        Ok(key) => Ok(Some(key)),
        Err(e) => {
            if !target.interactive {
                return Err(format!("load key {}: {e}", path.display()));
            }
            emit_auth_text(
                event_tx,
                format!("load key {}: {e}\r\n", path.display()),
                wake_cb,
            );
            Ok(None)
        }
    }
}

/// Interactive SSH login for terminal tabs (including bastion/jump hosts).
/// Opens any ProxyJump chain first (each hop authenticated before tunneling to the next),
/// then authenticates the target. All interactive prompts go to the VT via
/// `TransportEvent::Output` and answers come from `cmd_rx` on the transport thread.
async fn open_authenticated_terminal(
    target: &SshTarget,
    cmd_rx: &mut UnboundedReceiver<TransportCommand>,
    event_tx: &std::sync::mpsc::Sender<TransportEvent>,
    wake_cb: &WakeCallback,
    keepalive: &mut Vec<client::Handle<SshClientHandler>>,
    depth: usize,
) -> Result<
    (
        client::Handle<SshClientHandler>,
        Arc<Mutex<Option<HostKeyCheckResult>>>,
    ),
    String,
> {
    if depth > MAX_JUMP_DEPTH {
        return Err(format!("跳板机层级超过上限 ({MAX_JUMP_DEPTH})"));
    }
    if let Some(jump) = target.jump.as_deref() {
        emit_auth_text(
            event_tx,
            format!(
                "\r\n[跳板机 {}@{}:{} 登录]\r\n",
                jump.username, jump.host, jump.port
            ),
            wake_cb,
        );
        let (jh, _jump_check) = Box::pin(open_authenticated_terminal(
            jump,
            cmd_rx,
            event_tx,
            wake_cb,
            keepalive,
            depth + 1,
        ))
        .await?;
        emit_auth_text(
            event_tx,
            format!(
                "[跳板机 {}@{}:{} 已连接]\r\n",
                jump.username, jump.host, jump.port
            ),
            wake_cb,
        );
        keepalive.push(jh);
        let jh_ref = keepalive.last().expect("just pushed jump handle");
        let label = format!("{}:{}", target.host, target.port);
        let ch = tokio::time::timeout(
            Duration::from_secs(15),
            jh_ref.channel_open_direct_tcpip(&target.host, target.port as u32, "127.0.0.1", 0u32),
        )
        .await
        .map_err(|_| format!("跳板机打开到 {label} 的通道超时"))?
        .map_err(|e| format!("跳板机 direct-tcpip 到 {label} 失败: {e}"))?;
        emit_auth_text(
            event_tx,
            format!("[经跳板机中转连接目标 {label}]\r\n"),
            wake_cb,
        );
        let (mut handle, check_result) =
            open_client_via_stream(target, ch.into_stream(), &label).await?;
        authenticate_terminal_on(&mut handle, target, cmd_rx, event_tx, wake_cb).await?;
        Ok((handle, check_result))
    } else {
        let (mut handle, check_result) = open_client(target).await?;
        authenticate_terminal_on(&mut handle, target, cmd_rx, event_tx, wake_cb).await?;
        Ok((handle, check_result))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InteractiveAuthStep {
    Password,
    KeyboardInteractive,
    PublicKey,
}

/// Picks the next interactive method based on the server's ordered `remaining_methods`
/// (or a sensible default before the first server response) plus per-method attempt budgets.
fn choose_next_auth_step(
    target: &SshTarget,
    remaining: &Option<MethodSet>,
    pw_attempts: u32,
    ki_sessions: u32,
    pk_attempts: u32,
) -> Option<InteractiveAuthStep> {
    let pick = |kind: MethodKind| -> Option<InteractiveAuthStep> {
        match kind {
            MethodKind::Password if pw_attempts < 5 => Some(InteractiveAuthStep::Password),
            MethodKind::KeyboardInteractive if ki_sessions < 8 => {
                Some(InteractiveAuthStep::KeyboardInteractive)
            }
            MethodKind::PublicKey
                if pk_attempts < 2 && matches!(target.auth, SshAuth::KeyFile { .. }) =>
            {
                Some(InteractiveAuthStep::PublicKey)
            }
            _ => None,
        }
    };

    if let Some(set) = remaining {
        if set.is_empty() {
            return None;
        }
        // MethodSet preserves the server's advertised order (e.g. keyboard-interactive first).
        for &kind in set.iter() {
            if let Some(step) = pick(kind) {
                return Some(step);
            }
        }
        None
    } else {
        let default_order: [MethodKind; 2] = match target.auth {
            SshAuth::Password(_) => [MethodKind::Password, MethodKind::KeyboardInteractive],
            _ => [MethodKind::KeyboardInteractive, MethodKind::Password],
        };
        default_order.into_iter().find_map(pick)
    }
}

/// Multi-stage interactive authentication driven by `remaining_methods` and `partial_success`.
/// Handles:
/// - password partial_success -> keyboard-interactive / OTP second factor
/// - keyboard-interactive multi-round prompts (JumpServer: password -> MFA code, or combined prompts)
/// - OTP retry rounds inside a KI session, and empty-prompt banner rounds
/// - fallback between password and KI according to server-advertised `remaining_methods`.
async fn authenticate_terminal_on(
    handle: &mut client::Handle<SshClientHandler>,
    target: &SshTarget,
    cmd_rx: &mut UnboundedReceiver<TransportCommand>,
    event_tx: &std::sync::mpsc::Sender<TransportEvent>,
    wake_cb: &WakeCallback,
) -> Result<(), String> {
    let mut remaining: Option<MethodSet> = None;

    // 1) Try configured non-interactive credentials first.
    match &target.auth {
        SshAuth::Password(password) if !password.is_empty() => {
            let res = handle
                .authenticate_password(&target.username, password.clone())
                .await
                .map_err(|e| format!("password auth error: {e}"))?;
            if res.success() {
                return Ok(());
            }
            remember_remaining(&mut remaining, &res);
            if matches!(
                res,
                AuthResult::Failure {
                    partial_success: true,
                    ..
                }
            ) {
                emit_auth_text(
                    event_tx,
                    "\r\nPassword verified (partial success), additional authentication required.\r\n",
                    wake_cb,
                );
            } else {
                emit_auth_text(event_tx, "\r\nPermission denied (password).\r\n", wake_cb);
            }
        }
        SshAuth::KeyFile { path, passphrase } => {
            if let Some(key) =
                load_key_with_optional_prompt(target, path, passphrase, cmd_rx, event_tx, wake_cb)
                    .await?
            {
                let res = auth_publickey(handle, &target.username, key).await?;
                if res.success() {
                    return Ok(());
                }
                remember_remaining(&mut remaining, &res);
                emit_auth_text(event_tx, "Permission denied (publickey).\r\n", wake_cb);
            }
        }
        SshAuth::Agent => match auth_agent(handle, &target.username).await {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) => emit_auth_text(event_tx, format!("ssh-agent: {e}\r\n"), wake_cb),
        },
        _ => {}
    }

    if !target.interactive {
        return Err(format!(
            "authentication failed for {}@{}",
            target.username, target.host
        ));
    }

    // 2) Interactive multi-stage loop (MFA / 2FA / OTP / JumpServer).
    let mut pw_attempts = 0u32;
    let mut ki_sessions = 0u32;
    let mut pk_attempts = 0u32;

    while let Some(step) =
        choose_next_auth_step(target, &remaining, pw_attempts, ki_sessions, pk_attempts)
    {
        match step {
            InteractiveAuthStep::Password => {
                pw_attempts += 1;
                emit_auth_text(
                    event_tx,
                    format!("{}@{}'s password: ", target.username, target.host),
                    wake_cb,
                );
                let pw = match read_interactive_line(cmd_rx, event_tx, wake_cb, false).await {
                    Ok(p) => p,
                    Err(e) => {
                        emit_auth_text(event_tx, "\r\n", wake_cb);
                        return Err(e);
                    }
                };
                match handle.authenticate_password(&target.username, pw).await {
                    Ok(res) if res.success() => return Ok(()),
                    Ok(res) => {
                        let partial = matches!(
                            res,
                            AuthResult::Failure {
                                partial_success: true,
                                ..
                            }
                        );
                        remember_remaining(&mut remaining, &res);
                        if partial {
                            emit_auth_text(
                                event_tx,
                                "Password verified (partial success), additional authentication required.\r\n",
                                wake_cb,
                            );
                        } else {
                            emit_auth_text(
                                event_tx,
                                "Permission denied, please try again.\r\n",
                                wake_cb,
                            );
                        }
                    }
                    Err(e) => return Err(format!("password auth error: {e}")),
                }
            }
            InteractiveAuthStep::KeyboardInteractive => {
                ki_sessions += 1;
                let mut response = handle
                    .authenticate_keyboard_interactive_start(
                        &target.username,
                        Option::<String>::None,
                    )
                    .await
                    .map_err(|e| format!("keyboard-interactive start: {e}"))?;
                let mut rounds = 0u8;
                let mut empty_rounds = 0u8;
                let mut ki_prompted = false;
                let mut aborted = false;
                loop {
                    match response {
                        KeyboardInteractiveAuthResponse::Success => return Ok(()),
                        KeyboardInteractiveAuthResponse::Failure {
                            remaining_methods,
                            partial_success,
                        } => {
                            remaining = Some(remaining_methods);
                            if ki_prompted {
                                if partial_success {
                                    emit_auth_text(
                                        event_tx,
                                        "Partially authenticated, continuing with remaining methods.\r\n",
                                        wake_cb,
                                    );
                                } else {
                                    emit_auth_text(
                                        event_tx,
                                        "Permission denied (keyboard-interactive).\r\n",
                                        wake_cb,
                                    );
                                }
                            }
                            break;
                        }
                        KeyboardInteractiveAuthResponse::InfoRequest {
                            name,
                            instructions,
                            prompts,
                        } => {
                            rounds += 1;
                            if rounds > 24 || empty_rounds > 6 {
                                if aborted {
                                    return Err("too many keyboard-interactive rounds".to_string());
                                }
                                // Answer with an empty response so the server's pending
                                // USERAUTH_INFO_REQUEST is completed instead of desynchronizing.
                                emit_auth_text(
                                    event_tx,
                                    "Keyboard-interactive round limit reached.\r\n",
                                    wake_cb,
                                );
                                aborted = true;
                                response = handle
                                    .authenticate_keyboard_interactive_respond(vec![])
                                    .await
                                    .map_err(|e| format!("keyboard-interactive respond: {e}"))?;
                                continue;
                            }
                            let mut header = String::new();
                            if !name.is_empty() || !instructions.is_empty() {
                                if !name.is_empty() {
                                    header.push_str(&name);
                                    header.push_str("\r\n");
                                }
                                if !instructions.is_empty() {
                                    header.push_str(&instructions);
                                    header.push_str("\r\n");
                                }
                            }
                            if !header.is_empty() {
                                emit_auth_text(event_tx, header, wake_cb);
                            }
                            if prompts.is_empty() {
                                empty_rounds += 1;
                            } else {
                                empty_rounds = 0;
                                ki_prompted = true;
                            }
                            let mut answers = Vec::with_capacity(prompts.len());
                            for p in &prompts {
                                emit_auth_text(event_tx, p.prompt.clone().into_bytes(), wake_cb);
                                match read_interactive_line(cmd_rx, event_tx, wake_cb, p.echo).await
                                {
                                    Ok(ans) => answers.push(ans),
                                    Err(e) => {
                                        emit_auth_text(event_tx, "\r\n", wake_cb);
                                        return Err(e);
                                    }
                                }
                            }
                            response = handle
                                .authenticate_keyboard_interactive_respond(answers)
                                .await
                                .map_err(|e| format!("keyboard-interactive respond: {e}"))?;
                        }
                    }
                }
            }
            InteractiveAuthStep::PublicKey => {
                pk_attempts += 1;
                if let SshAuth::KeyFile { path, passphrase } = &target.auth {
                    let mut loaded = russh::keys::load_secret_key(path, passphrase.as_deref());
                    if loaded.is_err() {
                        for _ in 0..3 {
                            emit_auth_text(
                                event_tx,
                                format!("Enter passphrase for key '{}': ", path.display()),
                                wake_cb,
                            );
                            let Ok(pw) =
                                read_interactive_line(cmd_rx, event_tx, wake_cb, false).await
                            else {
                                return Err("用户取消交互式登录".to_string());
                            };
                            loaded = russh::keys::load_secret_key(path, Some(&pw));
                            if loaded.is_ok() {
                                break;
                            }
                        }
                    }
                    if let Ok(key) = loaded {
                        let res = auth_publickey(handle, &target.username, key).await?;
                        if res.success() {
                            return Ok(());
                        }
                        remember_remaining(&mut remaining, &res);
                        emit_auth_text(event_tx, "Permission denied (publickey).\r\n", wake_cb);
                    }
                }
            }
        }
    }

    let msg = format!(
        "SSH interactive authentication failed for {}@{}",
        target.username, target.host
    );
    emit_auth_text(event_tx, format!("\x1b[31m{msg}\x1b[0m\r\n"), wake_cb);
    Err(msg)
}

/// Reads one canonical line of user input for an interactive auth prompt.
/// Supports UTF-8 backspace, hides input when `echo == false`, echoes it when `echo == true`,
/// handles Ctrl+C / Ctrl+D (empty line) as cancel, and skips terminal CSI replies (e.g. DA).
/// Never blocks the UI thread and times out after 120 seconds of prompt lifetime.
async fn read_interactive_line(
    cmd_rx: &mut UnboundedReceiver<TransportCommand>,
    event_tx: &std::sync::mpsc::Sender<TransportEvent>,
    wake_cb: &WakeCallback,
    echo: bool,
) -> Result<String, String> {
    const MAX_INTERACTIVE_INPUT: usize = 4096;
    let mut buf: Vec<u8> = Vec::new();
    let mut in_esc = false;
    let deadline = tokio::time::sleep(Duration::from_secs(120));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            _ = &mut deadline => {
                return Err("交互式登录输入超时（120 秒无输入）".to_string());
            }
            msg = cmd_rx.recv() => {
                let Some(cmd) = msg else {
                    return Err("会话已关闭".to_string());
                };
                let bytes = match cmd {
                    TransportCommand::Input(b) => b,
                    TransportCommand::Disconnect => return Err("用户取消连接".to_string()),
                    _ => continue,
                };
                for &byte in &bytes {
                    if in_esc {
                        if (0x40..=0x7e).contains(&byte) && byte != b'[' {
                            in_esc = false;
                        }
                        continue;
                    }
                    if byte == 0x1b {
                        in_esc = true;
                        continue;
                    }
                    match byte {
                        0x03 => {
                            emit_auth_text(event_tx, "^C".as_bytes().to_vec(), wake_cb);
                            return Err("用户取消交互式登录".to_string());
                        }
                        0x04 if buf.is_empty() => {
                            return Err("用户取消交互式登录（EOF）".to_string());
                        }
                        b'\r' | b'\n' => {
                            emit_auth_text(event_tx, b"\r\n".to_vec(), wake_cb);
                            return Ok(String::from_utf8(buf).unwrap_or_else(|e| {
                                String::from_utf8_lossy(e.as_bytes()).into_owned()
                            }));
                        }
                        0x7f | 0x08 => {
                            if !buf.is_empty() {
                                buf.pop();
                                while !buf.is_empty() && std::str::from_utf8(&buf).is_err() {
                                    buf.pop();
                                }
                                if echo {
                                    emit_auth_text(event_tx, b"\x08 \x08".to_vec(), wake_cb);
                                }
                            }
                        }
                        b if b >= 0x20 && buf.len() < MAX_INTERACTIVE_INPUT => {
                            buf.push(b);
                            if echo {
                                emit_auth_text(event_tx, vec![b], wake_cb);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

async fn run_session(
    target: SshTarget,
    mut cmd_rx: UnboundedReceiver<TransportCommand>,
    event_tx: &std::sync::mpsc::Sender<TransportEvent>,
    sftp_rx: UnboundedReceiver<SftpCommand>,
    sftp_event_tx: &std::sync::mpsc::Sender<SftpEvent>,
    wake_cb: &WakeCallback,
    cloner_slot: SessionClonerSlot,
) {
    // Bastion sessions are shared via Arc so cloned shell channels also keep the tunnel alive.
    let mut jump_handles: Vec<client::Handle<SshClientHandler>> = Vec::new();
    // Emit the host-key check result in both success and failure paths so a rejected
    // (mismatched/unknown/certificate) key is surfaced with its fingerprint and saved keys.
    let emit_host_key_result = || {
        if let Ok(mut slot) = target.host_key_result.lock()
            && let Some(result) = slot.take()
        {
            emit(event_tx, TransportEvent::HostKey(result), wake_cb);
        }
    };
    let handle = match open_authenticated_terminal(
        &target,
        &mut cmd_rx,
        event_tx,
        wake_cb,
        &mut jump_handles,
        0,
    )
    .await
    {
        Ok((h, _check_result)) => {
            emit_host_key_result();
            h
        }
        Err(e) => {
            emit_host_key_result();
            if e.contains("取消") || e.contains("会话已关闭") {
                emit(event_tx, TransportEvent::Disconnected(e), wake_cb);
            } else {
                emit(event_tx, TransportEvent::Error(e), wake_cb);
            }
            return;
        }
    };

    let handle_arc = Arc::new(handle);
    let jump_keepalive = Arc::new(jump_handles);
    let active_channels = Arc::new(Mutex::new(1usize));
    let channel_closed = Arc::new(Notify::new());
    if let Ok(mut slot) = cloner_slot.lock() {
        *slot = Some(SessionCloner {
            rt: tokio::runtime::Handle::current(),
            ssh: handle_arc.clone(),
            _jump_keepalive: jump_keepalive.clone(),
            active_channels: active_channels.clone(),
            channel_closed: channel_closed.clone(),
            agent_forwarding: target.agent_forwarding,
        });
    }

    // Start local/remote/dynamic forwarding configured for this connection.
    let mut remote_forward_requests: Vec<(String, u32)> = Vec::new();
    for forward_spec in &target.port_forwards {
        let parsed = match parse_forward_spec(forward_spec) {
            Ok(p) => p,
            Err(e) => {
                emit(event_tx, TransportEvent::Notice(e), wake_cb);
                continue;
            }
        };
        match parsed.kind {
            ForwardKind::Local => {
                let handle_clone = handle_arc.clone();
                let wake_cb_clone = wake_cb.clone();
                let event_tx_clone = event_tx.clone();
                let event_tx_listener = event_tx.clone();
                let wake_cb_listener = wake_cb.clone();
                let bind_host = parsed.bind_host.clone();
                let listen_port = parsed.listen_port;
                let remote_host = parsed.target_host.clone();
                let remote_port = parsed.target_port;
                tokio::spawn(async move {
                    if let Err(e) = run_port_forward_listener(
                        &bind_host,
                        listen_port,
                        &remote_host,
                        remote_port,
                        handle_clone,
                        event_tx_clone,
                        wake_cb_clone,
                    )
                    .await
                    {
                        let _ = event_tx_listener.send(TransportEvent::Notice(format!(
                            "port forward listener {listen_port} stopped: {e}"
                        )));
                        notify(&wake_cb_listener);
                    }
                });
            }
            ForwardKind::Dynamic => {
                let handle_clone = handle_arc.clone();
                let wake_cb_clone = wake_cb.clone();
                let event_tx_clone = event_tx.clone();
                let event_tx_listener = event_tx.clone();
                let wake_cb_listener = wake_cb.clone();
                let bind_host = parsed.bind_host.clone();
                let listen_port = parsed.listen_port;
                tokio::spawn(async move {
                    if let Err(e) = run_dynamic_socks5_listener(
                        &bind_host,
                        listen_port,
                        handle_clone,
                        event_tx_clone,
                        wake_cb_clone,
                    )
                    .await
                    {
                        let _ = event_tx_listener.send(TransportEvent::Notice(format!(
                            "dynamic SOCKS5 listener {listen_port} stopped: {e}"
                        )));
                        notify(&wake_cb_listener);
                    }
                });
            }
            ForwardKind::Remote => {
                match handle_arc
                    .tcpip_forward(parsed.bind_host.clone(), parsed.listen_port as u32)
                    .await
                {
                    Ok(port) => {
                        remote_forward_requests.push((parsed.bind_host.clone(), port));
                        emit(
                            event_tx,
                            TransportEvent::Output(
                                format!(
                                    "\x1b[32m[remote forward] {}:{port} -> {}:{}\x1b[0m\r\n",
                                    parsed.bind_host, parsed.target_host, parsed.target_port
                                )
                                .into_bytes(),
                            ),
                            wake_cb,
                        );
                    }
                    Err(e) => emit(
                        event_tx,
                        TransportEvent::Notice(format!(
                            "remote forward {}:{} failed: {e}",
                            parsed.bind_host, parsed.listen_port
                        )),
                        wake_cb,
                    ),
                }
            }
        }
    }

    run_shell_channel(ShellChannelTask {
        handle: handle_arc.clone(),
        cols: target.cols,
        rows: target.rows,
        cmd_rx,
        event_tx: event_tx.clone(),
        sftp_rx,
        sftp_event_tx: sftp_event_tx.clone(),
        wake_cb: wake_cb.clone(),
        jump_keepalive: jump_keepalive.clone(),
        startup_command: target.startup_command.clone(),
        agent_forwarding: target.agent_forwarding,
    })
    .await;

    if let Ok(mut slot) = cloner_slot.lock() {
        *slot = None;
    }
    for (bind_host, port) in remote_forward_requests {
        let _ = handle_arc.cancel_tcpip_forward(bind_host, port).await;
    }
    // Keep the Tokio runtime (and the shared SSH connection) alive for cloned shell channels
    // even after the primary tab has been closed. Wait on a Notify instead of polling.
    loop {
        let alive = active_channels.lock().map(|n| *n > 0).unwrap_or(false);
        if !alive {
            break;
        }
        channel_closed.notified().await;
    }
    let _ = handle_arc
        .disconnect(Disconnect::ByApplication, "bye", "en")
        .await;
}

/// Runs a local TCP listener that forwards connections through the SSH session to
/// `remote_host:remote_port`. Each accepted local connection opens a direct-tcpip channel
/// on the SSH session.
async fn run_port_forward_listener(
    bind_host: &str,
    local_port: u16,
    remote_host: &str,
    remote_port: u16,
    handle: Arc<client::Handle<SshClientHandler>>,
    event_tx: std::sync::mpsc::Sender<TransportEvent>,
    wake_cb: WakeCallback,
) -> Result<(), String> {
    let listener = tokio::net::TcpListener::bind((bind_host, local_port))
        .await
        .map_err(|e| format!("bind {bind_host}:{local_port}: {e}"))?;
    emit(
        &event_tx,
        TransportEvent::Output(
            format!("\x1b[32m[port forward] listening {bind_host}:{local_port} -> {remote_host}:{remote_port}\x1b[0m\r\n").into_bytes(),
        ),
        &wake_cb,
    );
    loop {
        let (mut local_stream, peer_addr) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                emit(
                    &event_tx,
                    TransportEvent::Notice(format!("port forward accept error: {e}")),
                    &wake_cb,
                );
                continue;
            }
        };
        let handle_clone = handle.clone();
        let event_tx_clone = event_tx.clone();
        let wake_cb_clone = wake_cb.clone();
        let rh = remote_host.to_string();
        let rp = remote_port;
        tokio::spawn(async move {
            match handle_clone
                .channel_open_direct_tcpip(&rh, rp as u32, &peer_addr.to_string(), 0u32)
                .await
            {
                Ok(mut remote_channel) => {
                    let mut remote_writer = remote_channel.make_writer();
                    let mut remote_reader = remote_channel.make_reader();
                    let mut local_buf = [0u8; 65536];
                    let mut remote_buf = [0u8; 65536];
                    loop {
                        tokio::select! {
                            // local -> remote
                            res = local_stream.read(&mut local_buf) => {
                                match res {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        if remote_writer.write_all(&local_buf[..n]).await.is_err() { break; }
                                        if remote_writer.flush().await.is_err() { break; }
                                    }
                                    Err(_) => break,
                                }
                            }
                            // remote -> local
                            res = remote_reader.read(&mut remote_buf) => {
                                match res {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        if local_stream.write_all(&remote_buf[..n]).await.is_err() { break; }
                                        if local_stream.flush().await.is_err() { break; }
                                    }
                                    Err(_) => break,
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    emit(
                        &event_tx_clone,
                        TransportEvent::Notice(format!("port forward channel open failed: {e}")),
                        &wake_cb_clone,
                    );
                }
            }
        });
    }
}

#[cfg(test)]
/// Parses a SOCKS5 CONNECT request (starting at `VER CMD RSV ATYP`), returning
/// `(target_host, target_port, consumed_bytes)`.
fn parse_socks5_connect_request(buf: &[u8]) -> Result<(String, u16, usize), String> {
    if buf.len() < 4 || buf[0] != 0x05 || buf[1] != 0x01 || buf[2] != 0x00 {
        return Err("unsupported SOCKS5 request".to_string());
    }
    let (host, addr_len) = match buf[3] {
        0x01 => {
            if buf.len() < 10 {
                return Err("truncated SOCKS5 IPv4 request".to_string());
            }
            (
                std::net::Ipv4Addr::new(buf[4], buf[5], buf[6], buf[7]).to_string(),
                4,
            )
        }
        0x04 => {
            if buf.len() < 22 {
                return Err("truncated SOCKS5 IPv6 request".to_string());
            }
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&buf[4..20]);
            (std::net::Ipv6Addr::from(octets).to_string(), 16)
        }
        0x03 => {
            let len = *buf.get(4).ok_or_else(|| "truncated domain".to_string())? as usize;
            let start = 5;
            let end = start + len;
            if buf.len() < end + 2 || len == 0 {
                return Err("truncated SOCKS5 domain request".to_string());
            }
            let host = String::from_utf8(buf[start..end].to_vec())
                .map_err(|_| "invalid SOCKS5 domain".to_string())?;
            if validate_tunnel_host(&host).is_err() {
                return Err("invalid SOCKS5 target host".to_string());
            }
            (host, len + 1)
        }
        other => return Err(format!("unsupported SOCKS5 ATYP: {other}")),
    };
    let port_off = 4 + addr_len;
    let port = u16::from_be_bytes([buf[port_off], buf[port_off + 1]]);
    Ok((host, port, port_off + 2))
}

async fn socks5_server_read_request(
    stream: &mut tokio::net::TcpStream,
) -> Result<(String, u16), String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut head = [0u8; 2];
    stream
        .read_exact(&mut head)
        .await
        .map_err(|e| e.to_string())?;
    if head[0] != 0x05 {
        return Err("not SOCKS5".into());
    }
    let mut methods = vec![0u8; head[1] as usize];
    stream
        .read_exact(&mut methods)
        .await
        .map_err(|e| e.to_string())?;
    if !methods.contains(&0x00) {
        let _ = stream.write_all(&[0x05, 0xff]).await;
        return Err("no acceptable SOCKS5 auth method".into());
    }
    stream
        .write_all(&[0x05, 0x00])
        .await
        .map_err(|e| e.to_string())?;
    let mut hdr = [0u8; 4];
    stream
        .read_exact(&mut hdr)
        .await
        .map_err(|e| e.to_string())?;
    if hdr[0] != 0x05 || hdr[1] != 0x01 || hdr[2] != 0x00 {
        return Err("unsupported SOCKS5 command".into());
    }
    let atyp = hdr[3];
    let host = match atyp {
        0x01 => {
            let mut b = [0u8; 4];
            stream.read_exact(&mut b).await.map_err(|e| e.to_string())?;
            std::net::Ipv4Addr::new(b[0], b[1], b[2], b[3]).to_string()
        }
        0x04 => {
            let mut b = [0u8; 16];
            stream.read_exact(&mut b).await.map_err(|e| e.to_string())?;
            std::net::Ipv6Addr::from(b).to_string()
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream
                .read_exact(&mut len)
                .await
                .map_err(|e| e.to_string())?;
            let mut b = vec![0u8; len[0] as usize];
            stream.read_exact(&mut b).await.map_err(|e| e.to_string())?;
            let host = String::from_utf8(b).map_err(|_| "invalid SOCKS5 domain".to_string())?;
            validate_tunnel_host(&host)?;
            host
        }
        other => return Err(format!("unsupported SOCKS5 ATYP: {other}")),
    };
    let mut port_buf = [0u8; 2];
    stream
        .read_exact(&mut port_buf)
        .await
        .map_err(|e| e.to_string())?;
    Ok((host, u16::from_be_bytes(port_buf)))
}

async fn socks5_server_reply(stream: &mut tokio::net::TcpStream, success: bool) {
    use tokio::io::AsyncWriteExt;
    let rep = if success { 0x00 } else { 0x05 };
    let _ = stream
        .write_all(&[0x05, rep, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await;
}

async fn run_dynamic_socks5_listener(
    bind_host: &str,
    local_port: u16,
    handle: Arc<client::Handle<SshClientHandler>>,
    event_tx: std::sync::mpsc::Sender<TransportEvent>,
    wake_cb: WakeCallback,
) -> Result<(), String> {
    let listener = tokio::net::TcpListener::bind((bind_host, local_port))
        .await
        .map_err(|e| format!("bind {bind_host}:{local_port}: {e}"))?;
    emit(
        &event_tx,
        TransportEvent::Output(
            format!(
                "\x1b[32m[dynamic forward] SOCKS5 listening {bind_host}:{local_port}\x1b[0m\r\n"
            )
            .into_bytes(),
        ),
        &wake_cb,
    );
    loop {
        let (mut local, peer_addr) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                emit(
                    &event_tx,
                    TransportEvent::Notice(format!("dynamic forward accept error: {e}")),
                    &wake_cb,
                );
                continue;
            }
        };
        let handle_clone = handle.clone();
        tokio::spawn(async move {
            let Ok((host, port)) = socks5_server_read_request(&mut local).await else {
                socks5_server_reply(&mut local, false).await;
                return;
            };
            match handle_clone
                .channel_open_direct_tcpip(&host, port as u32, &peer_addr.to_string(), 0u32)
                .await
            {
                Ok(channel) => {
                    socks5_server_reply(&mut local, true).await;
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut local, &mut stream).await;
                }
                Err(_) => socks5_server_reply(&mut local, false).await,
            }
        });
    }
}

struct ShellChannelTask {
    handle: Arc<client::Handle<SshClientHandler>>,
    cols: u32,
    rows: u32,
    cmd_rx: UnboundedReceiver<TransportCommand>,
    event_tx: std::sync::mpsc::Sender<TransportEvent>,
    sftp_rx: UnboundedReceiver<SftpCommand>,
    sftp_event_tx: std::sync::mpsc::Sender<SftpEvent>,
    wake_cb: WakeCallback,
    jump_keepalive: Arc<Vec<client::Handle<SshClientHandler>>>,
    startup_command: Option<String>,
    agent_forwarding: bool,
}

struct ShellZmState {
    enabled: bool,
    download_dir: PathBuf,
    sniff_holdback: Vec<u8>,
    active: Option<ZmLink>,
    awaiting_upload: Option<(Vec<u8>, Instant)>,
}

async fn run_shell_channel(task: ShellChannelTask) {
    let ShellChannelTask {
        handle: handle_arc,
        cols,
        rows,
        cmd_rx,
        event_tx,
        sftp_rx,
        sftp_event_tx,
        wake_cb,
        jump_keepalive: _jump_keepalive,
        startup_command,
        agent_forwarding,
    } = task;
    let mut cmd_rx = cmd_rx;
    let event_tx = &event_tx;
    let sftp_event_tx = &sftp_event_tx;
    let wake_cb = &wake_cb;

    let mut channel = match handle_arc.channel_open_session().await {
        Ok(ch) => ch,
        Err(e) => {
            emit(
                event_tx,
                TransportEvent::Error(format!("open session: {e}")),
                wake_cb,
            );
            return;
        }
    };
    if let Err(e) = channel
        .request_pty(true, "xterm-256color", cols, rows, cols * 8, rows * 19, &[])
        .await
    {
        emit(
            event_tx,
            TransportEvent::Error(format!("request_pty: {e}")),
            wake_cb,
        );
        return;
    }
    if let Err(e) = channel.request_shell(true).await {
        emit(
            event_tx,
            TransportEvent::Error(format!("request_shell: {e}")),
            wake_cb,
        );
        return;
    }
    if agent_forwarding && let Err(e) = channel.agent_forward(true).await {
        emit(
            event_tx,
            TransportEvent::Notice(format!("agent forwarding request failed: {e}")),
            wake_cb,
        );
    }

    emit(event_tx, TransportEvent::Connected, wake_cb);

    if let Some(cmd) = startup_command {
        let cmd = cmd.trim();
        if !cmd.is_empty() {
            let mut bytes = cmd.as_bytes().to_vec();
            bytes.push(b'\r');
            if let Err(e) = channel.data_bytes(bytes).await {
                emit(
                    event_tx,
                    TransportEvent::Notice(format!("startup command: {e}")),
                    wake_cb,
                );
            }
        }
    }

    // SFTP runs on its own subsystem channel and its own tasks on the same russh session;
    // it never touches the terminal channel's `channel.wait()` read loop.
    {
        let sftp_wake = wake_cb.clone();
        let sftp_events = sftp_event_tx.clone();
        let sftp_handle = handle_arc.clone();
        tokio::spawn(async move {
            run_sftp_subsystem(sftp_handle, sftp_rx, sftp_events, sftp_wake).await;
        });
    }

    // ZMODEM sniffer and active session state. The sniffer only inspects shell output bytes
    // in memory (with a tiny cross-chunk suffix holdback); the session itself runs on a separate
    // Tokio task so the SSH channel read loop never blocks on file I/O or peer replies.
    let mut zm = ShellZmState {
        enabled: true,
        download_dir: crate::store::home_dir()
            .map(|h| h.join("Downloads"))
            .unwrap_or_else(|| std::env::temp_dir().join("zzzterm-downloads")),
        sniff_holdback: Vec::new(),
        active: None,
        // Remote `rz` announced ZRINIT, waiting for user to pick an upload file.
        // (held wire bytes since the ZRINIT header, time when hold started)
        awaiting_upload: None,
    };

    enum Step {
        Channel(Option<ChannelMsg>),
        Cmd(Option<TransportCommand>),
        Zm(Option<ZmEngineMsg>),
        Tick,
    }

    'session: loop {
        let zm_recv = async {
            match &mut zm.active {
                Some(link) => link.engine_rx.recv().await,
                None => std::future::pending::<Option<ZmEngineMsg>>().await,
            }
        };
        let step = tokio::select! {
            msg = channel.wait() => Step::Channel(msg),
            cmd = cmd_rx.recv() => Step::Cmd(cmd),
            m = zm_recv => Step::Zm(m),
            _ = tokio::time::sleep(Duration::from_secs(1)) => Step::Tick,
        };

        match step {
            Step::Channel(msg) => match msg {
                Some(ChannelMsg::Data { data }) => {
                    handle_shell_bytes(&data, &mut zm, event_tx, wake_cb);
                }
                Some(ChannelMsg::ExtendedData { data, .. }) => {
                    emit(event_tx, TransportEvent::Output(data.to_vec()), wake_cb);
                }
                Some(ChannelMsg::Eof | ChannelMsg::Close) | None => {
                    emit(
                        event_tx,
                        TransportEvent::Disconnected("remote shell closed".to_string()),
                        wake_cb,
                    );
                    break 'session;
                }
                _ => {}
            },
            Step::Zm(msg) => match msg {
                Some(ZmEngineMsg::WireOut(bytes)) => {
                    if let Err(e) = channel.data_bytes(bytes).await {
                        emit(
                            event_tx,
                            TransportEvent::Error(format!("zmodem write: {e}")),
                            wake_cb,
                        );
                        break 'session;
                    }
                }
                Some(ZmEngineMsg::Event(ev)) => {
                    emit(event_tx, TransportEvent::Zmodem(ev), wake_cb);
                }
                Some(ZmEngineMsg::Finished { leftover }) => {
                    zm.active = None;
                    if !leftover.is_empty() {
                        emit(event_tx, TransportEvent::Output(leftover), wake_cb);
                    }
                }
                None => {
                    zm.active = None;
                }
            },
            Step::Tick => {
                if let Some((_, started)) = &zm.awaiting_upload
                    && started.elapsed() > Duration::from_secs(45)
                {
                    zm.awaiting_upload = None;
                    let _ = channel
                        .data_bytes(b"\x18\x18\x18\x18\x18\x18\x18\x18".to_vec())
                        .await;
                    emit(
                        event_tx,
                        TransportEvent::Zmodem(ZmTransportEvent::Cancelled),
                        wake_cb,
                    );
                }
            }
            Step::Cmd(cmd) => match cmd {
                Some(TransportCommand::Input(bytes)) => {
                    if let Err(e) = channel.data_bytes(bytes).await {
                        emit(
                            event_tx,
                            TransportEvent::Error(format!("send input: {e}")),
                            wake_cb,
                        );
                        break 'session;
                    }
                }
                Some(TransportCommand::Resize { cols, rows }) => {
                    let _ = channel.window_change(cols, rows, cols * 8, rows * 19).await;
                }
                Some(TransportCommand::ZmodemConfig {
                    enabled,
                    download_dir,
                }) => {
                    zm.enabled = enabled;
                    zm.download_dir = download_dir;
                    if !zm.enabled && !zm.sniff_holdback.is_empty() {
                        let out = std::mem::take(&mut zm.sniff_holdback);
                        emit(event_tx, TransportEvent::Output(out), wake_cb);
                    }
                    if !zm.enabled && zm.awaiting_upload.is_some() {
                        zm.awaiting_upload = None;
                        let _ = channel
                            .data_bytes(b"\x18\x18\x18\x18\x18\x18\x18\x18".to_vec())
                            .await;
                        emit(
                            event_tx,
                            TransportEvent::Zmodem(ZmTransportEvent::Cancelled),
                            wake_cb,
                        );
                    }
                }
                Some(TransportCommand::ZmodemSendFile { path }) => {
                    if zm.active.is_some() {
                        continue;
                    }
                    let initial = zm
                        .awaiting_upload
                        .take()
                        .map(|(held, _)| held)
                        .unwrap_or_default();
                    let link = spawn_zmodem_engine(
                        ZmEngineMode::Send(path),
                        ZmInitKind::ZrInit,
                        initial,
                        zm.download_dir.clone(),
                    );
                    zm.active = Some(link);
                }
                Some(TransportCommand::ZmodemCancel) => {
                    if let Some(link) = &zm.active {
                        let _ = link.ctrl_tx.send(ZmCtrl::Cancel);
                    } else if zm.awaiting_upload.take().is_some() {
                        let _ = channel
                            .data_bytes(b"\x18\x18\x18\x18\x18\x18\x18\x18".to_vec())
                            .await;
                        emit(
                            event_tx,
                            TransportEvent::Zmodem(ZmTransportEvent::Cancelled),
                            wake_cb,
                        );
                    }
                }
                Some(TransportCommand::Disconnect) | None => {
                    // Close only this shell channel; the shared SSH connection stays alive
                    // for any other cloned tabs until they finish as well.
                    if let Some(link) = &zm.active {
                        let _ = link.ctrl_tx.send(ZmCtrl::Cancel);
                    }
                    let _ = channel.eof().await;
                    let _ = channel.close().await;
                    break 'session;
                }
            },
        }
    }
}

/// Sniffs ZMODEM init headers on shell output without ever blocking the SSH read loop.
fn handle_shell_bytes(
    data: &[u8],
    zm: &mut ShellZmState,
    event_tx: &std::sync::mpsc::Sender<TransportEvent>,
    wake_cb: &WakeCallback,
) {
    // Active engine: divert raw shell bytes straight to the sans-I/O task's input channel.
    if let Some(link) = zm.active.as_ref() {
        if link.input_tx.send(data.to_vec()).is_err() {
            zm.active = None;
        } else {
            return;
        }
    }
    // Awaiting upload file selection for remote `rz`: accumulate wire frames (bounded).
    if let Some((held, _)) = zm.awaiting_upload.as_mut() {
        const MAX_HELD: usize = 8 * 1024 * 1024;
        if held.len().saturating_add(data.len()) > MAX_HELD {
            // Refuse to silently drop part of the pending frame stream: abort the pending
            // upload session cleanly instead.
            zm.awaiting_upload = None;
            emit(
                event_tx,
                TransportEvent::Zmodem(ZmTransportEvent::Cancelled),
                wake_cb,
            );
        } else {
            held.extend_from_slice(data);
        }
        return;
    }

    if !zm.enabled {
        let mut out = std::mem::take(&mut zm.sniff_holdback);
        out.extend_from_slice(data);
        if !out.is_empty() {
            emit(event_tx, TransportEvent::Output(out), wake_cb);
        }
        return;
    }

    let mut buf = std::mem::take(&mut zm.sniff_holdback);
    buf.extend_from_slice(data);

    if let Some((pos, kind)) = scan_zmodem(&buf) {
        let prefix = buf[..pos].to_vec();
        let rest = buf[pos..].to_vec();
        if !prefix.is_empty() {
            emit(event_tx, TransportEvent::Output(prefix), wake_cb);
        }
        match kind {
            ZmInitKind::ZrqInit => {
                let link =
                    spawn_zmodem_engine(ZmEngineMode::Receive, kind, rest, zm.download_dir.clone());
                zm.active = Some(link);
            }
            ZmInitKind::ZrInit => {
                emit(
                    event_tx,
                    TransportEvent::Zmodem(ZmTransportEvent::Detected { kind }),
                    wake_cb,
                );
                zm.awaiting_upload = Some((rest, Instant::now()));
            }
        }
        return;
    }

    let hb = holdback_len(&buf);
    let emit_len = buf.len() - hb;
    if emit_len > 0 {
        emit(
            event_tx,
            TransportEvent::Output(buf[..emit_len].to_vec()),
            wake_cb,
        );
    }
    zm.sniff_holdback = buf[emit_len..].to_vec();
}

fn emit_sftp(tx: &std::sync::mpsc::Sender<SftpEvent>, ev: SftpEvent, wake_cb: &WakeCallback) {
    let _ = tx.send(ev);
    notify(wake_cb);
}

enum XferEnd {
    Done,
    Cancelled,
    Failed(String),
}

/// Lexically normalizes `..` and `.` components and checks whether `target` stays inside `root`.
fn path_within_root(root: &std::path::Path, target: &std::path::Path) -> bool {
    use std::path::Component;
    let normalize = |p: &std::path::Path| -> PathBuf {
        let mut out = PathBuf::new();
        for comp in p.components() {
            match comp {
                Component::ParentDir => {
                    out.pop();
                }
                Component::CurDir => {}
                other => out.push(other.as_os_str()),
            }
        }
        out
    };
    let root = normalize(root);
    let target = normalize(target);
    target.starts_with(&root)
}

async fn list_dir_entries(sftp: &SftpSession, path: &str) -> Result<Vec<SftpEntry>, String> {
    let rd = sftp
        .read_dir(path.to_string())
        .await
        .map_err(|e| e.to_string())?;
    let mut out: Vec<SftpEntry> = rd
        .filter_map(|e| {
            let name = e.file_name().to_string();
            // A remote server must never be able to inject path separators or `..` into
            // local download paths or remote join operations.
            if !crate::model::valid_sftp_name(&name) {
                return None;
            }
            let meta = e.metadata();
            Some(SftpEntry {
                name,
                is_dir: meta.is_dir() || e.file_type().is_dir(),
                size: meta.size,
                mtime: meta.mtime,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(out)
}

async fn run_sftp_subsystem(
    handle: Arc<client::Handle<SshClientHandler>>,
    mut rx: UnboundedReceiver<SftpCommand>,
    event_tx: std::sync::mpsc::Sender<SftpEvent>,
    wake_cb: WakeCallback,
) {
    type CancelMap = Arc<Mutex<HashMap<u64, watch::Sender<bool>>>>;
    let cancels: CancelMap = Arc::new(Mutex::new(HashMap::new()));

    let sftp_session = tokio::time::timeout(Duration::from_secs(15), async {
        let ch = handle
            .channel_open_session()
            .await
            .map_err(|e| format!("open sftp channel: {e}"))?;
        ch.request_subsystem(true, "sftp")
            .await
            .map_err(|e| format!("request sftp subsystem: {e}"))?;
        let sftp = SftpSession::new(ch.into_stream())
            .await
            .map_err(|e| format!("sftp init: {e}"))?;
        let home = sftp
            .canonicalize(".")
            .await
            .map(|p| p.to_string())
            .unwrap_or_else(|_| "/".to_string());
        Ok::<_, String>((sftp, home))
    })
    .await;

    let (sftp, home) = match sftp_session {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            emit_sftp(
                &event_tx,
                SftpEvent::Failed {
                    context: "connect".into(),
                    id: None,
                    error: e,
                },
                &wake_cb,
            );
            return;
        }
        Err(_) => {
            emit_sftp(
                &event_tx,
                SftpEvent::Failed {
                    context: "connect".into(),
                    id: None,
                    error: "SFTP subsystem initialization timed out".into(),
                },
                &wake_cb,
            );
            return;
        }
    };

    let sftp = Arc::new(sftp);
    emit_sftp(&event_tx, SftpEvent::Ready { home }, &wake_cb);

    while let Some(cmd) = rx.recv().await {
        match cmd {
            SftpCommand::List { path } => {
                let sftp = sftp.clone();
                let tx = event_tx.clone();
                let wake = wake_cb.clone();
                tokio::spawn(async move {
                    match list_dir_entries(&sftp, &path).await {
                        Ok(entries) => emit_sftp(&tx, SftpEvent::List { path, entries }, &wake),
                        Err(e) => emit_sftp(
                            &tx,
                            SftpEvent::Failed {
                                context: "list".into(),
                                id: None,
                                error: format!("{path}: {e}"),
                            },
                            &wake,
                        ),
                    }
                });
            }
            SftpCommand::Upload {
                id,
                local,
                remote,
                overwrite,
            } => {
                let sftp = sftp.clone();
                let tx = event_tx.clone();
                let wake = wake_cb.clone();
                let cancels = cancels.clone();
                let (cancel_tx, cancel_rx) = watch::channel(false);
                if let Ok(mut map) = cancels.lock() {
                    map.insert(id, cancel_tx);
                }
                tokio::spawn(async move {
                    let outcome =
                        upload_file(&sftp, &local, &remote, overwrite, cancel_rx, id, &tx, &wake)
                            .await;
                    if let Ok(mut map) = cancels.lock() {
                        map.remove(&id);
                    }
                    match outcome {
                        XferEnd::Done => emit_sftp(&tx, SftpEvent::Done { id }, &wake),
                        XferEnd::Cancelled => emit_sftp(&tx, SftpEvent::Cancelled { id }, &wake),
                        XferEnd::Failed(e) => emit_sftp(
                            &tx,
                            SftpEvent::Failed {
                                context: "upload".into(),
                                id: Some(id),
                                error: e,
                            },
                            &wake,
                        ),
                    }
                });
            }
            SftpCommand::Download {
                id,
                remote,
                local,
                download_root,
            } => {
                let sftp = sftp.clone();
                let tx = event_tx.clone();
                let wake = wake_cb.clone();
                let cancels = cancels.clone();
                let (cancel_tx, cancel_rx) = watch::channel(false);
                if let Ok(mut map) = cancels.lock() {
                    map.insert(id, cancel_tx);
                }
                tokio::spawn(async move {
                    let outcome = if !path_within_root(&download_root, &local) {
                        XferEnd::Failed(format!(
                            "download path escapes download directory: {}",
                            local.display()
                        ))
                    } else {
                        download_file(&sftp, &remote, &local, cancel_rx, id, &tx, &wake).await
                    };
                    if let Ok(mut map) = cancels.lock() {
                        map.remove(&id);
                    }
                    match outcome {
                        XferEnd::Done => emit_sftp(&tx, SftpEvent::Done { id }, &wake),
                        XferEnd::Cancelled => emit_sftp(&tx, SftpEvent::Cancelled { id }, &wake),
                        XferEnd::Failed(e) => emit_sftp(
                            &tx,
                            SftpEvent::Failed {
                                context: "download".into(),
                                id: Some(id),
                                error: e,
                            },
                            &wake,
                        ),
                    }
                });
            }
            SftpCommand::Cancel { id } => {
                if let Ok(map) = cancels.lock()
                    && let Some(tx) = map.get(&id)
                {
                    let _ = tx.send(true);
                }
            }
            SftpCommand::Mkdir { path } => {
                let sftp = sftp.clone();
                let tx = event_tx.clone();
                let wake = wake_cb.clone();
                tokio::spawn(async move {
                    match sftp.create_dir(path.clone()).await {
                        Ok(()) => emit_sftp(
                            &tx,
                            SftpEvent::OperationOk {
                                context: "mkdir".into(),
                            },
                            &wake,
                        ),
                        Err(e) => emit_sftp(
                            &tx,
                            SftpEvent::Failed {
                                context: "mkdir".into(),
                                id: None,
                                error: format!("{path}: {e}"),
                            },
                            &wake,
                        ),
                    }
                });
            }
            SftpCommand::Rename { from, to } => {
                let sftp = sftp.clone();
                let tx = event_tx.clone();
                let wake = wake_cb.clone();
                tokio::spawn(async move {
                    match sftp.rename(from.clone(), to.clone()).await {
                        Ok(()) => emit_sftp(
                            &tx,
                            SftpEvent::OperationOk {
                                context: "rename".into(),
                            },
                            &wake,
                        ),
                        Err(e) => emit_sftp(
                            &tx,
                            SftpEvent::Failed {
                                context: "rename".into(),
                                id: None,
                                error: format!("{from} -> {to}: {e}"),
                            },
                            &wake,
                        ),
                    }
                });
            }
            SftpCommand::Remove { path, is_dir } => {
                let sftp = sftp.clone();
                let tx = event_tx.clone();
                let wake = wake_cb.clone();
                tokio::spawn(async move {
                    let result = if is_dir {
                        remove_remote_recursive(&sftp, &path).await
                    } else {
                        sftp.remove_file(path.clone())
                            .await
                            .map_err(|e| e.to_string())
                    };
                    match result {
                        Ok(()) => emit_sftp(
                            &tx,
                            SftpEvent::OperationOk {
                                context: "remove".into(),
                            },
                            &wake,
                        ),
                        Err(e) => emit_sftp(
                            &tx,
                            SftpEvent::Failed {
                                context: "remove".into(),
                                id: None,
                                error: format!("{path}: {e}"),
                            },
                            &wake,
                        ),
                    }
                });
            }
            SftpCommand::Chmod { path, mode } => {
                let sftp = sftp.clone();
                let tx = event_tx.clone();
                let wake = wake_cb.clone();
                tokio::spawn(async move {
                    let attrs = russh_sftp::protocol::FileAttributes {
                        permissions: Some(mode),
                        ..Default::default()
                    };
                    match sftp.set_metadata(path.clone(), attrs).await {
                        Ok(()) => emit_sftp(
                            &tx,
                            SftpEvent::OperationOk {
                                context: "chmod".into(),
                            },
                            &wake,
                        ),
                        Err(e) => emit_sftp(
                            &tx,
                            SftpEvent::Failed {
                                context: "chmod".into(),
                                id: None,
                                error: format!("{path}: {e}"),
                            },
                            &wake,
                        ),
                    }
                });
            }
        }
    }
}

fn temp_counter() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Builds a hidden temporary sibling remote path for an upload so the final destination
/// is only replaced after the upload has completed successfully.
fn upload_temp_remote_path(remote: &str) -> String {
    let n = temp_counter();
    let pid = std::process::id();
    match remote.rsplit_once('/') {
        Some((dir, name)) if !name.is_empty() => {
            format!("{dir}/.{name}.zzzterm-upload-{pid}-{n}")
        }
        _ => format!("{remote}.zzzterm-upload-{pid}-{n}"),
    }
}

fn remote_backup_path(remote: &str) -> String {
    format!(
        "{remote}.zzzterm-bak-{}-{}",
        std::process::id(),
        temp_counter()
    )
}

/// Creates a new, unique partial file next to `target` (never truncates `target`).
async fn create_local_partial_file(
    target: &std::path::Path,
) -> Result<(tokio::fs::File, PathBuf), String> {
    let parent = target.parent().filter(|p| !p.as_os_str().is_empty());
    let name = target
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".to_string());
    for _ in 0..64 {
        let part_name = format!(
            ".{name}.zzzterm-part-{}-{}",
            std::process::id(),
            temp_counter()
        );
        let part = match parent {
            Some(dir) => dir.join(part_name),
            None => PathBuf::from(part_name),
        };
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)
            .await
        {
            Ok(file) => return Ok((file, part)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("create {}: {e}", part.display())),
        }
    }
    Err("could not allocate a temporary download file".to_string())
}

/// Moves `part` over `target` preserving `target` if the replacement fails. On Unix the
/// first rename atomically replaces the target; on Windows (where rename fails if the
/// target exists) the existing file is moved to a backup, swapped, and restored on error.
async fn replace_local_file(
    part: &std::path::Path,
    target: &std::path::Path,
) -> Result<(), String> {
    if tokio::fs::rename(part, target).await.is_ok() {
        return Ok(());
    }
    let backup = target.with_file_name(format!(
        ".{}.zzzterm-bak-{}-{}",
        target
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_string()),
        std::process::id(),
        temp_counter()
    ));
    if tokio::fs::rename(target, &backup).await.is_err() {
        return Err(format!("rename into {}", target.display()));
    }
    match tokio::fs::rename(part, target).await {
        Ok(()) => {
            let _ = tokio::fs::remove_file(&backup).await;
            Ok(())
        }
        Err(e) => {
            let _ = tokio::fs::rename(&backup, target).await;
            Err(format!("rename into {}: {e}", target.display()))
        }
    }
}

/// Finalizes an uploaded temporary remote file onto `remote`, preserving any existing
/// remote file until the replacement succeeds.
async fn finalize_remote_upload(
    sftp: &SftpSession,
    temp: &str,
    remote: &str,
) -> Result<(), String> {
    if sftp
        .rename(temp.to_string(), remote.to_string())
        .await
        .is_ok()
    {
        return Ok(());
    }
    // Some servers refuse rename-over-existing; never move a directory out of the way.
    if let Ok(meta) = sftp.metadata(remote.to_string()).await
        && meta.is_dir()
    {
        return Err(format!("destination is a directory: {remote}"));
    }
    let backup = remote_backup_path(remote);
    if sftp
        .rename(remote.to_string(), backup.clone())
        .await
        .is_err()
    {
        return Err(format!("rename {temp} -> {remote} failed"));
    }
    match sftp.rename(temp.to_string(), remote.to_string()).await {
        Ok(()) => {
            let _ = sftp.remove_file(backup).await;
            Ok(())
        }
        Err(e) => {
            let _ = sftp.rename(backup, remote.to_string()).await;
            Err(format!("rename {temp} -> {remote}: {e}"))
        }
    }
}

async fn remove_remote_recursive(sftp: &SftpSession, path: &str) -> Result<(), String> {
    let rd = sftp
        .read_dir(path.to_string())
        .await
        .map_err(|e| format!("read_dir {path}: {e}"))?;
    let mut children = Vec::new();
    for entry in rd {
        let name = entry.file_name().to_string();
        if name == "." || name == ".." {
            continue;
        }
        let is_dir = entry.file_type().is_dir() || entry.metadata().is_dir();
        let child = if path.ends_with('/') {
            format!("{path}{name}")
        } else {
            format!("{path}/{name}")
        };
        children.push((child, is_dir));
    }
    for (child, is_dir) in children {
        if is_dir {
            Box::pin(remove_remote_recursive(sftp, &child)).await?;
        } else {
            sftp.remove_file(child.clone())
                .await
                .map_err(|e| format!("remove {child}: {e}"))?;
        }
    }
    sftp.remove_dir(path.to_string())
        .await
        .map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)]
/// Creates missing parent directories of a remote file path (best effort).
async fn ensure_remote_parents(sftp: &SftpSession, remote: &str) {
    let Some(parent) = remote.rsplit_once('/').map(|(dir, _)| dir) else {
        return;
    };
    if parent.is_empty() || parent == "/" {
        return;
    }
    let mut prefix = String::new();
    for seg in parent.split('/') {
        if seg.is_empty() {
            continue;
        }
        prefix.push('/');
        prefix.push_str(seg);
        let _ = sftp.create_dir(prefix.clone()).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn upload_file(
    sftp: &SftpSession,
    local: &std::path::Path,
    remote: &str,
    overwrite: bool,
    mut cancel_rx: watch::Receiver<bool>,
    id: u64,
    tx: &std::sync::mpsc::Sender<SftpEvent>,
    wake: &WakeCallback,
) -> XferEnd {
    if !overwrite && sftp.try_exists(remote.to_string()).await.unwrap_or(false) {
        return XferEnd::Failed(format!(
            "remote file already exists: {remote} (overwrite not confirmed)"
        ));
    }
    ensure_remote_parents(sftp, remote).await;
    let mut local_file = match tokio::fs::File::open(local).await {
        Ok(f) => f,
        Err(e) => return XferEnd::Failed(format!("open {}: {e}", local.display())),
    };
    let total = local_file.metadata().await.map(|m| m.len()).unwrap_or(0);
    // Upload into a temporary sibling so cancelling/failing never truncates an existing
    // remote file; the destination is only replaced once the full file is written.
    let temp_remote = upload_temp_remote_path(remote);
    let mut remote_file = match sftp.create(temp_remote.clone()).await {
        Ok(f) => f,
        Err(e) => return XferEnd::Failed(format!("remote create {remote}: {e}")),
    };

    let mut buf = vec![0u8; 32 * 1024];
    let mut transferred = 0u64;
    let mut last = Instant::now();
    let mut last_bytes = 0u64;
    let outcome = loop {
        let read = tokio::select! {
            biased;
            _ = cancel_rx.changed() => break XferEnd::Cancelled,
            r = local_file.read(&mut buf) => r,
        };
        let n = match read {
            Ok(0) => break XferEnd::Done,
            Ok(n) => n,
            Err(e) => break XferEnd::Failed(e.to_string()),
        };
        let wrote = tokio::select! {
            biased;
            _ = cancel_rx.changed() => break XferEnd::Cancelled,
            w = remote_file.write_all(&buf[..n]) => w,
        };
        if let Err(e) = wrote {
            break XferEnd::Failed(e.to_string());
        }
        transferred += n as u64;
        if last.elapsed() >= Duration::from_millis(80) || (total > 0 && transferred >= total) {
            let bps = (transferred - last_bytes) as f64 / last.elapsed().as_secs_f64().max(1e-3);
            emit_sftp(
                tx,
                SftpEvent::Progress {
                    id,
                    transferred,
                    total,
                    speed_bps: bps,
                },
                wake,
            );
            last = Instant::now();
            last_bytes = transferred;
        }
    };

    match outcome {
        XferEnd::Done => match remote_file.close().await {
            Ok(()) => match finalize_remote_upload(sftp, &temp_remote, remote).await {
                Ok(()) => XferEnd::Done,
                Err(e) => {
                    let _ = sftp.remove_file(temp_remote).await;
                    XferEnd::Failed(format!("finalize remote {remote}: {e}"))
                }
            },
            Err(e) => {
                let _ = sftp.remove_file(temp_remote).await;
                XferEnd::Failed(format!("close remote file: {e}"))
            }
        },
        XferEnd::Cancelled => {
            drop(remote_file);
            let _ = sftp.remove_file(temp_remote).await;
            XferEnd::Cancelled
        }
        XferEnd::Failed(e) => {
            drop(remote_file);
            let _ = sftp.remove_file(temp_remote).await;
            XferEnd::Failed(e)
        }
    }
}

async fn download_file(
    sftp: &SftpSession,
    remote: &str,
    local: &std::path::Path,
    cancel_rx: watch::Receiver<bool>,
    id: u64,
    tx: &std::sync::mpsc::Sender<SftpEvent>,
    wake: &WakeCallback,
) -> XferEnd {
    if let Some(parent) = local.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = tokio::fs::create_dir_all(parent).await
    {
        return XferEnd::Failed(format!("mkdir {}: {e}", parent.display()));
    }
    let remote_file = match sftp.open(remote.to_string()).await {
        Ok(f) => f,
        Err(e) => return XferEnd::Failed(format!("remote open {remote}: {e}")),
    };
    let total = remote_file
        .metadata()
        .await
        .ok()
        .and_then(|m| m.size)
        .unwrap_or(0);
    download_stream(remote_file, local, total, cancel_rx, id, tx, wake).await
}

/// Copies `remote_file` into a temporary sibling of `local` and atomically replaces `local`
/// only after the transfer finishes; cancel/failure leaves any existing local file intact.
async fn download_stream<R: AsyncRead + Unpin>(
    mut remote_file: R,
    local: &std::path::Path,
    total: u64,
    mut cancel_rx: watch::Receiver<bool>,
    id: u64,
    tx: &std::sync::mpsc::Sender<SftpEvent>,
    wake: &WakeCallback,
) -> XferEnd {
    let (mut local_file, part_path) = match create_local_partial_file(local).await {
        Ok(v) => v,
        Err(e) => return XferEnd::Failed(e),
    };

    let mut buf = vec![0u8; 32 * 1024];
    let mut transferred = 0u64;
    let mut last = Instant::now();
    let mut last_bytes = 0u64;
    let outcome = loop {
        let read = tokio::select! {
            biased;
            _ = cancel_rx.changed() => break XferEnd::Cancelled,
            r = remote_file.read(&mut buf) => r,
        };
        let n = match read {
            Ok(0) => break XferEnd::Done,
            Ok(n) => n,
            Err(e) => break XferEnd::Failed(e.to_string()),
        };
        let wrote = tokio::select! {
            biased;
            _ = cancel_rx.changed() => break XferEnd::Cancelled,
            w = local_file.write_all(&buf[..n]) => w,
        };
        if let Err(e) = wrote {
            break XferEnd::Failed(e.to_string());
        }
        transferred += n as u64;
        if last.elapsed() >= Duration::from_millis(80) || (total > 0 && transferred >= total) {
            let bps = (transferred - last_bytes) as f64 / last.elapsed().as_secs_f64().max(1e-3);
            emit_sftp(
                tx,
                SftpEvent::Progress {
                    id,
                    transferred,
                    total,
                    speed_bps: bps,
                },
                wake,
            );
            last = Instant::now();
            last_bytes = transferred;
        }
    };

    match outcome {
        XferEnd::Done => match local_file.flush().await {
            Ok(()) => {
                drop(local_file);
                if let Err(e) = replace_local_file(&part_path, local).await {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    return XferEnd::Failed(e);
                }
                emit_sftp(
                    tx,
                    SftpEvent::Progress {
                        id,
                        transferred,
                        total: if total > 0 { total } else { transferred },
                        speed_bps: 0.0,
                    },
                    wake,
                );
                XferEnd::Done
            }
            Err(e) => {
                drop(local_file);
                let _ = tokio::fs::remove_file(&part_path).await;
                XferEnd::Failed(e.to_string())
            }
        },
        XferEnd::Cancelled => {
            drop(local_file);
            let _ = tokio::fs::remove_file(&part_path).await;
            XferEnd::Cancelled
        }
        XferEnd::Failed(e) => {
            drop(local_file);
            let _ = tokio::fs::remove_file(&part_path).await;
            XferEnd::Failed(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn interactive_line_no_echo_and_backspace() {
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = std::sync::mpsc::channel();
        let wake: WakeCallback = Arc::new(Mutex::new(None));

        // Mix printable password chars, VT CSI reply (must be ignored), and UTF-8 backspace.
        cmd_tx
            .send(TransportCommand::Input(b"paz".to_vec()))
            .unwrap();
        cmd_tx
            .send(TransportCommand::Input(b"\x1b[?62c".to_vec()))
            .unwrap();
        cmd_tx.send(TransportCommand::Input(vec![0x7f])).unwrap();
        cmd_tx
            .send(TransportCommand::Input("字".as_bytes().to_vec()))
            .unwrap();
        cmd_tx.send(TransportCommand::Input(vec![0x7f])).unwrap(); // delete 字 (3 bytes)
        cmd_tx
            .send(TransportCommand::Input(b"\r".to_vec()))
            .unwrap();

        let line = read_interactive_line(&mut cmd_rx, &ev_tx, &wake, false)
            .await
            .unwrap();
        assert_eq!(line, "pa");
        let echoed: Vec<u8> = ev_rx
            .try_iter()
            .flat_map(|ev| match ev {
                TransportEvent::Output(b) => b,
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(
            echoed, b"\r\n",
            "password prompt must never echo typed characters"
        );
    }

    #[tokio::test]
    async fn interactive_line_echo_mode_and_ctrl_c() {
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = std::sync::mpsc::channel();
        let wake: WakeCallback = Arc::new(Mutex::new(None));

        cmd_tx
            .send(TransportCommand::Input(b"yes\r".to_vec()))
            .unwrap();
        let line = read_interactive_line(&mut cmd_rx, &ev_tx, &wake, true)
            .await
            .unwrap();
        assert_eq!(line, "yes");
        let echoed: Vec<u8> = ev_rx
            .try_iter()
            .flat_map(|ev| match ev {
                TransportEvent::Output(b) => b,
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(echoed, b"yes\r\n");

        let (cmd_tx2, mut cmd_rx2) = tokio::sync::mpsc::unbounded_channel();
        cmd_tx2
            .send(TransportCommand::Input(b"ab\x03".to_vec()))
            .unwrap();
        let err = read_interactive_line(&mut cmd_rx2, &ev_tx, &wake, false)
            .await
            .unwrap_err();
        assert!(err.contains("取消"), "Ctrl+C must cancel prompt: {err}");
    }

    #[test]
    fn proxy_target_host_rejects_crlf_and_whitespace() {
        assert!(validate_tunnel_host("example.com").is_ok());
        assert!(validate_tunnel_host("127.0.0.1").is_ok());
        assert!(validate_tunnel_host("[::1]").is_ok());
        assert!(validate_tunnel_host("example.com\r\nX-Injected: 1").is_err());
        assert!(validate_tunnel_host("example.com HTTP/1.1").is_err());
        assert!(validate_tunnel_host("").is_err());
    }

    #[test]
    fn download_path_must_stay_inside_root() {
        let root = std::path::Path::new("/tmp/downloads");
        assert!(path_within_root(root, &root.join("a.txt")));
        assert!(!path_within_root(root, &root.join("../escape.txt")));
        assert!(!path_within_root(root, std::path::Path::new("/etc/passwd")));
    }

    #[test]
    fn host_port_formatting_brackets_bare_ipv6_and_socks_uses_ip_atyp() {
        assert_eq!(format_host_port("example.com", 22), "example.com:22");
        assert_eq!(format_host_port("127.0.0.1", 2222), "127.0.0.1:2222");
        assert_eq!(format_host_port("::1", 22), "[::1]:22");
        assert_eq!(format_host_port("[::1]", 2222), "[::1]:2222");

        let v4 = socks5_connect_request("127.0.0.1", 2222).unwrap();
        assert_eq!(&v4[..4], &[0x05, 0x01, 0x00, 0x01]);
        assert_eq!(&v4[4..8], &[127, 0, 0, 1]);
        assert_eq!(&v4[8..], &2222u16.to_be_bytes());

        let v6 = socks5_connect_request("[::1]", 22).unwrap();
        assert_eq!(&v6[..4], &[0x05, 0x01, 0x00, 0x04]);
        assert_eq!(v6.len(), 4 + 16 + 2);

        let host = socks5_connect_request("example.com", 22).unwrap();
        assert_eq!(&host[..5], b"\x05\x01\x00\x03\x0b");
        assert_eq!(&host[5..16], b"example.com");
    }

    #[tokio::test]
    async fn interactive_line_caps_unbounded_input() {
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ev_tx, _ev_rx) = std::sync::mpsc::channel();
        let wake: WakeCallback = Arc::new(Mutex::new(None));
        let mut input = vec![b'a'; 10_000];
        input.push(b'\r');
        cmd_tx.send(TransportCommand::Input(input)).unwrap();
        let line = read_interactive_line(&mut cmd_rx, &ev_tx, &wake, false)
            .await
            .unwrap();
        assert_eq!(line.len(), 4096, "interactive input buffer must be capped");
    }

    #[test]
    fn awaiting_upload_overflow_cancels_instead_of_silently_dropping() {
        let mut zm = ShellZmState {
            enabled: true,
            download_dir: PathBuf::from("/tmp"),
            sniff_holdback: Vec::new(),
            active: None,
            awaiting_upload: Some((vec![0u8; 8 * 1024 * 1024], Instant::now())),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let wake: WakeCallback = Arc::new(Mutex::new(None));
        handle_shell_bytes(b"extra", &mut zm, &tx, &wake);
        assert!(zm.awaiting_upload.is_none());
        assert!(matches!(
            rx.try_recv(),
            Ok(TransportEvent::Zmodem(ZmTransportEvent::Cancelled))
        ));
    }

    #[test]
    fn upload_temp_path_is_a_hidden_sibling_of_destination() {
        let temp = upload_temp_remote_path("/home/user/data.bin");
        assert!(temp.starts_with("/home/user/."));
        assert!(temp.contains("data.bin"));
        assert_ne!(temp, "/home/user/data.bin");
        assert!(!temp.contains(".."));
    }

    #[tokio::test]
    async fn download_stream_cancel_preserves_existing_file() {
        let dir = std::env::temp_dir().join(format!(
            "zzzterm-dl-cancel-{}-{}",
            std::process::id(),
            temp_counter()
        ));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let target = dir.join("existing.txt");
        tokio::fs::write(&target, b"old-content").await.unwrap();
        let (mut client, server) = tokio::io::duplex(64);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (ev_tx, _ev_rx) = std::sync::mpsc::channel();
        let wake: WakeCallback = Arc::new(Mutex::new(None));
        let target_task = target.clone();
        let ev_task = ev_tx.clone();
        let wake_task = wake.clone();
        let task = tokio::spawn(async move {
            download_stream(
                server,
                &target_task,
                100,
                cancel_rx,
                9,
                &ev_task,
                &wake_task,
            )
            .await
        });
        tokio::io::AsyncWriteExt::write_all(&mut client, b"partial")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel_tx.send(true).unwrap();
        let outcome = task.await.unwrap();
        assert!(matches!(outcome, XferEnd::Cancelled));
        assert_eq!(tokio::fs::read(&target).await.unwrap(), b"old-content");
        let mut rd = tokio::fs::read_dir(&dir).await.unwrap();
        while let Some(e) = rd.next_entry().await.unwrap() {
            let name = e.file_name().to_string_lossy().into_owned();
            assert!(!name.contains("zzzterm-part"), "stale part file: {name}");
        }
        drop(client);
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn download_stream_success_replaces_existing_file() {
        let dir = std::env::temp_dir().join(format!(
            "zzzterm-dl-done-{}-{}",
            std::process::id(),
            temp_counter()
        ));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let target = dir.join("file.txt");
        tokio::fs::write(&target, b"old").await.unwrap();
        let (mut client, server) = tokio::io::duplex(64);
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let (ev_tx, _ev_rx) = std::sync::mpsc::channel();
        let wake: WakeCallback = Arc::new(Mutex::new(None));
        let target_task = target.clone();
        let ev_task = ev_tx.clone();
        let wake_task = wake.clone();
        let task = tokio::spawn(async move {
            download_stream(server, &target_task, 7, cancel_rx, 10, &ev_task, &wake_task).await
        });
        tokio::io::AsyncWriteExt::write_all(&mut client, b"newdata")
            .await
            .unwrap();
        drop(client);
        assert!(matches!(task.await.unwrap(), XferEnd::Done));
        assert_eq!(tokio::fs::read(&target).await.unwrap(), b"newdata");
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[test]
    fn forward_spec_parser_supports_local_remote_and_dynamic() {
        let legacy = parse_forward_spec("8080:localhost:80").unwrap();
        assert_eq!(legacy.kind, ForwardKind::Local);
        assert_eq!(
            (legacy.bind_host.as_str(), legacy.listen_port),
            ("127.0.0.1", 8080)
        );
        assert_eq!(
            (legacy.target_host.as_str(), legacy.target_port),
            ("localhost", 80)
        );

        let local = parse_forward_spec("L:0.0.0.0:9000:10.0.0.5:443").unwrap();
        assert_eq!(local.kind, ForwardKind::Local);
        assert_eq!(local.bind_host, "0.0.0.0");
        assert_eq!(
            (local.target_host.as_str(), local.target_port),
            ("10.0.0.5", 443)
        );

        let remote = parse_forward_spec("R:2200:127.0.0.1:22").unwrap();
        assert_eq!(remote.kind, ForwardKind::Remote);
        assert_eq!(remote.listen_port, 2200);
        assert_eq!(remote.target_port, 22);
        let remote_bind = parse_forward_spec("R:0.0.0.0:2200:192.168.1.2:3389").unwrap();
        assert_eq!(remote_bind.bind_host, "0.0.0.0");
        assert_eq!(remote_bind.target_host, "192.168.1.2");

        let dynamic = parse_forward_spec("D:1080").unwrap();
        assert_eq!(dynamic.kind, ForwardKind::Dynamic);
        assert_eq!(dynamic.listen_port, 1080);
        assert!(parse_forward_spec("8080:host").is_err());
        assert!(parse_forward_spec("R:0:localhost:22").is_err());
    }

    #[test]
    fn proxy_url_supports_credentials_and_http_auth_header() {
        let cfg = parse_proxy_url("socks5://alice:p%40ss@127.0.0.1:1080").unwrap();
        assert_eq!(cfg.scheme, "socks5");
        assert_eq!(cfg.host_port, "127.0.0.1:1080");
        assert_eq!(cfg.username.as_deref(), Some("alice"));
        assert_eq!(cfg.password.as_deref(), Some("p@ss"));

        let http = parse_proxy_url("http://bob:pw@proxy.example:8080").unwrap();
        assert_eq!(http.scheme, "http");
        assert_eq!(http.username.as_deref(), Some("bob"));
        assert!(parse_proxy_url("ftp://host:21").is_err());
        assert!(parse_proxy_url("http://host 8080").is_err());

        assert_eq!(socks5_greeting(false), vec![0x05, 0x01, 0x00]);
        assert_eq!(socks5_greeting(true), vec![0x05, 0x02, 0x00, 0x02]);
        let auth = socks5_auth_request("u", "pw").unwrap();
        assert_eq!(auth, vec![0x01, 1, b'u', 2, b'p', b'w']);

        let head = http_connect_request("example.com:443", Some("user"), Some("pass"));
        assert!(head.starts_with("CONNECT example.com:443 HTTP/1.1\r\n"));
        assert!(head.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
        let no_auth = http_connect_request("[::1]:22", None, None);
        assert!(!no_auth.contains("Proxy-Authorization"));
    }

    #[test]
    fn socks5_server_request_parser_handles_ipv4_domain_and_ipv6() {
        let (v4, p, used) =
            parse_socks5_connect_request(&[5, 1, 0, 1, 127, 0, 0, 1, 0, 80]).unwrap();
        assert_eq!((v4.as_str(), p, used), ("127.0.0.1", 80, 10));
        let mut req = vec![5, 1, 0, 3, 11];
        req.extend_from_slice(b"example.com");
        req.extend_from_slice(&443u16.to_be_bytes());
        let (h, port, used) = parse_socks5_connect_request(&req).unwrap();
        assert_eq!((h.as_str(), port, used), ("example.com", 443, req.len()));
        let mut v6 = vec![5, 1, 0, 4];
        v6.extend_from_slice(&[0u8; 15]);
        v6.push(1);
        v6.extend_from_slice(&22u16.to_be_bytes());
        let (h6, p6, _) = parse_socks5_connect_request(&v6).unwrap();
        assert_eq!((h6.as_str(), p6), ("::1", 22));
        assert!(parse_socks5_connect_request(&[5, 2, 0, 1]).is_err());
    }
}
