//! Cross-platform config paths and persistent workspace storage (hosts + folders).
//!
//! The workspace file is a small, deterministic tab-separated format with escaped
//! fields. It intentionally avoids a serialization dependency: the schema is tiny,
//! human-readable, and tolerant of malformed lines (bad records are skipped).

use std::cell::RefCell;
use std::path::PathBuf;

use crate::model::{AuthMethod, FolderEntry, HostEntry, HostStatus, JumpHostConfig};

thread_local! {
    static CONFIG_DIR_OVERRIDE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

const WORKSPACE_HEADER: &str = "zzzterm-workspace\t1";

/// Overrides the config directory for the current thread (used by tests to isolate state).
pub fn set_config_dir_override(dir: Option<PathBuf>) {
    CONFIG_DIR_OVERRIDE.with(|slot| *slot.borrow_mut() = dir);
}

/// Returns the user's home directory, preferring `USERPROFILE` on Windows and `HOME` on Unix.
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let keys = ["USERPROFILE", "HOME"];
    #[cfg(not(windows))]
    let keys = ["HOME", "USERPROFILE"];
    for key in keys {
        if let Some(v) = std::env::var_os(key)
            && !v.is_empty()
        {
            return Some(PathBuf::from(v));
        }
    }
    let drive = std::env::var_os("HOMEDRIVE")?;
    let path = std::env::var_os("HOMEPATH")?;
    let mut joined = PathBuf::from(drive);
    joined.push(path);
    Some(joined)
}

/// Resolves the application config directory.
///
/// Order: per-thread test override → `ZZZTERM_CONFIG_DIR` → `$HOME/.config/zzzterm`
/// (or `%USERPROFILE%/.config/zzzterm`) → `%APPDATA%/zzzterm` → `.zzzterm`.
pub fn config_dir() -> PathBuf {
    if let Some(dir) = CONFIG_DIR_OVERRIDE.with(|slot| slot.borrow().clone()) {
        return dir;
    }
    if let Some(dir) = std::env::var_os("ZZZTERM_CONFIG_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    if let Some(home) = home_dir() {
        return home.join(".config").join("zzzterm");
    }
    if let Some(appdata) = std::env::var_os("APPDATA")
        && !appdata.is_empty()
    {
        return PathBuf::from(appdata).join("zzzterm");
    }
    PathBuf::from(".zzzterm")
}

pub fn workspace_path() -> PathBuf {
    config_dir().join("workspace.conf")
}

pub fn settings_path() -> PathBuf {
    config_dir().join("settings.conf")
}

pub fn session_path() -> PathBuf {
    config_dir().join("session.conf")
}

/// Default SFTP/ZMODEM download directory (`~/Downloads`, temp fallback).
pub fn default_download_dir() -> PathBuf {
    home_dir()
        .map(|h| h.join("Downloads"))
        .unwrap_or_else(|| std::env::temp_dir().join("zzzterm-downloads"))
}

/// Expands a leading `~` against `home`; pure helper used by [`expand_tilde`] and tests.
pub(crate) fn expand_home_path(path: &str, home: Option<&std::path::Path>) -> String {
    let trimmed = path.trim();
    let Some(home) = home else {
        return trimmed.to_string();
    };
    if trimmed == "~" {
        return home.to_string_lossy().into_owned();
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return home.join(rest).to_string_lossy().into_owned();
    }
    trimmed.to_string()
}

/// Expands a leading `~` in a user-entered path.
pub fn expand_tilde(path: &str) -> String {
    expand_home_path(path, home_dir().as_deref())
}

/// Creates a directory for private config files with owner-only permissions on Unix.
pub(crate) fn ensure_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Writes or appends sensitive config data atomically via a same-directory temp file,
/// enforcing owner-only permissions on Unix and never following a symlink at `path`.
pub(crate) fn write_private_file(
    path: &std::path::Path,
    contents: &[u8],
    append: bool,
) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent"))?;
    ensure_private_dir(dir)?;

    // Refuse to follow a symlink at the destination; rename replaces the link itself.
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("refusing to write through symlink: {}", path.display()),
        ));
    }

    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid filename"))?;
    let tmp = dir.join(format!(
        ".{name}.tmp.{}.{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = (|| -> std::io::Result<()> {
        let mut file = opts.open(&tmp)?;
        if append && let Ok(existing) = std::fs::read(path) {
            file.write_all(&existing)?;
        }
        file.write_all(contents)?;
        file.flush()?;
        drop(file);
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

static TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Serializable snapshot of the user's saved hosts and folders.
#[derive(Clone, Debug, Default)]
pub struct WorkspaceData {
    pub hosts: Vec<HostEntry>,
    pub folders: Vec<FolderEntry>,
    pub next_host_id: u64,
    pub next_folder_id: u64,
}

pub(crate) fn escape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn unescape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn parse_bool(s: &str) -> bool {
    s == "1" || s.eq_ignore_ascii_case("true")
}

fn opt_string(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

fn auth_to_idx(auth: AuthMethod) -> u8 {
    match auth {
        AuthMethod::Password => 0,
        AuthMethod::PrivateKey => 1,
        AuthMethod::Agent => 2,
    }
}

fn auth_from_idx(idx: u8) -> AuthMethod {
    match idx {
        1 => AuthMethod::PrivateKey,
        2 => AuthMethod::Agent,
        _ => AuthMethod::Password,
    }
}

/// Loads the persisted workspace, or `None` when the file is missing/unreadable.
pub fn load_workspace() -> Option<WorkspaceData> {
    let text = std::fs::read_to_string(workspace_path()).ok()?;
    let mut lines = text.lines();
    if lines.next()?.trim() != WORKSPACE_HEADER {
        return None;
    }
    let mut data = WorkspaceData {
        next_host_id: 0,
        next_folder_id: 0,
        ..Default::default()
    };
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        match parts[0] {
            "folder" if parts.len() >= 5 => {
                let Ok(id) = parts[1].parse::<u64>() else {
                    continue;
                };
                let parent_id = parts[2].parse::<u64>().ok();
                let expanded = parse_bool(parts[3]);
                let name = unescape_field(parts[4]);
                if name.is_empty() {
                    continue;
                }
                data.folders.push(FolderEntry {
                    id,
                    name,
                    parent_id,
                    expanded,
                });
            }
            "host" if parts.len() >= 22 => {
                let Some(host) = parse_host_record(&parts) else {
                    continue;
                };
                data.hosts.push(host);
            }
            "next_host" if parts.len() >= 2 => {
                if let Ok(v) = parts[1].parse::<u64>() {
                    data.next_host_id = data.next_host_id.max(v);
                }
            }
            "next_folder" if parts.len() >= 2 => {
                if let Ok(v) = parts[1].parse::<u64>() {
                    data.next_folder_id = data.next_folder_id.max(v);
                }
            }
            // Host `last_used` is appended after the original fields for forward compatibility.
            _ => {}
        }
    }
    // Never hand out an id that collides with a loaded entry, even if the file was edited.
    if let Some(max_host) = data.hosts.iter().map(|h| h.id).max() {
        data.next_host_id = data.next_host_id.max(max_host.saturating_add(1));
    }
    if let Some(max_folder) = data.folders.iter().map(|f| f.id).max() {
        data.next_folder_id = data.next_folder_id.max(max_folder.saturating_add(1));
    }
    if data.next_host_id == 0 {
        data.next_host_id = 100;
    }
    if data.next_folder_id == 0 {
        data.next_folder_id = 1002;
    }
    sanitize_folder_parents(&mut data.folders);
    Some(data)
}

/// Drops invalid parent links (missing parents, self-parents and multi-node cycles)
/// so a hand-edited/corrupted workspace file can never make recursive tree walks loop.
pub(crate) fn sanitize_folder_parents(folders: &mut [FolderEntry]) {
    use std::collections::HashMap;
    let parents: HashMap<u64, Option<u64>> = folders.iter().map(|f| (f.id, f.parent_id)).collect();
    let mut broken = Vec::new();
    for f in folders.iter() {
        if let Some(mut cur) = f.parent_id {
            let mut seen = std::collections::HashSet::new();
            seen.insert(f.id);
            loop {
                if !seen.insert(cur) {
                    broken.push(f.id);
                    break;
                }
                match parents.get(&cur).copied() {
                    Some(Some(next)) => cur = next,
                    Some(None) => break,
                    None => {
                        broken.push(f.id);
                        break;
                    }
                }
            }
        }
    }
    for f in folders.iter_mut() {
        if broken.contains(&f.id) {
            f.parent_id = None;
        }
    }
}

fn parse_host_record(parts: &[&str]) -> Option<HostEntry> {
    let id = parts[1].parse::<u64>().ok()?;
    let folder_id = parts[2].parse::<u64>().ok();
    let name = unescape_field(parts[3]);
    let host = unescape_field(parts[4]);
    let port = parts[5]
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .unwrap_or(22);
    let username = unescape_field(parts[6]);
    let auth = auth_from_idx(parts[7].parse::<u8>().unwrap_or(0));
    let password = unescape_field(parts[8]);
    let key_path = unescape_field(parts[9]);
    let key_passphrase = unescape_field(parts[10]);
    let favorite = parse_bool(parts[11]);
    let recent = parse_bool(parts[12]);
    let jump_host = unescape_field(parts[13]);
    let jump_port = parts[14]
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .unwrap_or(22);
    let jump_username = unescape_field(parts[15]);
    let jump_password = unescape_field(parts[16]);
    let proxy = opt_string(&unescape_field(parts[17]));
    let forwards_raw = unescape_field(parts[18]);
    let port_forwards: Vec<String> = if forwards_raw.is_empty() {
        Vec::new()
    } else {
        forwards_raw
            .split('\n')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };
    let keepalive = parse_bool(parts[19]);
    let accept_unknown_host = parse_bool(parts[20]);
    let startup_command = unescape_field(parts[21]);
    let last_used = parts
        .get(22)
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let persist_secrets = parts.get(23).is_none_or(|v| parse_bool(v));
    let jump_auth = auth_from_idx(
        parts
            .get(24)
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or(0),
    );
    let jump_key_path = parts.get(25).map(|v| unescape_field(v)).unwrap_or_default();
    let jump_key_passphrase = parts.get(26).map(|v| unescape_field(v)).unwrap_or_default();
    let strict_host_key = parts.get(27).is_some_and(|v| parse_bool(v));
    let jump = if jump_host.is_empty() {
        None
    } else {
        Some(JumpHostConfig {
            host: jump_host,
            port: jump_port,
            username: jump_username,
            password: jump_password,
            auth: jump_auth,
            key_path: jump_key_path,
            key_passphrase: jump_key_passphrase,
        })
    };
    Some(HostEntry {
        id,
        name,
        host,
        port,
        username,
        auth,
        password,
        key_path,
        key_passphrase,
        favorite,
        recent,
        status: HostStatus::Disconnected,
        open_tab: None,
        jump,
        proxy,
        port_forwards,
        folder_id,
        keepalive,
        accept_unknown_host,
        strict_host_key,
        startup_command,
        last_used,
        persist_secrets,
    })
}

/// Persists hosts and folders to `workspace.conf`.
pub fn save_workspace(data: &WorkspaceData) -> Result<(), String> {
    let path = workspace_path();
    let mut out = String::new();
    out.push_str(WORKSPACE_HEADER);
    out.push('\n');
    for f in &data.folders {
        out.push_str(&format!(
            "folder\t{}\t{}\t{}\t{}\n",
            f.id,
            f.parent_id.map(|v| v.to_string()).unwrap_or_default(),
            u8::from(f.expanded),
            escape_field(&f.name),
        ));
    }
    for h in &data.hosts {
        let (
            jump_host,
            jump_port,
            jump_user,
            jump_pw,
            jump_auth,
            jump_key_path,
            jump_key_passphrase,
        ) = match &h.jump {
            Some(j) => (
                escape_field(&j.host),
                j.port.to_string(),
                escape_field(&j.username),
                escape_field(&j.password),
                auth_to_idx(j.auth).to_string(),
                escape_field(&j.key_path),
                escape_field(&j.key_passphrase),
            ),
            None => (
                String::new(),
                "22".to_string(),
                String::new(),
                String::new(),
                "0".to_string(),
                String::new(),
                String::new(),
            ),
        };
        let forwards = h
            .port_forwards
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let fields = [
            "host".to_string(),
            h.id.to_string(),
            h.folder_id.map(|v| v.to_string()).unwrap_or_default(),
            escape_field(&h.name),
            escape_field(&h.host),
            h.port.to_string(),
            escape_field(&h.username),
            auth_to_idx(h.auth).to_string(),
            escape_field(&h.password),
            escape_field(&h.key_path),
            escape_field(&h.key_passphrase),
            u8::from(h.favorite).to_string(),
            u8::from(h.recent).to_string(),
            jump_host,
            jump_port,
            jump_user,
            jump_pw,
            escape_field(h.proxy.as_deref().unwrap_or("")),
            escape_field(&forwards),
            u8::from(h.keepalive).to_string(),
            u8::from(h.accept_unknown_host).to_string(),
            escape_field(&h.startup_command),
            h.last_used.to_string(),
            u8::from(h.persist_secrets).to_string(),
            jump_auth,
            jump_key_path,
            jump_key_passphrase,
            u8::from(h.strict_host_key).to_string(),
        ];
        out.push_str(&fields.join("\t"));
        out.push('\n');
    }
    out.push_str(&format!("next_host\t{}\n", data.next_host_id));
    out.push_str(&format!("next_folder\t{}\n", data.next_folder_id));
    write_private_file(&path, out.as_bytes(), false)
        .map_err(|e| format!("write {}: {e}", path.display()))
}

/// Serialized open-tab entry for session restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionTabKind {
    Host,
    Local,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionTab {
    pub kind: SessionTabKind,
    /// Present for `Host` tabs.
    pub host_id: Option<u64>,
    pub title: String,
    pub split: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionData {
    pub tabs: Vec<SessionTab>,
    /// Index into `tabs` of the active tab.
    pub active: Option<usize>,
}

const SESSION_HEADER: &str = "zzzterm-session\t1";

/// Encodes session data into the stable text format (also used for change detection).
pub fn encode_session(data: &SessionData) -> String {
    let mut out = String::new();
    out.push_str(SESSION_HEADER);
    out.push('\n');
    if let Some(idx) = data.active {
        out.push_str(&format!("active\t{idx}\n"));
    }
    for tab in &data.tabs {
        let kind = match tab.kind {
            SessionTabKind::Host => "host",
            SessionTabKind::Local => "local",
        };
        let host = tab.host_id.map(|v| v.to_string()).unwrap_or_default();
        out.push_str(&format!(
            "tab\t{kind}\t{host}\t{}\t{}\n",
            u8::from(tab.split),
            escape_field(&tab.title)
        ));
    }
    out
}

pub fn save_session(data: &SessionData) -> Result<(), String> {
    let path = session_path();
    write_private_file(&path, encode_session(data).as_bytes(), false)
        .map_err(|e| format!("write {}: {e}", path.display()))
}

/// Loads the session file; returns `None` when missing or unreadable/malformed.
pub fn load_session() -> Option<SessionData> {
    let text = std::fs::read_to_string(session_path()).ok()?;
    let mut lines = text.lines();
    if lines.next()?.trim() != SESSION_HEADER {
        return None;
    }
    let mut data = SessionData::default();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        match parts[0] {
            "active" if parts.len() >= 2 => {
                data.active = parts[1].parse::<usize>().ok();
            }
            "tab" if parts.len() >= 5 => {
                let split = parse_bool(parts[3]);
                let title = unescape_field(parts[4]);
                match parts[1] {
                    "host" => {
                        let Some(host_id) = parts[2].parse::<u64>().ok() else {
                            continue;
                        };
                        data.tabs.push(SessionTab {
                            kind: SessionTabKind::Host,
                            host_id: Some(host_id),
                            title,
                            split,
                        });
                    }
                    "local" => data.tabs.push(SessionTab {
                        kind: SessionTabKind::Local,
                        host_id: None,
                        title,
                        split: false,
                    }),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if let Some(idx) = data.active
        && idx >= data.tabs.len()
    {
        data.active = None;
    }
    Some(data)
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn json_str(s: &str) -> String {
    format!("\"{}\"", json_escape(s))
}

fn json_opt_str(s: Option<&str>) -> String {
    match s {
        Some(v) => json_str(v),
        None => "null".to_string(),
    }
}

fn json_bool(b: bool) -> &'static str {
    if b { "true" } else { "false" }
}

/// Writes a JSON export of the workspace (hosts + folders) to the config directory and
/// returns the output path. When `include_secrets` is false, passwords/passphrases are omitted.
pub fn export_workspace_json(
    data: &WorkspaceData,
    include_secrets: bool,
) -> Result<PathBuf, String> {
    let path = config_dir().join("workspace-export.json");
    let mut out = String::from("{\n  \"version\": 1,\n");
    out.push_str(&format!(
        "  \"exported_secrets\": {},\n",
        json_bool(include_secrets)
    ));
    out.push_str("  \"folders\": [\n");
    for (i, f) in data.folders.iter().enumerate() {
        let comma = if i + 1 < data.folders.len() { "," } else { "" };
        out.push_str(&format!(
            "    {{\"id\": {}, \"name\": {}, \"parent_id\": {}, \"expanded\": {}}}{}\n",
            f.id,
            json_str(&f.name),
            f.parent_id
                .map(|v| v.to_string())
                .unwrap_or_else(|| "null".into()),
            json_bool(f.expanded),
            comma
        ));
    }
    out.push_str("  ],\n  \"hosts\": [\n");
    for (i, h) in data.hosts.iter().enumerate() {
        let comma = if i + 1 < data.hosts.len() { "," } else { "" };
        let auth = match h.auth {
            AuthMethod::Password => "password",
            AuthMethod::PrivateKey => "private_key",
            AuthMethod::Agent => "agent",
        };
        let forwards: Vec<String> = h.port_forwards.iter().map(|s| json_str(s)).collect();
        let mut fields: Vec<String> = vec![
            format!("\"id\": {}", h.id),
            format!("\"name\": {}", json_str(&h.name)),
            format!("\"host\": {}", json_str(&h.host)),
            format!("\"port\": {}", h.port),
            format!("\"username\": {}", json_str(&h.username)),
            format!("\"auth\": {}", json_str(auth)),
            format!("\"key_path\": {}", json_str(&h.key_path)),
            format!("\"favorite\": {}", json_bool(h.favorite)),
            format!("\"recent\": {}", json_bool(h.recent)),
            format!(
                "\"folder_id\": {}",
                h.folder_id
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "null".into())
            ),
            format!("\"proxy\": {}", json_opt_str(h.proxy.as_deref())),
            format!("\"port_forwards\": [{}]", forwards.join(", ")),
            format!("\"keepalive\": {}", json_bool(h.keepalive)),
            format!(
                "\"accept_unknown_host\": {}",
                json_bool(h.accept_unknown_host)
            ),
            format!("\"startup_command\": {}", json_str(&h.startup_command)),
            format!("\"last_used\": {}", h.last_used),
        ];
        if include_secrets {
            fields.push(format!("\"password\": {}", json_str(&h.password)));
            fields.push(format!(
                "\"key_passphrase\": {}",
                json_str(&h.key_passphrase)
            ));
        }
        match &h.jump {
            Some(j) => {
                let mut jf = vec![
                    format!("\"host\": {}", json_str(&j.host)),
                    format!("\"port\": {}", j.port),
                    format!("\"username\": {}", json_str(&j.username)),
                ];
                if include_secrets {
                    jf.push(format!("\"password\": {}", json_str(&j.password)));
                }
                fields.push(format!("\"jump\": {{{}}}", jf.join(", ")));
            }
            None => fields.push("\"jump\": null".to_string()),
        }
        out.push_str(&format!("    {{{}}}{}\n", fields.join(", "), comma));
    }
    out.push_str("  ]\n}\n");
    write_private_file(&path, out.as_bytes(), false)
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("zzzterm-store-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn escape_roundtrip() {
        let raw = "a\tb\nc\\d\re";
        assert_eq!(unescape_field(&escape_field(raw)), raw);
        assert!(!escape_field(raw).contains('\n'));
        assert!(!escape_field(raw).contains('\t'));
    }

    #[test]
    fn workspace_roundtrip_preserves_hosts_and_folders() {
        let dir = temp_dir("roundtrip");
        set_config_dir_override(Some(dir.clone()));
        let host = HostEntry {
            id: 7,
            name: "web\tprod".into(),
            host: "10.0.0.1".into(),
            port: 2222,
            username: "deploy".into(),
            auth: AuthMethod::PrivateKey,
            password: "p\\w".into(),
            key_path: "C:\\keys\\id_ed25519".into(),
            key_passphrase: "line1\nline2".into(),
            favorite: true,
            recent: false,
            status: HostStatus::Connected,
            open_tab: Some(3),
            jump: Some(JumpHostConfig {
                host: "bastion".into(),
                port: 2022,
                username: "jump".into(),
                password: "jpw".into(),
                auth: crate::model::AuthMethod::PrivateKey,
                key_path: "/keys/jump".into(),
                key_passphrase: "jpass".into(),
            }),
            proxy: Some("socks5://127.0.0.1:1080".into()),
            port_forwards: vec!["8080:localhost:80".into(), "5432:db:5432".into()],
            folder_id: Some(1000),
            keepalive: false,
            accept_unknown_host: false,
            strict_host_key: true,
            startup_command: "tmux attach || tmux".into(),
            last_used: 1_700_000_000,
            persist_secrets: false,
        };
        let data = WorkspaceData {
            hosts: vec![host],
            folders: vec![FolderEntry {
                id: 1000,
                name: "生产 环境".into(),
                parent_id: None,
                expanded: false,
            }],
            next_host_id: 50,
            next_folder_id: 1001,
        };
        save_workspace(&data).unwrap();
        let loaded = load_workspace().expect("workspace file");
        assert_eq!(loaded.next_host_id, 50);
        assert_eq!(loaded.next_folder_id, 1001);
        assert_eq!(loaded.folders.len(), 1);
        assert_eq!(loaded.folders[0].name, "生产 环境");
        assert!(!loaded.folders[0].expanded);
        assert_eq!(loaded.hosts.len(), 1);
        let h = &loaded.hosts[0];
        assert_eq!(h.id, 7);
        assert_eq!(h.name, "web\tprod");
        assert_eq!(h.port, 2222);
        assert_eq!(h.auth, AuthMethod::PrivateKey);
        assert_eq!(h.password, "p\\w");
        assert_eq!(h.key_path, "C:\\keys\\id_ed25519");
        assert_eq!(h.key_passphrase, "line1\nline2");
        assert_eq!(h.status, HostStatus::Disconnected);
        assert_eq!(h.open_tab, None);
        assert_eq!(h.folder_id, Some(1000));
        assert_eq!(h.jump.as_ref().unwrap().port, 2022);
        assert_eq!(h.jump.as_ref().unwrap().auth, AuthMethod::PrivateKey);
        assert_eq!(h.jump.as_ref().unwrap().key_path, "/keys/jump");
        assert_eq!(h.jump.as_ref().unwrap().key_passphrase, "jpass");
        assert!(h.strict_host_key);
        assert_eq!(h.proxy.as_deref(), Some("socks5://127.0.0.1:1080"));
        assert_eq!(h.port_forwards, vec!["8080:localhost:80", "5432:db:5432"]);
        assert!(!h.keepalive);
        assert!(!h.accept_unknown_host);
        assert_eq!(h.startup_command, "tmux attach || tmux");
        assert_eq!(h.last_used, 1_700_000_000);
        assert!(!h.persist_secrets);
        set_config_dir_override(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expand_home_path_handles_tilde_and_plain_paths() {
        let home = std::path::Path::new("/home/tester");
        assert_eq!(
            expand_home_path("~/.ssh/id_ed25519", Some(home)),
            home.join(".ssh/id_ed25519").to_string_lossy()
        );
        assert_eq!(expand_home_path("~", Some(home)), home.to_string_lossy());
        assert_eq!(expand_home_path(" /abs/key ", Some(home)), "/abs/key");
        assert_eq!(expand_home_path("~/.ssh/key", None), "~/.ssh/key");
    }

    #[test]
    fn load_workspace_breaks_folder_cycles_and_orphans() {
        let dir = temp_dir("folder-cycle");
        set_config_dir_override(Some(dir.clone()));
        std::fs::write(
            workspace_path(),
            "zzzterm-workspace\t1\n\
             folder\t1\t2\t1\ta\n\
             folder\t2\t1\t1\tb\n\
             folder\t3\t3\t1\tself\n\
             folder\t4\t999\t1\torphan\n",
        )
        .unwrap();
        let loaded = load_workspace().unwrap();
        for f in &loaded.folders {
            assert_eq!(f.parent_id, None, "broken parent dropped for {}", f.name);
        }
        // Building the sidebar tree must terminate on the sanitized data.
        let tree = crate::model::AppState::build_sidebar_tree(&loaded.folders, &[], None);
        assert_eq!(tree.len(), 4);
        set_config_dir_override(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_roundtrip_and_validation() {
        let dir = temp_dir("session");
        set_config_dir_override(Some(dir.clone()));
        let data = SessionData {
            tabs: vec![
                SessionTab {
                    kind: SessionTabKind::Host,
                    host_id: Some(7),
                    title: "web\tprod".into(),
                    split: true,
                },
                SessionTab {
                    kind: SessionTabKind::Local,
                    host_id: None,
                    title: "本地终端".into(),
                    split: false,
                },
            ],
            active: Some(1),
        };
        save_session(&data).unwrap();
        assert_eq!(
            encode_session(&data),
            std::fs::read_to_string(session_path()).unwrap()
        );
        let loaded = load_session().unwrap();
        assert_eq!(loaded, data);
        set_config_dir_override(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exported_workspace_json_sanitizes_secrets_by_default() {
        let dir = temp_dir("export");
        set_config_dir_override(Some(dir.clone()));
        let host = HostEntry {
            id: 9,
            name: "db".into(),
            host: "db.internal".into(),
            port: 22,
            username: "dba".into(),
            password: "super-secret-password".into(),
            key_passphrase: "key-secret".into(),
            auth: AuthMethod::Password,
            jump: Some(JumpHostConfig {
                host: "bastion".into(),
                port: 22,
                username: "jump".into(),
                password: "jump-secret".into(),
                auth: crate::model::AuthMethod::Password,
                key_path: String::new(),
                key_passphrase: String::new(),
            }),
            ..HostEntry::default()
        };
        let data = WorkspaceData {
            hosts: vec![host],
            folders: Vec::new(),
            next_host_id: 10,
            next_folder_id: 1002,
        };
        let path = export_workspace_json(&data, false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"host\": \"db.internal\""));
        assert!(text.contains("\"jump\": {"));
        assert!(!text.contains("super-secret-password"));
        assert!(!text.contains("key-secret"));
        assert!(!text.contains("jump-secret"));
        assert!(text.contains("\"exported_secrets\": false"));

        let path2 = export_workspace_json(&data, true).unwrap();
        let text2 = std::fs::read_to_string(&path2).unwrap();
        assert!(text2.contains("super-secret-password"));
        assert!(text2.contains("jump-secret"));
        assert!(text2.contains("\"exported_secrets\": true"));
        set_config_dir_override(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_lines_are_skipped() {
        let dir = temp_dir("malformed");
        set_config_dir_override(Some(dir.clone()));
        std::fs::write(
            workspace_path(),
            "zzzterm-workspace\t1\nbogus\tline\nhost\tonly\tthree\nnext_host\t123\n",
        )
        .unwrap();
        let loaded = load_workspace().unwrap();
        assert!(loaded.hosts.is_empty());
        assert_eq!(loaded.next_host_id, 123);
        set_config_dir_override(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_returns_none() {
        let dir = temp_dir("missing");
        set_config_dir_override(Some(dir.join("nested")));
        assert!(load_workspace().is_none());
        set_config_dir_override(None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
