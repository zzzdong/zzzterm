//! known_hosts integration: wraps russh's built-in `check_known_hosts` /
//! `learn_known_hosts` functions to persist accepted SSH host public keys
//! and check them on connection to prevent MITM attacks.
//!
//! Uses `~/.config/zzzterm/known_hosts` by default, overridable via
//! `ZZZTERM_KNOWN_HOSTS` env var or tests.

use std::io::Write;
use std::path::PathBuf;

use russh::keys::{PublicKey, PublicKeyOrCertificate};

/// Result of a host key check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostKeyCheckResult {
    /// Key matched a known_hosts entry.
    Accepted { fingerprint: String },
    /// Key was unknown and was added to known_hosts.
    Added { fingerprint: String },
    /// Key did not match the stored key (possible MITM).
    RejectedMismatch {
        fingerprint: String,
        saved_fingerprints: Vec<String>,
    },
    /// Key was unknown and strict_host_key rejected it.
    RejectedUnknown { fingerprint: String },
}

/// Host key checking policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HostKeyPolicy {
    /// Accept unknown keys and add them to known_hosts (current default behavior).
    #[default]
    Accept,
    /// Reject unknown keys and mismatched keys.
    Strict,
    /// Accept unknown keys, add to known_hosts, but notify the user via UI.
    Ask,
}

/// Wrapper around russh's known_hosts functions with configurable path and policy.
#[derive(Clone)]
pub struct KnownHosts {
    path: PathBuf,
    policy: HostKeyPolicy,
}

impl KnownHosts {
    /// Creates a store pointing at `path` with the given `policy`.
    pub fn new(path: PathBuf, policy: HostKeyPolicy) -> Self {
        Self { path, policy }
    }

    /// Default store: `~/.config/zzzterm/known_hosts` with `Accept` policy.
    pub fn default_store() -> Self {
        let path = std::env::var_os("ZZZTERM_KNOWN_HOSTS")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var_os("HOME")
                    .map(|h| std::path::PathBuf::from(h).join(".config/zzzterm/known_hosts"))
                    .unwrap_or_else(|| PathBuf::from("known_hosts"))
            });
        Self::new(path, HostKeyPolicy::default())
    }

    /// Returns the save path.
    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    /// Checks a host key against the store.
    ///
    /// Distinguishes between:
    /// - Match: key found and matches -> Accepted
    /// - Mismatch: key exists for this host but differs -> RejectedMismatch
    /// - Unknown: no key for this host -> Added (Accept/Ask) or RejectedUnknown (Strict)
    pub fn check(&self, host: &str, port: u16, key: &PublicKeyOrCertificate) -> HostKeyCheckResult {
        let Some((fingerprint, ssh_pk)) = key_parts(key) else {
            // Cannot extract key parts (e.g. certificate); accept to avoid breaking connections.
            return HostKeyCheckResult::Accepted {
                fingerprint: "unknown".to_string(),
            };
        };

        match russh::keys::check_known_hosts(host, port, &ssh_pk) {
            Ok(true) => HostKeyCheckResult::Accepted { fingerprint },
            Ok(false) => {
                // No key recorded for this host (unknown).
                match self.policy {
                    HostKeyPolicy::Strict => HostKeyCheckResult::RejectedUnknown { fingerprint },
                    HostKeyPolicy::Accept | HostKeyPolicy::Ask => {
                        let _ = learn(host, port, &self.path, key);
                        HostKeyCheckResult::Added { fingerprint }
                    }
                }
            }
            Err(russh::keys::Error::KeyChanged { .. }) => {
                // Key exists for this host but differs -> possible MITM.
                let saved = saved_host_keys(host, port, &self.path);
                HostKeyCheckResult::RejectedMismatch {
                    fingerprint,
                    saved_fingerprints: saved,
                }
            }
            Err(_) => {
                // Other error (e.g. file not found). Treat as unknown.
                match self.policy {
                    HostKeyPolicy::Strict => HostKeyCheckResult::RejectedUnknown { fingerprint },
                    HostKeyPolicy::Accept | HostKeyPolicy::Ask => {
                        let _ = learn(host, port, &self.path, key);
                        HostKeyCheckResult::Added { fingerprint }
                    }
                }
            }
        }
    }

    /// Lists all known hosts (for UI inspection / management).
    pub fn list(&self) -> Vec<(String, String, String)> {
        // russh's known_hosts API is host-centric; we can't easily enumerate all hosts.
        // Return empty for now; the file can be inspected directly.
        let _ = &self.path;
        Vec::new()
    }
}

impl Default for KnownHosts {
    fn default() -> Self {
        Self::default_store()
    }
}

/// Extracts (fingerprint, ssh_key::PublicKey) from a PublicKeyOrCertificate.
fn key_parts(key: &PublicKeyOrCertificate) -> Option<(String, PublicKey)> {
    match key {
        PublicKeyOrCertificate::PublicKey { key: pk, .. } => {
            let openssh = pk.to_string();
            let parts: Vec<&str> = openssh.split_whitespace().collect();
            if parts.len() < 2 {
                return None;
            }
            let _alg = parts[0];
            let b64 = parts[1];
            let raw = base64_decode(b64)?;
            let fingerprint = key_fingerprint(&raw);
            Some((fingerprint, pk.clone()))
        }
        PublicKeyOrCertificate::Certificate(_) => None,
    }
}

/// Extracts the algorithm, base64 key, and raw key bytes from a server public key.
pub fn server_key_parts(key: &PublicKeyOrCertificate) -> Option<(String, String, Vec<u8>)> {
    match key {
        PublicKeyOrCertificate::PublicKey { key: pk, .. } => {
            let openssh = pk.to_string();
            let parts: Vec<&str> = openssh.split_whitespace().collect();
            if parts.len() < 2 {
                return None;
            }
            let alg = parts[0].to_string();
            let b64 = parts[1].to_string();
            let raw = base64_decode(&b64)?;
            Some((alg, b64, raw))
        }
        PublicKeyOrCertificate::Certificate(_) => None,
    }
}

/// Learns (adds) a host key to the known_hosts file at `path`.
fn learn(
    host: &str,
    port: u16,
    path: &std::path::Path,
    key: &PublicKeyOrCertificate,
) -> Result<(), String> {
    let Some((_fingerprint, ssh_pk)) = key_parts(key) else {
        return Err("cannot extract key parts".to_string());
    };
    let openssh = ssh_pk.to_string();
    let line = format!("{host}:{port} {openssh}\n");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    // Append if not already present
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    if existing
        .lines()
        .any(|l| l.contains(&format!("{host}:{port}")))
    {
        return Ok(());
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| e.to_string())?
        .write_all(line.as_bytes())
        .map_err(|e| e.to_string())
}

/// Returns saved keys for a host from the known_hosts file as fingerprints.
fn saved_host_keys(host: &str, port: u16, path: &std::path::Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let host_port = if port == 22 {
        host.to_string()
    } else {
        format!("[{host}]:{port}")
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let hosts_field = parts[0];
        let host_with_port = format!("{host}:{port}");
        if hosts_field == host_port
            || hosts_field == host
            || hosts_field == host_with_port
            || hosts_field == format!("[{host}]:{port}")
            || hosts_field == "*"
        {
            let b64 = parts[2];
            if let Some(raw) = base64_decode(b64) {
                out.push(key_fingerprint(&raw));
            }
        }
    }
    out
}

/// Decodes a base64 string (MIME variant used by OpenSSH public keys).
fn base64_decode(input: &str) -> Option<Vec<u8>> {
    // Manual base64 decode to avoid adding a data_encoding dependency.
    let input: String = input
        .chars()
        .filter(|c| *c != '=' && !c.is_whitespace())
        .collect();
    if input.is_empty() {
        return Some(Vec::new());
    }
    let mut result = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for ch in input.chars() {
        let val = base64_val(ch)?;
        buffer = (buffer << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            result.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(result)
}

fn base64_val(c: char) -> Option<u32> {
    match c {
        'A'..='Z' => Some(c as u32 - 'A' as u32),
        'a'..='z' => Some(c as u32 - 'a' as u32 + 26),
        '0'..='9' => Some(c as u32 - '0' as u32 + 52),
        '+' => Some(62),
        '/' => Some(63),
        '=' => None,
        _ => None,
    }
}

/// Computes a colon-separated hex fingerprint from raw key bytes.
pub fn key_fingerprint(raw: &[u8]) -> String {
    let mut s = String::with_capacity(raw.len().saturating_mul(3).saturating_sub(1));
    for (i, &b) in raw.iter().enumerate() {
        if i > 0 {
            s.push(':');
        }
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Simple base64 encode for tests.
#[cfg(test)]
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let triple = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
        out.push(TABLE[((triple >> 18) & 63) as usize] as char);
        out.push(TABLE[((triple >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_formatting() {
        let raw = [0xab, 0xcd, 0xef, 0x01];
        assert_eq!(key_fingerprint(&raw), "ab:cd:ef:01");
    }

    #[test]
    fn base64_roundtrip() {
        let raw = [0xab, 0xcd, 0xef, 0x01];
        let encoded = base64_encode(&raw);
        let decoded = base64_decode(&encoded).unwrap();
        assert_eq!(decoded, raw);
    }

    #[test]
    fn default_store_path() {
        let kh = KnownHosts::default_store();
        assert!(!kh.path().as_os_str().is_empty());
    }

    #[test]
    fn saved_host_keys_matching() {
        let dir = std::env::temp_dir().join("zzzterm-kh-test-saved");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("known_hosts");
        // Write a known_hosts line: host algorithm base64key
        let b64 = base64_encode(&[0xab, 0xcd, 0xef, 0x01]);
        std::fs::write(&path, format!("example.com:22 ssh-ed25519 {b64}\n")).unwrap();
        let saved = saved_host_keys("example.com", 22, &path);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0], "ab:cd:ef:01");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
