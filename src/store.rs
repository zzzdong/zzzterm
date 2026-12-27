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

/// Returns the user's home directory, preferring `HOME` on Unix and `USERPROFILE` on Windows.
pub fn home_dir() -> Option<PathBuf> {
    for key in ["HOME", "USERPROFILE"] {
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

/// Serializable snapshot of the user's saved hosts and folders.
#[derive(Clone, Debug, Default)]
pub struct WorkspaceData {
    pub hosts: Vec<HostEntry>,
    pub folders: Vec<FolderEntry>,
    pub next_host_id: u64,
    pub next_folder_id: u64,
}

fn escape_field(s: &str) -> String {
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

fn unescape_field(s: &str) -> String {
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
            _ => {}
        }
    }
    // Never hand out an id that collides with a loaded entry, even if the file was edited.
    if let Some(max_host) = data.hosts.iter().map(|h| h.id).max() {
        data.next_host_id = data.next_host_id.max(max_host + 1);
    }
    if let Some(max_folder) = data.folders.iter().map(|f| f.id).max() {
        data.next_folder_id = data.next_folder_id.max(max_folder + 1);
    }
    if data.next_host_id == 0 {
        data.next_host_id = 100;
    }
    if data.next_folder_id == 0 {
        data.next_folder_id = 1002;
    }
    Some(data)
}

fn parse_host_record(parts: &[&str]) -> Option<HostEntry> {
    let id = parts[1].parse::<u64>().ok()?;
    let folder_id = parts[2].parse::<u64>().ok();
    let name = unescape_field(parts[3]);
    let host = unescape_field(parts[4]);
    let port = parts[5].parse::<u16>().ok().filter(|p| *p != 0).unwrap_or(22);
    let username = unescape_field(parts[6]);
    let auth = auth_from_idx(parts[7].parse::<u8>().unwrap_or(0));
    let password = unescape_field(parts[8]);
    let key_path = unescape_field(parts[9]);
    let key_passphrase = unescape_field(parts[10]);
    let favorite = parse_bool(parts[11]);
    let recent = parse_bool(parts[12]);
    let jump_host = unescape_field(parts[13]);
    let jump_port = parts[14].parse::<u16>().ok().filter(|p| *p != 0).unwrap_or(22);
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
    let jump = if jump_host.is_empty() {
        None
    } else {
        Some(JumpHostConfig {
            host: jump_host,
            port: jump_port,
            username: jump_username,
            password: jump_password,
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
        startup_command,
    })
}

/// Persists hosts and folders to `workspace.conf`.
pub fn save_workspace(data: &WorkspaceData) -> Result<(), String> {
    let path = workspace_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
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
        let (jump_host, jump_port, jump_user, jump_pw) = match &h.jump {
            Some(j) => (
                escape_field(&j.host),
                j.port.to_string(),
                escape_field(&j.username),
                escape_field(&j.password),
            ),
            None => (String::new(), "22".to_string(), String::new(), String::new()),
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
        ];
        out.push_str(&fields.join("\t"));
        out.push('\n');
    }
    out.push_str(&format!("next_host\t{}\n", data.next_host_id));
    out.push_str(&format!("next_folder\t{}\n", data.next_folder_id));
    std::fs::write(&path, out).map_err(|e| format!("write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zzzterm-store-test-{name}-{}", std::process::id()));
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
            }),
            proxy: Some("socks5://127.0.0.1:1080".into()),
            port_forwards: vec!["8080:localhost:80".into(), "5432:db:5432".into()],
            folder_id: Some(1000),
            keepalive: false,
            accept_unknown_host: false,
            startup_command: "tmux attach || tmux".into(),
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
        assert_eq!(h.proxy.as_deref(), Some("socks5://127.0.0.1:1080"));
        assert_eq!(h.port_forwards, vec!["8080:localhost:80", "5432:db:5432"]);
        assert!(!h.keepalive);
        assert!(!h.accept_unknown_host);
        assert_eq!(h.startup_command, "tmux attach || tmux");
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
