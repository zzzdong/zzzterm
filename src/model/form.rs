//! New/edit connection form model and validation.

use std::path::Path;
use std::sync::{Arc, Mutex};

use anomaly_rune_ui::ConfirmState;
use rune::TextEdit;

use crate::known_hosts::{HostKeyCheckResult, HostKeyPolicy};
use crate::transport::{SshAuth, SshTarget};

use super::hosts::{AuthMethod, HostEntry, HostId, HostStatus, JumpHostConfig, parse_jump_spec};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FormErrors {
    pub host: Option<String>,
    pub port: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub key_path: Option<String>,
    pub jump: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TestStatus {
    Idle,
    Testing,
    Ok,
    Failed(String),
}

pub struct NewConnectionForm {
    pub name: TextEdit,
    pub host: TextEdit,
    pub port: TextEdit,
    pub username: TextEdit,
    pub auth: AuthMethod,
    pub password: TextEdit,
    pub save_to_keychain: bool,
    pub key_path: TextEdit,
    pub key_passphrase: TextEdit,
    pub advanced_open: bool,
    pub proxy: TextEdit,
    pub jump_spec: TextEdit,
    pub jump_password: TextEdit,
    pub jump_key_path: TextEdit,
    pub jump_key_passphrase: TextEdit,
    pub port_forward: TextEdit,
    pub keepalive: bool,
    pub accept_unknown_host: bool,
    pub strict_host_key: bool,
    pub startup_command: TextEdit,
    /// `Some(id)` when editing an existing saved host; `None` when creating a new one.
    pub editing: Option<HostId>,
    pub test_status: TestStatus,
    pub errors: FormErrors,
    pub confirm_close: ConfirmState,
    pub test_rx: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    baseline: String,
}

impl NewConnectionForm {
    pub fn new() -> Self {
        let mut f = Self {
            name: TextEdit::new(""),
            host: TextEdit::new(""),
            port: TextEdit::new("22"),
            username: TextEdit::new(""),
            auth: AuthMethod::Password,
            password: TextEdit::new(""),
            save_to_keychain: true,
            key_path: TextEdit::new(""),
            key_passphrase: TextEdit::new(""),
            advanced_open: false,
            proxy: TextEdit::new(""),
            jump_spec: TextEdit::new(""),
            jump_password: TextEdit::new(""),
            jump_key_path: TextEdit::new(""),
            jump_key_passphrase: TextEdit::new(""),
            port_forward: TextEdit::new(""),
            keepalive: true,
            accept_unknown_host: false,
            strict_host_key: false,
            startup_command: TextEdit::new(""),
            editing: None,
            test_status: TestStatus::Idle,
            errors: FormErrors::default(),
            confirm_close: ConfirmState::Idle,
            test_rx: None,
            baseline: String::new(),
        };
        f.baseline = f.fingerprint();
        f
    }

    pub fn from_host(h: &HostEntry) -> Self {
        let (jump_spec, jump_password) = match &h.jump {
            Some(j) => {
                let host_part = if j.host.contains(':') && !j.host.starts_with('[') {
                    format!("[{}]", j.host)
                } else {
                    j.host.clone()
                };
                (
                    format!("{}@{}:{}", j.username, host_part, j.port),
                    j.password.clone(),
                )
            }
            None => (String::new(), String::new()),
        };
        let mut f = Self {
            name: TextEdit::new(h.name.clone()),
            host: TextEdit::new(h.host.clone()),
            port: TextEdit::new(h.port.to_string()),
            username: TextEdit::new(h.username.clone()),
            auth: h.auth,
            password: TextEdit::new(h.password.clone()),
            save_to_keychain: h.persist_secrets,
            key_path: TextEdit::new(h.key_path.clone()),
            key_passphrase: TextEdit::new(h.key_passphrase.clone()),
            jump_spec: TextEdit::new(jump_spec),
            jump_password: TextEdit::new(jump_password),
            jump_key_path: TextEdit::new(
                h.jump
                    .as_ref()
                    .map(|j| match j.auth {
                        AuthMethod::PrivateKey => j.key_path.clone(),
                        _ => String::new(),
                    })
                    .unwrap_or_default(),
            ),
            jump_key_passphrase: TextEdit::new(
                h.jump
                    .as_ref()
                    .map(|j| match j.auth {
                        AuthMethod::PrivateKey => j.key_passphrase.clone(),
                        _ => String::new(),
                    })
                    .unwrap_or_default(),
            ),
            proxy: TextEdit::new(h.proxy.clone().unwrap_or_default()),
            port_forward: TextEdit::new(h.port_forwards.join("; ")),
            keepalive: h.keepalive,
            accept_unknown_host: h.accept_unknown_host,
            strict_host_key: h.strict_host_key,
            startup_command: TextEdit::new(h.startup_command.clone()),
            editing: Some(h.id),
            ..Self::new()
        };
        f.baseline = f.fingerprint();
        f
    }

    pub fn fingerprint(&self) -> String {
        [
            self.name.text.as_str(),
            self.host.text.as_str(),
            self.port.text.as_str(),
            self.username.text.as_str(),
            self.password.text.as_str(),
            self.key_path.text.as_str(),
            self.key_passphrase.text.as_str(),
            self.proxy.text.as_str(),
            self.jump_spec.text.as_str(),
            self.jump_password.text.as_str(),
            self.jump_key_path.text.as_str(),
            self.jump_key_passphrase.text.as_str(),
            self.port_forward.text.as_str(),
            self.startup_command.text.as_str(),
        ]
        .join("\u{1f}")
            + &format!(
                "|{:?}|{}|{}|{}|{}|{}",
                self.auth,
                self.save_to_keychain,
                self.keepalive,
                self.accept_unknown_host,
                self.strict_host_key,
                self.advanced_open
            )
    }

    pub fn is_dirty(&self) -> bool {
        self.fingerprint() != self.baseline
    }

    pub fn mark_saved(&mut self) {
        self.baseline = self.fingerprint();
        self.confirm_close.disarm();
    }

    pub fn validate(&mut self) -> bool {
        let host = self.host.text.trim();
        let port_num = self
            .port
            .text
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0);
        let username = self.username.text.trim();
        self.errors.host = host.is_empty().then(|| "主机地址不能为空".to_string());
        self.errors.port = port_num
            .is_none()
            .then(|| "端口须为 1–65535 的整数".to_string());
        self.errors.username = username.is_empty().then(|| "用户名不能为空".to_string());
        // Password may be left empty: interactive login prompts for it inside the terminal.
        self.errors.password = None;
        self.errors.key_path = match self.auth {
            AuthMethod::PrivateKey => {
                let p = crate::store::expand_tilde(&self.key_path.text);
                if p.is_empty() {
                    Some("私钥路径不能为空".to_string())
                } else if !Path::new(&p).is_file() {
                    Some("私钥文件不存在".to_string())
                } else {
                    None
                }
            }
            _ => None,
        };
        self.errors.jump = if self.jump_spec.text.trim().is_empty() {
            None
        } else {
            parse_jump_spec(
                &self.jump_spec.text,
                username,
                self.jump_password.text.as_str(),
            )
            .is_none()
            .then(|| "跳板机格式须为 [user@]host[:port]".to_string())
        };
        self.errors.host.is_none()
            && self.errors.port.is_none()
            && self.errors.username.is_none()
            && self.errors.password.is_none()
            && self.errors.key_path.is_none()
            && self.errors.jump.is_none()
    }

    pub fn to_target(&self, cols: u16, rows: u16) -> Option<SshTarget> {
        let port = self
            .port
            .text
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)?;
        let host = self.host.text.trim();
        let username = self.username.text.trim();
        if host.is_empty() || username.is_empty() {
            return None;
        }
        let auth = match self.auth {
            AuthMethod::Password => SshAuth::Password(self.password.text.clone()),
            AuthMethod::PrivateKey => {
                let path = crate::store::expand_tilde(&self.key_path.text);
                if path.is_empty() || !Path::new(&path).is_file() {
                    return None;
                }
                SshAuth::KeyFile {
                    path: path.into(),
                    passphrase: (!self.key_passphrase.text.is_empty())
                        .then(|| self.key_passphrase.text.clone()),
                }
            }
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
        let proxy = if self.proxy.text.trim().is_empty() {
            None
        } else {
            Some(self.proxy.text.trim().to_string())
        };
        let jump = if self.jump_spec.text.trim().is_empty() {
            None
        } else {
            let mut j = parse_jump_spec(
                &self.jump_spec.text,
                username,
                self.jump_password.text.as_str(),
            )?;
            self.apply_jump_auth(&mut j);
            Some(Box::new(j.to_target(
                host_key_policy,
                proxy.as_deref(),
                keepalive_secs,
            )))
        };
        let startup_command: String = self
            .startup_command
            .text
            .chars()
            .filter(|c| *c != '\r' && *c != '\n')
            .collect();
        Some(SshTarget {
            host: host.to_string(),
            port,
            username: username.to_string(),
            auth,
            cols: cols as u32,
            rows: rows as u32,
            keepalive_secs,
            interactive: true,
            jump,
            host_key_policy,
            proxy,
            port_forwards: if self.port_forward.text.trim().is_empty() {
                Vec::new()
            } else {
                self.port_forward
                    .text
                    .trim()
                    .split(';')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            },
            startup_command: (!startup_command.trim().is_empty())
                .then(|| startup_command.trim().to_string()),
            agent_forwarding: false,
            known_hosts_path: None,
            host_key_result: Arc::new(Mutex::new(None::<HostKeyCheckResult>)),
        })
    }

    /// Applies optional jump-host private-key credentials entered in the advanced panel.
    fn apply_jump_auth(&self, jump: &mut JumpHostConfig) {
        if self.jump_key_path.text.trim().is_empty() {
            return;
        }
        jump.auth = AuthMethod::PrivateKey;
        jump.key_path = self.jump_key_path.text.trim().to_string();
        jump.key_passphrase = self.jump_key_passphrase.text.clone();
    }

    pub fn to_host_entry(&self, id: HostId) -> Option<HostEntry> {
        let port = self
            .port
            .text
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)?;
        let name = {
            let n = self.name.text.trim();
            if n.is_empty() {
                format!("{}@{}", self.username.text.trim(), self.host.text.trim())
            } else {
                n.to_string()
            }
        };
        let mut jump = parse_jump_spec(
            &self.jump_spec.text,
            self.username.text.trim(),
            self.jump_password.text.as_str(),
        );
        if let Some(j) = jump.as_mut() {
            self.apply_jump_auth(j);
        }
        Some(HostEntry {
            id,
            name,
            host: self.host.text.trim().to_string(),
            port,
            username: self.username.text.trim().to_string(),
            auth: self.auth,
            password: self.password.text.clone(),
            key_path: self.key_path.text.clone(),
            key_passphrase: self.key_passphrase.text.clone(),
            favorite: true,
            recent: true,
            status: HostStatus::Disconnected,
            open_tab: None,
            folder_id: None,
            jump,
            proxy: if self.proxy.text.trim().is_empty() {
                None
            } else {
                Some(self.proxy.text.trim().to_string())
            },
            port_forwards: if self.port_forward.text.trim().is_empty() {
                Vec::new()
            } else {
                self.port_forward
                    .text
                    .trim()
                    .split(';')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            },
            keepalive: self.keepalive,
            accept_unknown_host: self.accept_unknown_host,
            strict_host_key: self.strict_host_key,
            startup_command: self.startup_command.text.trim().to_string(),
            last_used: 0,
            persist_secrets: self.save_to_keychain,
        })
    }
}

impl Default for NewConnectionForm {
    fn default() -> Self {
        Self::new()
    }
}
