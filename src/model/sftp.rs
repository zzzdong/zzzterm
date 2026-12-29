//! SFTP browser/transfer state types and path/size helpers.

use rune::TextEdit;

use super::hosts::TabId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Dir,
    File,
}

#[derive(Clone, Debug)]
pub struct FileEntry {
    pub kind: FileKind,
    pub name: String,
    pub meta: String,
}

/// Panel-level SFTP controls (visibility and local transfer form inputs).
#[derive(Clone, Debug)]
pub struct SftpState {
    pub open: bool,
    pub upload_edit: TextEdit,
    pub zmodem_upload_edit: TextEdit,
    pub download_dir: String,
    pub download_dir_edit: TextEdit,
}

impl Default for SftpState {
    fn default() -> Self {
        let download_dir = crate::store::default_download_dir()
            .to_string_lossy()
            .into_owned();
        Self {
            open: false,
            upload_edit: TextEdit::new(""),
            zmodem_upload_edit: TextEdit::new(""),
            download_dir_edit: TextEdit::new(&download_dir),
            download_dir,
        }
    }
}

/// Per-tab SFTP directory view state, driven by the tab's own SFTP subsystem channel.
#[derive(Clone, Debug, Default)]
pub struct TabSftpState {
    pub ready: bool,
    pub home: String,
    pub cwd: String,
    pub files: Vec<FileEntry>,
    /// Selected file indices (multi-select with Ctrl/Cmd-click).
    pub selected: Vec<usize>,
    pub loading: bool,
    /// Directory path of the newest outstanding `List` request (stale responses are ignored).
    pub pending_list_path: Option<String>,
    pub initial_requested: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferStatus {
    Queued,
    Running,
    Done,
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct TransferState {
    pub id: u64,
    pub tab_id: TabId,
    pub name: String,
    pub is_upload: bool,
    pub local: std::path::PathBuf,
    pub remote: String,
    /// Whether overwriting an existing remote file was explicitly confirmed/configured.
    pub overwrite: bool,
    pub progress: f32,
    pub speed: String,
    pub eta: String,
    pub status: TransferStatus,
}

pub fn posix_join(dir: &str, name: &str) -> String {
    // Never allow a remote-supplied entry name to traverse directories or inject NULs.
    if !super::terminal::valid_sftp_name(name) || name.chars().any(char::is_control) {
        return dir.to_string();
    }
    if dir.is_empty() || dir == "/" {
        format!("/{name}")
    } else {
        format!("{}/{name}", dir.trim_end_matches('/'))
    }
}

pub fn posix_parent(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => trimmed[..idx].to_string(),
    }
}

/// Breadcrumb `(label, absolute_path)` list for a POSIX directory path.
pub fn sftp_breadcrumbs(cwd: &str) -> Vec<(String, String)> {
    let mut out = vec![("/".to_string(), "/".to_string())];
    let mut acc = String::new();
    for seg in cwd.split('/').filter(|s| !s.is_empty()) {
        acc.push('/');
        acc.push_str(seg);
        out.push((seg.to_string(), acc.clone()));
    }
    out
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if v >= 100.0 {
        format!("{v:.0} {}", UNITS[unit])
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

pub(crate) fn transfer_eta(total: u64, transferred: u64, bps: f64) -> String {
    if total == 0 || !bps.is_finite() || bps < 1.0 {
        return "计算中…".to_string();
    }
    let remaining = total.saturating_sub(transferred) as f64 / bps;
    if remaining < 1.0 {
        "<1s".to_string()
    } else if remaining < 60.0 {
        format!("{}s", remaining.round() as u64)
    } else {
        format!(
            "{}m{}s",
            (remaining / 60.0) as u64,
            (remaining % 60.0) as u64
        )
    }
}
