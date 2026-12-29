//! Host, folder and sidebar tree data types.

use std::sync::{Arc, Mutex};

use crate::known_hosts::{HostKeyCheckResult, HostKeyPolicy};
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
    /// Authentication method used on the bastion itself (password/key/agent).
    pub auth: AuthMethod,
    pub key_path: String,
    pub key_passphrase: String,
}

impl JumpHostConfig {
    /// Builds a bastion target inheriting the parent's host-key policy, proxy and keepalive
    /// so strict host key checking cannot be bypassed on the jump hop.
    pub fn to_target(
        &self,
        host_key_policy: HostKeyPolicy,
        proxy: Option<&str>,
        keepalive_secs: Option<u64>,
    ) -> SshTarget {
        let auth = match self.auth {
            AuthMethod::Password => SshAuth::Password(self.password.clone()),
            AuthMethod::PrivateKey => SshAuth::KeyFile {
                path: crate::store::expand_tilde(&self.key_path).into(),
                passphrase: (!self.key_passphrase.is_empty()).then(|| self.key_passphrase.clone()),
            },
            AuthMethod::Agent => SshAuth::Agent,
        };
        SshTarget {
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
            auth,
            cols: 100,
            rows: 30,
            keepalive_secs,
            interactive: true,
            jump: None,
            host_key_policy,
            proxy: proxy.map(str::to_string),
            port_forwards: Vec::new(),
            startup_command: None,
            agent_forwarding: false,
            known_hosts_path: None,
            host_key_result: Arc::new(Mutex::new(None)),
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
    if user.is_empty()
        || host_port.is_empty()
        || !user.chars().all(|c| !c.is_control() && !c.is_whitespace())
        || !host_port
            .chars()
            .all(|c| !c.is_control() && !c.is_whitespace())
    {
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
        auth: AuthMethod::Password,
        key_path: String::new(),
        key_passphrase: String::new(),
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
    /// Accept and remember unknown host keys without asking (false = ask/reject according to
    /// `strict_host_key`).
    pub accept_unknown_host: bool,
    /// Reject unknown host keys outright instead of asking for confirmation.
    pub strict_host_key: bool,
    /// Optional command automatically run after the remote shell starts.
    pub startup_command: String,
    /// Unix timestamp (seconds) of the last successful connection attempt; 0 = never.
    pub last_used: u64,
    /// Whether secrets (password/key passphrase/jump password) may be written to
    /// `workspace.conf`. When false, the in-memory copy still keeps them for the current
    /// session but every persistence/export path redacts them.
    pub persist_secrets: bool,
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
            accept_unknown_host: false,
            strict_host_key: false,
            startup_command: String::new(),
            last_used: 0,
            persist_secrets: true,
        }
    }
}

impl HostEntry {
    pub fn to_target(&self, cols: u16, rows: u16) -> SshTarget {
        let auth = match self.auth {
            AuthMethod::Password => SshAuth::Password(self.password.clone()),
            AuthMethod::PrivateKey => SshAuth::KeyFile {
                path: crate::store::expand_tilde(&self.key_path).into(),
                passphrase: (!self.key_passphrase.is_empty()).then(|| self.key_passphrase.clone()),
            },
            AuthMethod::Agent => SshAuth::Agent,
        };
        let host_key_policy = if self.strict_host_key {
            HostKeyPolicy::Strict
        } else if self.accept_unknown_host {
            HostKeyPolicy::Accept
        } else {
            HostKeyPolicy::Ask
        };
        let keepalive_secs = self.keepalive.then_some(30);
        // A startup command is written as a single line to the remote PTY; embedded
        // CR/LF would execute additional unintended commands.
        let startup_command = {
            let cmd: String = self
                .startup_command
                .chars()
                .filter(|c| *c != '\r' && *c != '\n')
                .collect();
            (!cmd.trim().is_empty()).then(|| cmd.trim().to_string())
        };
        SshTarget {
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
            auth,
            cols: cols as u32,
            rows: rows as u32,
            keepalive_secs,
            interactive: true,
            jump: self.jump.as_ref().map(|j| {
                Box::new(j.to_target(host_key_policy, self.proxy.as_deref(), keepalive_secs))
            }),
            host_key_policy,
            proxy: self.proxy.clone(),
            port_forwards: self.port_forwards.clone(),
            startup_command,
            agent_forwarding: false,
            known_hosts_path: None,
            host_key_result: Arc::new(Mutex::new(None::<HostKeyCheckResult>)),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_host_inherits_strict_policy_and_proxy() {
        let host = HostEntry {
            jump: Some(JumpHostConfig {
                host: "bastion.example".into(),
                port: 2222,
                username: "ops".into(),
                password: "pw".into(),
                auth: AuthMethod::Password,
                key_path: String::new(),
                key_passphrase: String::new(),
            }),
            proxy: Some("socks5://127.0.0.1:1080".into()),
            accept_unknown_host: false,
            strict_host_key: true,
            keepalive: false,
            startup_command: "echo a\r\necho b".into(),
            ..HostEntry::default()
        };
        let target = host.to_target(80, 24);
        assert_eq!(target.host_key_policy, HostKeyPolicy::Strict);
        assert_eq!(target.startup_command.as_deref(), Some("echo aecho b"));
        let jump = target.jump.as_deref().unwrap();
        assert_eq!(jump.host_key_policy, HostKeyPolicy::Strict);
        assert_eq!(jump.proxy.as_deref(), Some("socks5://127.0.0.1:1080"));
        assert_eq!(jump.keepalive_secs, None);
    }

    #[test]
    fn jump_host_can_use_independent_key_or_agent_auth() {
        let host = HostEntry {
            jump: Some(JumpHostConfig {
                host: "bastion.example".into(),
                port: 22,
                username: "ops".into(),
                password: "ignored".into(),
                auth: AuthMethod::PrivateKey,
                key_path: "~/.ssh/bastion_key".into(),
                key_passphrase: "pass".into(),
            }),
            ..HostEntry::default()
        };
        let target = host.to_target(80, 24);
        match target.jump.unwrap().auth {
            SshAuth::KeyFile { path, passphrase } => {
                assert!(path.ends_with(".ssh/bastion_key"));
                assert_eq!(passphrase.as_deref(), Some("pass"));
            }
            other => panic!("expected key auth, got {other:?}"),
        }
        let mut jump = HostEntry::default().to_target(80, 24).jump;
        assert!(jump.is_none());
        let agent_host = HostEntry {
            jump: Some(JumpHostConfig {
                host: "bastion.example".into(),
                port: 22,
                username: "ops".into(),
                password: String::new(),
                auth: AuthMethod::Agent,
                key_path: String::new(),
                key_passphrase: String::new(),
            }),
            ..HostEntry::default()
        };
        jump = agent_host.to_target(80, 24).jump;
        assert!(matches!(jump.unwrap().auth, SshAuth::Agent));
    }

    #[test]
    fn jump_spec_rejects_control_characters() {
        assert!(parse_jump_spec("user@host\r\nX: 1", "u", "").is_none());
        assert!(parse_jump_spec("user@[::1]:2222", "u", "").is_some());
    }
}
