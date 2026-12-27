//! Host, folder and sidebar tree data types.

use crate::known_hosts::HostKeyPolicy;
use crate::transport::{SshAuth, SshTarget};

pub type HostId = u64;
pub type TabId = u64;
pub type PaneId = u64;

/// A node in the sidebar tree: either a folder (expandable) or a host (leaf).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarTreeNode {
    Folder(HostId),
    Host(HostId),
}

/// Drag payload carried between sidebar items during drag-and-drop reordering.
#[derive(Clone, Debug)]
pub enum DragItem {
    Host(HostId),
    Folder(HostId),
}

/// Current drag-over target in the sidebar tree, used for hover feedback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragTarget {
    /// Hovering over a host item (insert before this host).
    Host(HostId),
    /// Hovering over a folder item (drop into this folder).
    Folder(HostId),
    /// Hovering over the empty list area (drop to root level).
    Root,
}

pub const DEFAULT_COLS: u16 = 110;
pub const DEFAULT_LINES: u16 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostStatus {
    Connected,
    Disconnected,
    Connecting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthMethod {
    Password,
    PrivateKey,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JumpHostConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
}

impl JumpHostConfig {
    pub fn to_target(&self) -> SshTarget {
        SshTarget {
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
            auth: SshAuth::Password(self.password.clone()),
            cols: 100,
            rows: 30,
            keepalive_secs: Some(30),
            interactive: true,
            jump: None,
            host_key_policy: HostKeyPolicy::default(),
            proxy: None,
            port_forwards: Vec::new(),
            startup_command: None,
        }
    }
}

/// Parses `[user@]host[:port]` (including `[::1]:2222` and bare IPv6 hosts) into a jump config.
/// Returns `None` for empty or malformed specs (bad port, missing host or username).
pub fn parse_jump_spec(spec: &str, default_user: &str, password: &str) -> Option<JumpHostConfig> {
    let s = spec.trim();
    if s.is_empty() {
        return None;
    }
    let (user, host_port) = match s.rsplit_once('@') {
        Some((u, hp)) if !u.trim().is_empty() => (u.trim(), hp.trim()),
        _ => (default_user.trim(), s),
    };
    if user.is_empty() || host_port.is_empty() {
        return None;
    }

    let (host, port_str): (String, Option<&str>) = if let Some(rest) = host_port.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = rest[..end].to_string();
        let tail = rest[end + 1..].trim();
        let port = if tail.is_empty() {
            None
        } else {
            Some(tail.strip_prefix(':')?)
        };
        (host, port)
    } else if host_port.matches(':').count() == 1 {
        let (h, p) = host_port.split_once(':').unwrap();
        (h.to_string(), Some(p))
    } else {
        (host_port.to_string(), None)
    };

    let port = match port_str {
        Some(p) => p.trim().parse::<u16>().ok().filter(|p| *p != 0)?,
        None => 22,
    };
    if host.trim().is_empty() {
        return None;
    }
    Some(JumpHostConfig {
        host,
        port,
        username: user.to_string(),
        password: password.to_string(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderEntry {
    pub id: HostId,
    pub name: String,
    pub parent_id: Option<HostId>,
    pub expanded: bool,
}

#[derive(Clone, Debug)]
pub struct HostEntry {
    pub id: HostId,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthMethod,
    pub password: String,
    pub key_path: String,
    pub key_passphrase: String,
    pub favorite: bool,
    pub recent: bool,
    pub status: HostStatus,
    pub open_tab: Option<TabId>,
    pub jump: Option<JumpHostConfig>,
    /// Optional proxy: "socks5://host:port" or "http://host:port".
    pub proxy: Option<String>,
    /// Local port forwarding specs: "local_port:remote_host:remote_port".
    pub port_forwards: Vec<String>,
    /// Which folder this host belongs to (None = root level).
    pub folder_id: Option<HostId>,
    /// Send SSH keepalives every 30s while connected.
    pub keepalive: bool,
    /// Accept and remember unknown host keys (false = strict known_hosts).
    pub accept_unknown_host: bool,
    /// Optional command automatically run after the remote shell starts.
    pub startup_command: String,
    /// Unix timestamp (seconds) of the last successful connection attempt; 0 = never.
    pub last_used: u64,
}

impl Default for HostEntry {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            host: String::new(),
            port: 22,
            username: String::new(),
            auth: AuthMethod::Password,
            password: String::new(),
            key_path: String::new(),
            key_passphrase: String::new(),
            favorite: false,
            recent: false,
            status: HostStatus::Disconnected,
            open_tab: None,
            jump: None,
            proxy: None,
            port_forwards: Vec::new(),
            folder_id: None,
            keepalive: true,
            accept_unknown_host: true,
            startup_command: String::new(),
            last_used: 0,
        }
    }
}

impl HostEntry {
    pub fn to_target(&self, cols: u16, rows: u16) -> SshTarget {
        let auth = match self.auth {
            AuthMethod::Password => SshAuth::Password(self.password.clone()),
            AuthMethod::PrivateKey => SshAuth::KeyFile {
                path: self.key_path.clone().into(),
                passphrase: (!self.key_passphrase.is_empty()).then(|| self.key_passphrase.clone()),
            },
            AuthMethod::Agent => SshAuth::Agent,
        };
        SshTarget {
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
            auth,
            cols: cols as u32,
            rows: rows as u32,
            keepalive_secs: self.keepalive.then_some(30),
            interactive: true,
            jump: self.jump.as_ref().map(|j| Box::new(j.to_target())),
            host_key_policy: if self.accept_unknown_host {
                HostKeyPolicy::Accept
            } else {
                HostKeyPolicy::Strict
            },
            proxy: self.proxy.clone(),
            port_forwards: self.port_forwards.clone(),
            startup_command: (!self.startup_command.trim().is_empty())
                .then(|| self.startup_command.trim().to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConnectionStatus {
    Disconnected,
    Connecting,
    Connected,
    Error(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ZmodemState {
    Idle,
    Offering,
    Transferring { name: String, progress: f32 },
    Finishing,
    Error(String),
}

impl ZmodemState {
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Offering | Self::Transferring { .. } | Self::Finishing
        )
    }
}
