//! Minimal OpenSSH client config (`~/.ssh/config`) parser for importing hosts.
//!
//! Supported directives per `Host` block: `HostName`, `User`, `Port`, `IdentityFile`,
//! `ProxyJump`. Wildcard/negated `Host` patterns are ignored (they are defaults rather
//! than concrete hosts). `Include`, `Match` and unknown directives are skipped.

use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshConfigHost {
    pub alias: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
}

pub fn default_config_path() -> Option<PathBuf> {
    crate::store::home_dir().map(|h| h.join(".ssh").join("config"))
}

/// Expands `~` and `%d` in a user-configured SSH config path.
pub fn expand_config_path(path: &str) -> PathBuf {
    PathBuf::from(expand_home(path.trim()))
}

fn current_user() -> String {
    for key in ["USER", "USERNAME"] {
        if let Ok(v) = std::env::var(key)
            && !v.trim().is_empty()
        {
            return v.trim().to_string();
        }
    }
    "root".to_string()
}

fn expand_home(path: &str) -> String {
    let trimmed = path.trim().trim_matches('"');
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Some(home) = crate::store::home_dir()
    {
        return home.join(rest).to_string_lossy().into_owned();
    }
    if let Some(home) = crate::store::home_dir() {
        let home_str = home.to_string_lossy();
        if let Some(rest) = trimmed.strip_prefix("%d/") {
            return format!("{home_str}/{rest}");
        }
    }
    trimmed.to_string()
}

#[derive(Default)]
struct Block {
    aliases: Vec<String>,
    hostname: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    identity_file: Option<String>,
    proxy_jump: Option<String>,
}

impl Block {
    fn finish(self) -> Vec<SshConfigHost> {
        let default_user = current_user();
        let ports = self.port.unwrap_or(22);
        let mut out = Vec::new();
        for alias in self.aliases {
            if alias.starts_with('!') || alias.contains('*') || alias.contains('?') {
                continue;
            }
            out.push(SshConfigHost {
                alias: alias.clone(),
                host: self.hostname.clone().unwrap_or_else(|| alias.clone()),
                port: ports,
                user: self.user.clone().unwrap_or_else(|| default_user.clone()),
                identity_file: self.identity_file.clone(),
                proxy_jump: self.proxy_jump.clone(),
            });
        }
        out
    }
}

/// Parses OpenSSH config text into concrete host entries, preserving order.
pub fn parse_ssh_config(text: &str) -> Vec<SshConfigHost> {
    let mut hosts = Vec::new();
    let mut current: Option<Block> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (raw_key, rest) = match line.find(|c: char| c.is_whitespace() || c == '=') {
            Some(idx) => (&line[..idx], &line[idx..]),
            None => (line, ""),
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let value = rest
            .trim()
            .trim_start_matches('=')
            .trim()
            .trim_matches('"')
            .trim()
            .to_string();
        if value.is_empty() && key != "host" {
            continue;
        }
        match key.as_str() {
            "host" => {
                if let Some(block) = current.take() {
                    hosts.extend(block.finish());
                }
                let wildcard = value
                    .split_whitespace()
                    .any(|a| a.contains('*') || a.contains('?'));
                if wildcard {
                    current = None;
                } else {
                    current = Some(Block {
                        aliases: value.split_whitespace().map(str::to_string).collect(),
                        ..Block::default()
                    });
                }
            }
            "match" => {
                if let Some(block) = current.take() {
                    hosts.extend(block.finish());
                }
                current = None;
            }
            "hostname" => {
                if let Some(b) = current.as_mut() {
                    b.hostname = Some(value);
                }
            }
            "user" => {
                if let Some(b) = current.as_mut() {
                    b.user = Some(value);
                }
            }
            "port" => {
                if let Some(b) = current.as_mut()
                    && let Ok(p) = value.parse::<u16>()
                    && p != 0
                {
                    b.port = Some(p);
                }
            }
            "identityfile" => {
                if let Some(b) = current.as_mut() {
                    b.identity_file = Some(expand_home(&value));
                }
            }
            "proxyjump" => {
                if let Some(b) = current.as_mut() {
                    let first = value.split(',').next().unwrap_or("").trim();
                    if !first.is_empty() && !first.eq_ignore_ascii_case("none") {
                        // `ssh://user@host:port` style ProxyJump URLs are normalized.
                        let cleaned = first.strip_prefix("ssh://").unwrap_or(first);
                        b.proxy_jump = Some(cleaned.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(block) = current.take() {
        hosts.extend(block.finish());
    }
    hosts
}

/// Parses the config at `path`, returning an empty list when the file does not exist.
pub fn parse_ssh_config_file(path: &std::path::Path) -> Result<Vec<SshConfigHost>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(parse_ssh_config(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_host_blocks() {
        let text = r#"
# comment
Host web
    HostName 203.0.113.10
    User deploy
    Port 2222
    IdentityFile ~/.ssh/id_ed25519

Host db
    HostName db.internal
    ProxyJump bastion
"#;
        let hosts = parse_ssh_config(text);
        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].alias, "web");
        assert_eq!(hosts[0].host, "203.0.113.10");
        assert_eq!(hosts[0].user, "deploy");
        assert_eq!(hosts[0].port, 2222);
        assert_eq!(
            hosts[0].identity_file.as_deref(),
            Some(
                crate::store::home_dir()
                    .unwrap()
                    .join(".ssh/id_ed25519")
                    .to_string_lossy()
                    .as_ref()
            )
        );
        assert_eq!(hosts[1].host, "db.internal");
        assert_eq!(hosts[1].port, 22);
        assert_eq!(hosts[1].proxy_jump.as_deref(), Some("bastion"));
    }

    #[test]
    fn ignores_wildcard_blocks_supports_equals_and_quotes() {
        let text = r#"
Host *
    User defaultuser
    IdentityFile ~/.ssh/default

Host quoted
    HostName="example.com"
    User=alice
    Port=2200
    ProxyJump=none

Host !bad good
    HostName=good.example.com
"#;
        let hosts = parse_ssh_config(text);
        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].alias, "quoted");
        assert_eq!(hosts[0].host, "example.com");
        assert_eq!(hosts[0].user, "alice");
        assert_eq!(hosts[0].port, 2200);
        assert_eq!(hosts[0].proxy_jump, None);
        assert_eq!(hosts[1].alias, "good");
        assert_eq!(hosts[1].host, "good.example.com");
        assert!(hosts.iter().all(|h| h.host != "*"));
    }

    #[test]
    fn missing_file_is_empty() {
        let missing = std::env::temp_dir().join("zzzterm-no-such-ssh-config");
        let _ = std::fs::remove_file(&missing);
        assert!(parse_ssh_config_file(&missing).unwrap().is_empty());
    }
}
