//! known_hosts integration: wraps russh's built-in `check_known_hosts` /
//! `learn_known_hosts` functions to persist accepted SSH host public keys
//! and check them on connection to prevent MITM attacks.
//!
//! Uses `<config_dir>/known_hosts` by default (`~/.config/zzzterm/known_hosts`
//! on Unix, `%USERPROFILE%/.config/zzzterm/known_hosts` on Windows), overridable
//! via `ZZZTERM_KNOWN_HOSTS` or `ZZZTERM_CONFIG_DIR`.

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
    /// Key is unknown under the Ask policy: the UI must confirm and record it before retrying.
    PendingConfirmation {
        fingerprint: String,
        host: String,
        port: u16,
        algorithm: String,
        base64_key: String,
    },
}

/// One entry in the known_hosts file, for the management UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownHostEntry {
    pub pattern: String,
    pub key_type: String,
    pub base64_key: String,
    pub fingerprint: String,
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

    /// Default store: `ZZZTERM_KNOWN_HOSTS`, otherwise `<config_dir>/known_hosts`,
    /// with `Accept` policy. Uses the same cross-platform directory resolution as
    /// workspace/settings so Windows without `HOME` does not fall back to CWD.
    pub fn default_store() -> Self {
        let path = std::env::var_os("ZZZTERM_KNOWN_HOSTS")
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::store::config_dir().join("known_hosts"));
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
        let host = strip_brackets(host);
        let Some((fingerprint, ssh_pk)) = key_parts(key) else {
            // Certificates cannot be verified against known_hosts entries here; fail closed
            // rather than accepting an unverified host key (MITM protection).
            return HostKeyCheckResult::RejectedUnknown {
                fingerprint: "unsupported-certificate".to_string(),
            };
        };

        match russh::keys::check_known_hosts_path(host, port, &ssh_pk, &self.path) {
            Ok(true) => HostKeyCheckResult::Accepted { fingerprint },
            Ok(false) => {
                // No key recorded for this host (unknown).
                match self.policy {
                    HostKeyPolicy::Strict => HostKeyCheckResult::RejectedUnknown { fingerprint },
                    HostKeyPolicy::Ask => {
                        let (algorithm, base64_key) = server_key_parts(key)
                            .map(|(a, b, _)| (a, b))
                            .unwrap_or_default();
                        HostKeyCheckResult::PendingConfirmation {
                            fingerprint,
                            host: host.to_string(),
                            port,
                            algorithm,
                            base64_key,
                        }
                    }
                    HostKeyPolicy::Accept => {
                        // Never report a key as learned if it could not be persisted.
                        if learn(host, port, &self.path, key).is_err() {
                            return HostKeyCheckResult::RejectedUnknown { fingerprint };
                        }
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
                // Parse/IO error on an existing known_hosts file: failing open here would
                // let a corrupted line bypass the stored key and learn a rogue key.
                HostKeyCheckResult::RejectedUnknown { fingerprint }
            }
        }
    }

    /// Lists all known hosts (for UI inspection / management).
    pub fn list(&self) -> Vec<KnownHostEntry> {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            let parts = if parts.first().is_some_and(|p| p.starts_with('@')) {
                &parts[1..]
            } else {
                &parts[..]
            };
            if parts.len() < 3 {
                continue;
            }
            let pattern = parts[0].to_string();
            let key_type = parts[1].to_string();
            let base64_key = parts[2].to_string();
            let fingerprint = base64_decode(&base64_key)
                .map(|raw| key_fingerprint(&raw))
                .unwrap_or_default();
            out.push(KnownHostEntry {
                pattern,
                key_type,
                base64_key,
                fingerprint,
            });
        }
        out
    }

    /// Removes one known_hosts entry (exact pattern + key type + base64 key).
    pub fn remove(&self, pattern: &str, key_type: &str, base64_key: &str) -> Result<bool, String> {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return Ok(false);
        };
        let mut kept = String::new();
        let mut removed = false;
        for line in text.lines() {
            let trimmed = line.trim();
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            let p = if parts.first().is_some_and(|p| p.starts_with('@')) {
                &parts[1..]
            } else {
                &parts[..]
            };
            if p.len() >= 3 && p[0] == pattern && p[1] == key_type && p[2] == base64_key {
                removed = true;
                continue;
            }
            kept.push_str(line);
            kept.push('\n');
        }
        if removed {
            crate::store::write_private_file(&self.path, kept.as_bytes(), false)
                .map_err(|e| format!("write {}: {e}", self.path.display()))?;
        }
        Ok(removed)
    }
}

/// Records an unknown host key after explicit user confirmation (Ask policy).
pub fn record_confirmed_key(
    path: &std::path::Path,
    host: &str,
    port: u16,
    algorithm: &str,
    base64_key: &str,
) -> Result<(), String> {
    if algorithm.is_empty() || base64_key.is_empty() {
        return Err("missing host key material".to_string());
    }
    let pattern = host_pattern(host, port);
    let line = format!("{pattern} {algorithm} {base64_key}\n");
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == line.trim()) {
        return Ok(());
    }
    crate::store::write_private_file(path, line.as_bytes(), true)
        .map_err(|e| format!("write {}: {e}", path.display()))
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

fn strip_brackets(host: &str) -> &str {
    let host = host.trim();
    host.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host)
}

/// OpenSSH known_hosts host pattern for `host:port`: bare host on port 22,
/// `[host]:port` otherwise. russh's `check_known_hosts_path` matches this exact form.
fn host_pattern(host: &str, port: u16) -> String {
    let host = strip_brackets(host);
    if port == 22 {
        host.to_string()
    } else {
        format!("[{host}]:{port}")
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
    // Standard OpenSSH known_hosts line: `<pattern> <algorithm> <base64-wire-key> [comment]`.
    let openssh = ssh_pk.to_string();
    let pattern = host_pattern(host, port);
    let line = format!("{pattern} {openssh}\n");
    // Append only when this exact host pattern + key is not already recorded.
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == line.trim()) {
        return Ok(());
    }
    crate::store::write_private_file(path, line.as_bytes(), true)
        .map_err(|e| format!("write {}: {e}", path.display()))
}

/// Returns saved keys for a host from the known_hosts file as fingerprints.
fn saved_host_keys(host: &str, port: u16, path: &std::path::Path) -> Vec<String> {
    let host = strip_brackets(host);
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let host_port = host_pattern(host, port);
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts: Vec<&str> = line.split_whitespace().collect();
        // Skip @cert-authority / @revoked markers before the hosts field.
        if parts.first().is_some_and(|p| p.starts_with('@')) {
            parts.remove(0);
        }
        if parts.len() < 2 {
            continue;
        }
        // Match any comma-separated pattern.
        let hosts_field = parts[0];
        let host_with_port = format!("{host}:{port}");
        let bracketed = format!("[{host}]:{port}");
        let matches = hosts_field.split(',').any(|pattern| {
            if pattern.starts_with('|') {
                // Hashed hostnames cannot be matched without HMAC-SHA1.
                return false;
            }
            pattern == host_port
                || pattern == host
                || pattern == host_with_port
                || pattern == bracketed
                || pattern == "*"
                || (pattern.starts_with("*.") && host.ends_with(&pattern[1..]))
        });
        if matches {
            // Standard format is `<pattern> <algorithm> <base64>`; also tolerate
            // two-field `<pattern> <base64>` lines for mismatch reporting.
            let b64 = if parts.len() >= 3 { parts[2] } else { parts[1] };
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

    #[test]
    fn learn_and_check_use_configured_store_for_any_port() {
        use russh::keys::{PrivateKey, PublicKey, PublicKeyOrCertificate};

        const KEY1: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\n\
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW\n\
QyNTUxOQAAACAAeXU8dv8WQzvcbd3VceB0c1/KjXtRC6M7f2TIxQwm/gAAAJBmUfhGZlH4\n\
RgAAAAtzc2gtZWQyNTUxOQAAACAAeXU8dv8WQzvcbd3VceB0c1/KjXtRC6M7f2TIxQwm/g\n\
AAAEAl/d4m5TzFyxih+WRevaqj2UG4v2a2XVNrgd8yy3sbZgB5dTx2/xZDO9xt3dVx4HRz\n\
X8qNe1ELozt/ZMjFDCb+AAAACE1vQE1vLVBDAQIDBAU=\n\
-----END OPENSSH PRIVATE KEY-----\n";
        const KEY2: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\n\
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW\n\
QyNTUxOQAAACDMvWltCG86DE20IAhnpcEV5fXzdchWIyzgQKtRwSW0bAAAAJD9I2cf/SNn\n\
HwAAAAtzc2gtZWQyNTUxOQAAACDMvWltCG86DE20IAhnpcEV5fXzdchWIyzgQKtRwSW0bA\n\
AAAEAKmKt0H57jc/TAWmDqxe8skk7UhgbU9+qNv8cBD5bws8y9aW0IbzoMTbQgCGelwRXl\n\
9fN1yFYjLOBAq1HBJbRsAAAACE1vQE1vLVBDAQIDBAU=\n\
-----END OPENSSH PRIVATE KEY-----\n";

        let dir = std::env::temp_dir().join(format!("zzzterm-kh-learn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("known_hosts");

        // Real SSH server keys carry no comment; `PartialEq` on ssh_key::PublicKey
        // includes the comment, so strip the private key's comment to emulate them.
        let pk1 = {
            let pk = PrivateKey::from_openssh(KEY1).unwrap().public_key().clone();
            PublicKey::new(pk.key_data().clone(), "")
        };
        let pk2 = {
            let pk = PrivateKey::from_openssh(KEY2).unwrap().public_key().clone();
            PublicKey::new(pk.key_data().clone(), "")
        };
        let fp1 = key_fingerprint(&pk1.to_bytes().unwrap());
        let key1 = PublicKeyOrCertificate::from(pk1.clone());
        let key2 = PublicKeyOrCertificate::from(pk2);

        // Non-22 port must be stored in OpenSSH's [host]:port form so russh can match it.
        learn("example.com", 2222, &path, &key1).unwrap();
        learn("example.com", 2222, &path, &key1).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let fields: Vec<&str> = text.split_whitespace().collect();
        assert!(
            fields.len() >= 3,
            "expected `<pattern> <algorithm> <base64>` line"
        );
        assert_eq!(fields[0], "[example.com]:2222");
        assert_eq!(fields[1], "ssh-ed25519");
        assert_eq!(text.lines().count(), 1, "duplicate learn must not append");
        assert!(russh::keys::check_known_hosts_path("example.com", 2222, &pk1, &path).unwrap());

        let strict = KnownHosts::new(path.clone(), HostKeyPolicy::Strict);
        assert_eq!(
            strict.check("example.com", 2222, &key1),
            HostKeyCheckResult::Accepted {
                fingerprint: fp1.clone()
            }
        );
        assert!(matches!(
            strict.check("example.com", 2222, &key2),
            HostKeyCheckResult::RejectedMismatch { .. }
        ));
        assert!(matches!(
            strict.check("other.example", 2222, &key1),
            HostKeyCheckResult::RejectedUnknown { .. }
        ));

        // Port 22 uses the bare hostname pattern.
        learn("example.com", 22, &path, &key1).unwrap();
        assert_eq!(
            strict.check("example.com", 22, &key1),
            HostKeyCheckResult::Accepted { fingerprint: fp1 }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupted_known_hosts_fails_closed_instead_of_learning() {
        use russh::keys::{PrivateKey, PublicKey, PublicKeyOrCertificate};

        const KEY1: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\n\
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW\n\
QyNTUxOQAAACAAeXU8dv8WQzvcbd3VceB0c1/KjXtRC6M7f2TIxQwm/gAAAJBmUfhGZlH4\n\
RgAAAAtzc2gtZWQyNTUxOQAAACAAeXU8dv8WQzvcbd3VceB0c1/KjXtRC6M7f2TIxQwm/g\n\
AAAEAl/d4m5TzFyxih+WRevaqj2UG4v2a2XVNrgd8yy3sbZgB5dTx2/xZDO9xt3dVx4HRz\n\
X8qNe1ELozt/ZMjFDCb+AAAACE1vQE1vLVBDAQIDBAU=\n\
-----END OPENSSH PRIVATE KEY-----\n";
        let dir = std::env::temp_dir().join(format!("zzzterm-kh-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("known_hosts");
        std::fs::write(&path, "example.com ssh-ed25519 !!!not-valid-base64!!!\n").unwrap();
        let pk = PrivateKey::from_openssh(KEY1).unwrap().public_key().clone();
        let pk = PublicKey::new(pk.key_data().clone(), "");
        let key = PublicKeyOrCertificate::from(pk);
        let accept = KnownHosts::new(path.clone(), HostKeyPolicy::Accept);
        assert!(matches!(
            accept.check("example.com", 22, &key),
            HostKeyCheckResult::RejectedUnknown { .. }
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ipv6_hosts_use_bracketed_non_default_port_patterns() {
        assert_eq!(host_pattern("::1", 22), "::1");
        assert_eq!(host_pattern("::1", 2222), "[::1]:2222");
        assert_eq!(host_pattern("[::1]", 2222), "[::1]:2222");
        assert_eq!(host_pattern("[::1]", 22), "::1");
        assert_eq!(strip_brackets("[::1]"), "::1");
        assert_eq!(strip_brackets("::1"), "::1");
    }

    #[test]
    fn ask_policy_returns_pending_confirmation_then_record_and_list_remove() {
        use russh::keys::{PrivateKey, PublicKey, PublicKeyOrCertificate};

        const KEY1: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\n\
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW\n\
QyNTUxOQAAACAAeXU8dv8WQzvcbd3VceB0c1/KjXtRC6M7f2TIxQwm/gAAAJBmUfhGZlH4\n\
RgAAAAtzc2gtZWQyNTUxOQAAACAAeXU8dv8WQzvcbd3VceB0c1/KjXtRC6M7f2TIxQwm/g\n\
AAAEAl/d4m5TzFyxih+WRevaqj2UG4v2a2XVNrgd8yy3sbZgB5dTx2/xZDO9xt3dVx4HRz\n\
X8qNe1ELozt/ZMjFDCb+AAAACE1vQE1vLVBDAQIDBAU=\n\
-----END OPENSSH PRIVATE KEY-----\n";
        let dir = std::env::temp_dir().join(format!("zzzterm-kh-ask-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("known_hosts");
        let pk = PrivateKey::from_openssh(KEY1).unwrap().public_key().clone();
        let pk = PublicKey::new(pk.key_data().clone(), "");
        let openssh = pk.to_string();
        let parts: Vec<&str> = openssh.split_whitespace().collect();
        let (alg, b64) = (parts[0].to_string(), parts[1].to_string());
        let key = PublicKeyOrCertificate::from(pk);

        let ask = KnownHosts::new(path.clone(), HostKeyPolicy::Ask);
        let result = ask.check("ask.example", 2222, &key);
        let HostKeyCheckResult::PendingConfirmation {
            fingerprint,
            host,
            port,
            algorithm,
            base64_key,
        } = result
        else {
            panic!("expected PendingConfirmation, got other result");
        };
        assert_eq!(host, "ask.example");
        assert_eq!(port, 2222);
        assert_eq!(algorithm, alg);
        assert_eq!(base64_key, b64);
        assert!(!fingerprint.is_empty());
        assert!(
            !path.exists(),
            "Ask policy must not record the key before confirmation"
        );

        record_confirmed_key(&path, &host, port, &algorithm, &base64_key).unwrap();
        assert!(matches!(
            ask.check("ask.example", 2222, &key),
            HostKeyCheckResult::Accepted { .. }
        ));
        let entries = ask.list();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].pattern, "[ask.example]:2222");
        assert_eq!(entries[0].key_type, "ssh-ed25519");
        assert!(
            ask.remove(
                &entries[0].pattern,
                &entries[0].key_type,
                &entries[0].base64_key
            )
            .unwrap()
        );
        assert!(ask.list().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_host_keys_matches_comma_and_wildcard_patterns() {
        let dir = std::env::temp_dir().join(format!("zzzterm-kh-patterns-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("known_hosts");
        let b64 = base64_encode(&[0xab, 0xcd, 0xef, 0x01]);
        std::fs::write(
            &path,
            format!(
                "@cert-authority other.invalid,*.example.com ssh-ed25519 {b64}\n\
                 @revoked other.invalid ssh-ed25519 {b64}\n"
            ),
        )
        .unwrap();
        let saved = saved_host_keys("host.example.com", 22, &path);
        assert_eq!(saved, vec!["ab:cd:ef:01"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
