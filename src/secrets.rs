//! Encrypted credential vault for host passwords, key passphrases and jump passwords.
//!
//! The workspace file never contains secrets; remembered secrets live in `secrets.conf`
//! in the config directory. On Windows each secret is encrypted with DPAPI (per-user
//! protection); on other platforms the file is written with `0600` permissions as a
//! fallback until a native keychain backend is wired in.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::model::HostEntry;
use crate::store::{escape_field, unescape_field, write_private_file};

const SECRETS_HEADER: &str = "zzzterm-secrets\t1";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostSecrets {
    pub password: String,
    pub key_passphrase: String,
    pub jump_password: String,
    pub jump_key_passphrase: String,
}

impl HostSecrets {
    pub fn is_empty(&self) -> bool {
        self.password.is_empty()
            && self.key_passphrase.is_empty()
            && self.jump_password.is_empty()
            && self.jump_key_passphrase.is_empty()
    }
}

pub struct SecretsVault {
    path: PathBuf,
    entries: BTreeMap<u64, HostSecrets>,
}

impl SecretsVault {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            entries: BTreeMap::new(),
        }
    }

    pub fn default_store() -> Self {
        Self::load_from(crate::store::config_dir().join("secrets.conf"))
    }

    pub fn load_from(path: PathBuf) -> Self {
        let mut vault = Self::new(path);
        let Ok(text) = std::fs::read_to_string(&vault.path) else {
            return vault;
        };
        let mut lines = text.lines();
        if lines.next().map(str::trim) != Some(SECRETS_HEADER) {
            return vault;
        }
        for line in lines {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 4 {
                continue;
            }
            let Ok(id) = parts[1].parse::<u64>() else {
                continue;
            };
            let decrypt = |field: &str| unprotect(&unescape_field(field)).unwrap_or_default();
            vault.entries.insert(
                id,
                HostSecrets {
                    password: decrypt(parts[2]),
                    key_passphrase: decrypt(parts[3]),
                    jump_password: decrypt(parts[4]),
                    jump_key_passphrase: parts.get(5).map(|v| decrypt(v)).unwrap_or_default(),
                },
            );
        }
        vault
    }

    /// Replaces all entries from the given hosts (only hosts with `persist_secrets` enabled
    /// are stored) and persists atomically.
    pub fn save_for_hosts(&mut self, hosts: &[HostEntry]) -> Result<(), String> {
        self.entries.clear();
        for h in hosts {
            if !h.persist_secrets {
                continue;
            }
            let secrets = HostSecrets {
                password: h.password.clone(),
                key_passphrase: h.key_passphrase.clone(),
                jump_password: h
                    .jump
                    .as_ref()
                    .map(|j| j.password.clone())
                    .unwrap_or_default(),
                jump_key_passphrase: h
                    .jump
                    .as_ref()
                    .map(|j| j.key_passphrase.clone())
                    .unwrap_or_default(),
            };
            if !secrets.is_empty() {
                self.entries.insert(h.id, secrets);
            }
        }
        self.save_to(&self.path.clone())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let mut out = String::new();
        out.push_str(SECRETS_HEADER);
        out.push('\n');
        for (id, s) in &self.entries {
            let fields = [
                "secret".to_string(),
                id.to_string(),
                escape_field(&protect(&s.password)),
                escape_field(&protect(&s.key_passphrase)),
                escape_field(&protect(&s.jump_password)),
                escape_field(&protect(&s.jump_key_passphrase)),
            ];
            out.push_str(&fields.join("\t"));
            out.push('\n');
        }
        write_private_file(path, out.as_bytes(), false)
            .map_err(|e| format!("write {}: {e}", path.display()))
    }

    pub fn get(&self, id: u64) -> Option<&HostSecrets> {
        self.entries.get(&id)
    }

    /// Applies decrypted secrets to loaded hosts (never overwrites secrets already present).
    pub fn apply_to_hosts(&self, hosts: &mut [HostEntry]) {
        for h in hosts {
            if !h.persist_secrets {
                continue;
            }
            if let Some(s) = self.entries.get(&h.id) {
                if h.password.is_empty() {
                    h.password = s.password.clone();
                }
                if h.key_passphrase.is_empty() {
                    h.key_passphrase = s.key_passphrase.clone();
                }
                if let Some(jump) = h.jump.as_mut() {
                    if jump.password.is_empty() {
                        jump.password = s.jump_password.clone();
                    }
                    if jump.key_passphrase.is_empty() {
                        jump.key_passphrase = s.jump_key_passphrase.clone();
                    }
                }
            }
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

#[cfg(windows)]
fn protect(plain: &str) -> String {
    if plain.is_empty() {
        return String::new();
    }
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };
    let mut input = plain.as_bytes().to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return String::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let encoded = format!("dpapi:{}", hex_encode(bytes));
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    encoded
}

#[cfg(windows)]
fn unprotect(stored: &str) -> Option<String> {
    if stored.is_empty() {
        return Some(String::new());
    }
    let Some(hex) = stored.strip_prefix("dpapi:") else {
        return Some(stored.to_string());
    };
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };
    let mut input = hex_decode(hex)?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let text = String::from_utf8(bytes.to_vec()).ok();
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    text
}

#[cfg(not(windows))]
fn protect(plain: &str) -> String {
    plain.to_string()
}

#[cfg(not(windows))]
fn unprotect(stored: &str) -> Option<String> {
    Some(stored.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protect_roundtrip_and_windows_encryption() {
        let secret = "super-secret-密码";
        let stored = protect(secret);
        assert_eq!(unprotect(&stored).as_deref(), Some(secret));
        #[cfg(windows)]
        {
            assert!(stored.starts_with("dpapi:"));
            assert!(!stored.contains(secret));
        }
        assert_eq!(unprotect(""), Some(String::new()));
    }

    #[test]
    fn vault_roundtrip_and_host_filtering() {
        let dir = std::env::temp_dir().join(format!(
            "zzzterm-vault-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let path = dir.join("secrets.conf");
        let mut h1 = HostEntry {
            id: 7,
            password: "pw".into(),
            key_passphrase: "kp".into(),
            jump: Some(crate::model::JumpHostConfig {
                host: "j".into(),
                port: 22,
                username: "u".into(),
                password: "jp".into(),
                auth: crate::model::AuthMethod::Password,
                key_path: String::new(),
                key_passphrase: String::new(),
            }),
            persist_secrets: true,
            ..HostEntry::default()
        };
        let h2 = HostEntry {
            id: 8,
            password: "unsaved".into(),
            persist_secrets: false,
            ..HostEntry::default()
        };
        let mut vault = SecretsVault::new(path.clone());
        vault.save_for_hosts(&[h1.clone(), h2.clone()]).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        #[cfg(windows)]
        assert!(!raw.contains("pw") && !raw.contains("jp") && !raw.contains("unsaved"));
        #[cfg(not(windows))]
        assert!(!raw.contains("unsaved"));
        let loaded = SecretsVault::load_from(path);
        assert_eq!(loaded.get(7).unwrap().password, "pw");
        assert_eq!(loaded.get(7).unwrap().key_passphrase, "kp");
        assert_eq!(loaded.get(7).unwrap().jump_password, "jp");
        assert!(loaded.get(8).is_none());
        h1.password.clear();
        let mut hosts = vec![h1, h2];
        hosts[1].password.clear();
        loaded.apply_to_hosts(&mut hosts);
        assert_eq!(hosts[0].password, "pw");
        assert!(hosts[1].password.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
