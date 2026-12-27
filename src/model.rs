//! Application state model from `docs/ui.md` (§1.3, §2.2, §3.2) and pure state transitions.
//! No network awaits here; SSH handles are channel endpoints to background Tokio threads.

use std::path::Path;

use std::rc::Rc;
use std::sync::{Arc, Mutex};

use anomaly_rune_ui::{
    ConfirmState, DensityProfile, MenuState, PaletteState, PickerState, ToastHost,
};
use rune::{Color, GridRow, TextEdit, Tx, Waker};

use crate::known_hosts::HostKeyPolicy;
use crate::local_shell::LocalShell;
use crate::theme::{self, ThemeMode};
use crate::transport::{
    SftpCommand, SftpEvent, SshAuth, SshSessionHandle, SshTarget, TransportEvent,
    spawn_connection_test, spawn_ssh,
};
use crate::vt::{SearchHit, TermAppearance, VtTerm};
use crate::zmodem::{ZmInitKind, ZmTransportEvent};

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

/// Wraps the VT emulator (`alacritty_terminal::Term` inside `VtTerm`) plus the channel endpoints
/// to its SSH session. Lives on the UI thread; only channel `.try_iter()`/`send` calls touch it.
pub struct TermHandle {
    pub vt: VtTerm,
    pub session: Option<SshSessionHandle>,
    pub rows: Vec<Rc<GridRow>>,
    pub text_lines: Vec<String>,
    pub cursor: (u16, u16),
    pub cursor_visible: bool,
    pub app_cursor: bool,
    pub received_bytes: u64,
    zm_events: Vec<ZmTransportEvent>,
    sel_bg: Option<Color>,
    /// Host key check result emitted after the SSH handshake (None = no check pending).
    host_key_result: Option<crate::known_hosts::HostKeyCheckResult>,
    /// Local shell process (set for local terminal tabs, None for SSH tabs).
    local_shell: Option<LocalShell>,
}

impl TermHandle {
    pub fn offline(
        cols: u16,
        lines: u16,
        fg: Color,
        bg: Color,
        font_family: &str,
        scrollback_lines: u32,
    ) -> Self {
        let vt = VtTerm::new(
            cols,
            lines,
            theme::FONT_SIZE,
            theme::CELL_H,
            font_family,
            scrollback_lines,
            fg,
            bg,
            |_| {},
        );
        let mut me = Self {
            vt,
            session: None,
            rows: Vec::new(),
            text_lines: Vec::new(),
            cursor: (0, 0),
            cursor_visible: true,
            app_cursor: false,
            received_bytes: 0,
            zm_events: Vec::new(),
            sel_bg: None,
            host_key_result: None,
            local_shell: None,
        };
        me.refresh_snapshot();
        me
    }

    pub fn ssh(
        target: SshTarget,
        fg: Color,
        bg: Color,
        font_family: &str,
        scrollback_lines: u32,
        waker_slot: &Arc<Mutex<Option<Waker>>>,
    ) -> Self {
        let cols = target.cols as u16;
        let lines = target.rows as u16;
        let session = spawn_ssh(target);
        Self::from_session(
            session,
            cols,
            lines,
            fg,
            bg,
            font_family,
            scrollback_lines,
            waker_slot,
        )
    }

    pub fn from_session(
        session: SshSessionHandle,
        cols: u16,
        lines: u16,
        fg: Color,
        bg: Color,
        font_family: &str,
        scrollback_lines: u32,
        waker_slot: &Arc<Mutex<Option<Waker>>>,
    ) -> Self {
        let cmd_tx = session.cmd_tx.clone();
        let vt = VtTerm::new(
            cols,
            lines,
            theme::FONT_SIZE,
            theme::CELL_H,
            font_family,
            scrollback_lines,
            fg,
            bg,
            move |reply| {
                let _ = cmd_tx.send(crate::transport::TransportCommand::Input(
                    reply.into_bytes(),
                ));
            },
        );
        if let Ok(guard) = waker_slot.lock()
            && let Some(waker) = guard.as_ref()
            && let Ok(mut slot) = session.wake_cb.lock()
        {
            let w = waker.clone();
            *slot = Some(Box::new(move || w()));
        }
        let mut me = Self {
            vt,
            session: Some(session),
            rows: Vec::new(),
            text_lines: Vec::new(),
            cursor: (0, 0),
            cursor_visible: true,
            app_cursor: false,
            received_bytes: 0,
            zm_events: Vec::new(),
            sel_bg: None,
            host_key_result: None,
            local_shell: None,
        };
        me.refresh_snapshot();
        me
    }

    pub fn attach_waker(&self, waker: &Waker) {
        if let Some(session) = &self.session
            && let Ok(mut slot) = session.wake_cb.lock()
        {
            let w = waker.clone();
            *slot = Some(Box::new(move || w()));
        }
    }

    /// Creates a TermHandle backed by a local shell process (no SSH connection).
    pub fn local_shell(
        cols: u16,
        lines: u16,
        fg: Color,
        bg: Color,
        font_family: &str,
        scrollback_lines: u32,
    ) -> Result<Self, String> {
        let vt = VtTerm::new(
            cols,
            lines,
            theme::FONT_SIZE,
            theme::CELL_H,
            font_family,
            scrollback_lines,
            fg,
            bg,
            |_| {},
        );
        let local_shell = LocalShell::spawn(cols, lines)?;
        let mut me = Self {
            vt,
            session: None,
            rows: Vec::new(),
            text_lines: Vec::new(),
            cursor: (0, 0),
            cursor_visible: true,
            app_cursor: false,
            received_bytes: 0,
            zm_events: Vec::new(),
            sel_bg: None,
            host_key_result: None,
            local_shell: Some(local_shell),
        };
        me.refresh_snapshot();
        Ok(me)
    }

    pub fn set_font_metrics(&mut self, font_size: f32, cell_h: f32) {
        self.vt.set_font_metrics(font_size, cell_h);
        self.refresh_snapshot();
    }

    pub fn refresh_snapshot(&mut self) {
        let snap = self.vt.snapshot();
        self.rows = snap.rows;
        self.text_lines = snap.text_lines;
        self.cursor = snap.cursor;
        self.cursor_visible = snap.cursor_visible;
        self.app_cursor = snap.app_cursor;
    }

    /// Applies terminal appearance (font, default colors, search highlight colors) to the VT.
    pub fn apply_appearance(&mut self, appearance: TermAppearance) {
        self.vt.apply_appearance(appearance);
        self.refresh_snapshot();
    }

    /// Scrolls the terminal viewport (positive = older history lines).
    pub fn scroll_lines(&mut self, delta: i32) -> bool {
        if self.vt.scroll_lines(delta) {
            self.refresh_snapshot();
            true
        } else {
            false
        }
    }

    pub fn scroll_to_bottom(&mut self) -> bool {
        if self.vt.scroll_to_bottom() {
            self.refresh_snapshot();
            true
        } else {
            false
        }
    }

    pub fn scroll_to_line(&mut self, line: i32) -> bool {
        if self.vt.scroll_to_line(line) {
            self.refresh_snapshot();
            true
        } else {
            false
        }
    }

    pub fn pump(&mut self, conn: &mut ConnectionStatus) -> bool {
        let mut changed = false;
        // SSH session events.
        let events: Vec<TransportEvent> = match &self.session {
            Some(session) => session.event_rx.try_iter().collect(),
            None => Vec::new(),
        };
        if !events.is_empty() {
            changed = true;
            for ev in events {
                match ev {
                    TransportEvent::Connected => *conn = ConnectionStatus::Connected,
                    TransportEvent::Output(bytes) => {
                        self.received_bytes += bytes.len() as u64;
                        self.vt.feed(&bytes);
                    }
                    TransportEvent::Disconnected(_) => *conn = ConnectionStatus::Disconnected,
                    TransportEvent::Error(msg) => *conn = ConnectionStatus::Error(msg),
                    TransportEvent::Zmodem(zm) => self.zm_events.push(zm),
                    TransportEvent::HostKey(result) => {
                        self.host_key_result = Some(result);
                    }
                }
            }
        }
        // Local shell output.
        if let Some(shell) = &mut self.local_shell {
            for bytes in shell.drain_output() {
                self.received_bytes += bytes.len() as u64;
                self.vt.feed(&bytes);
                changed = true;
            }
        }
        if changed {
            self.refresh_snapshot();
        }
        changed
    }

    pub fn send_input(&self, bytes: Vec<u8>) {
        if let Some(session) = &self.session {
            session.send_input(bytes.clone());
        }
        if let Some(shell) = &self.local_shell {
            shell.send_input(&bytes);
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.received_bytes += bytes.len() as u64;
        self.vt.feed(bytes);
        self.refresh_snapshot();
    }

    pub fn resize(&mut self, cols: u16, lines: u16) {
        if self.vt.cols() == cols && self.vt.lines() == lines {
            return;
        }
        self.vt.resize(cols, lines);
        if let Some(session) = &self.session {
            session.send_resize(cols as u32, lines as u32);
        }
        self.refresh_snapshot();
    }

    pub fn disconnect(&self) {
        if let Some(session) = &self.session {
            session.disconnect();
        }
    }

    pub fn set_selection_highlight(&mut self, color: Option<Color>) {
        let changed = self.sel_bg != color;
        self.sel_bg = color;
        if changed || color.is_none() {
            self.vt.set_selection_highlight(color);
            self.refresh_snapshot();
        }
    }

    pub fn clear_selection(&mut self) {
        self.set_selection_highlight(None);
    }

    /// Starts a mouse-drag text selection at a displayed cell of this pane.
    pub fn begin_pointer_selection(&mut self, row: u16, col: u16) {
        self.sel_bg = None;
        self.vt.begin_pointer_selection(row, col);
        self.refresh_snapshot();
    }

    pub fn update_pointer_selection(&mut self, row: u16, col: u16) -> bool {
        if self.vt.update_pointer_selection(row, col) {
            self.refresh_snapshot();
            true
        } else {
            false
        }
    }

    pub fn finish_pointer_selection(&mut self, row: u16, col: u16) -> bool {
        let changed = self.vt.finish_pointer_selection(row, col);
        if changed {
            self.refresh_snapshot();
        }
        changed
    }

    pub fn selection_text(&self) -> Option<String> {
        self.vt.selection_text()
    }

    pub fn has_pointer_selection(&self) -> bool {
        self.vt.has_pointer_selection()
    }

    pub fn drain_sftp(&self) -> Vec<SftpEvent> {
        match &self.session {
            Some(session) => session.sftp_event_rx.try_iter().collect(),
            None => Vec::new(),
        }
    }

    pub fn drain_zm(&mut self) -> Vec<ZmTransportEvent> {
        std::mem::take(&mut self.zm_events)
    }
}

pub struct TabState {
    pub id: TabId,
    pub title: String,
    pub conn: ConnectionStatus,
    pub term: TermHandle,
    /// Right pane when split is enabled (independent VT + SSH channel).
    pub term_right: Option<TermHandle>,
    pub conn_right: Option<ConnectionStatus>,
    pub sftp: TabSftpState,
    pub sftp_enabled: bool,
    pub split: bool,
    /// Which pane receives keyboard/paste/search actions when split.
    pub focus_right: bool,
    pub cols: u16,
    pub lines: u16,
    pub zmodem: ZmodemState,
    pub zmodem_detail: String,
    pub zmodem_speed: String,
    pub zmodem_notice: Option<String>,
    zm_cfg_sent: Option<(bool, String)>,
    pub target_label: String,
    pub username_host: String,
    /// Original SSH target (when connected via SSH); used by "复制标签页" to open a fresh connection.
    pub source_target: Option<SshTarget>,
    pub sel_all: bool,
    /// Terminal search state.
    pub search_query: Option<String>,
    /// Search hits across scrollback + visible screen for the focused pane.
    pub search_matches: Vec<SearchHit>,
    /// Index into `search_matches` for the currently highlighted match.
    pub search_current: usize,
    /// Trigger engine for output pattern matching and auto-actions.
    pub triggers: crate::trigger::TriggerEngine,
}

impl TabState {
    /// Returns the terminal handle that currently owns input focus (left pane by default).
    pub fn focused_term(&self) -> &TermHandle {
        if self.focus_right
            && let Some(right) = &self.term_right
        {
            return right;
        }
        &self.term
    }

    pub fn focused_term_mut(&mut self) -> &mut TermHandle {
        if self.focus_right
            && let Some(right) = self.term_right.as_mut()
        {
            return right;
        }
        &mut self.term
    }

    /// Switches split focus; ignored when the tab is not split.
    pub fn set_focus_right(&mut self, right: bool) {
        self.focus_right = right && self.term_right.is_some();
    }

    /// Starts a search over scrollback + visible screen of the focused pane and jumps to
    /// the first match.
    pub fn start_search(&mut self, query: String) {
        self.search_query = Some(query.clone());
        self.search_matches = self.focused_term().vt.search(&query);
        self.search_current = 0;
        self.jump_to_search_current();
    }

    /// Moves to the next search match.
    pub fn find_next(&mut self) -> bool {
        if self.search_matches.is_empty() {
            return false;
        }
        self.search_current = (self.search_current + 1) % self.search_matches.len();
        self.jump_to_search_current();
        true
    }

    /// Moves to the previous search match.
    pub fn find_previous(&mut self) -> bool {
        if self.search_matches.is_empty() {
            return false;
        }
        self.search_current = if self.search_current == 0 {
            self.search_matches.len() - 1
        } else {
            self.search_current - 1
        };
        self.jump_to_search_current();
        true
    }

    /// Clears the current search and removes highlights.
    pub fn clear_search(&mut self) {
        self.search_query = None;
        self.search_matches.clear();
        self.search_current = 0;
        let term = self.focused_term_mut();
        term.vt.clear_search_highlights();
        term.refresh_snapshot();
    }

    /// Re-runs the active query after new output arrives, preserving the current match line
    /// when possible (does not move the viewport).
    pub fn refresh_search_after_output(&mut self) {
        let Some(query) = self.search_query.clone() else {
            return;
        };
        let hits = self.focused_term().vt.search(&query);
        if hits == self.search_matches {
            return;
        }
        let current_line = self
            .search_matches
            .get(self.search_current)
            .map(|h| h.line);
        self.search_matches = hits;
        if let Some(line) = current_line
            && let Some(idx) = self.search_matches.iter().position(|h| h.line == line)
        {
            self.search_current = idx;
        } else if self.search_matches.is_empty() {
            self.search_current = 0;
        } else {
            self.search_current = self.search_current.min(self.search_matches.len() - 1);
        }
        self.sync_search_highlights();
    }

    fn jump_to_search_current(&mut self) {
        if let Some(hit) = self.search_matches.get(self.search_current).copied() {
            self.focused_term_mut().scroll_to_line(hit.line);
        }
        self.sync_search_highlights();
    }

    fn sync_search_highlights(&mut self) {
        let current = if self.search_matches.is_empty() {
            None
        } else {
            Some(self.search_current.min(self.search_matches.len() - 1))
        };
        let hits = self.search_matches.clone();
        let term = self.focused_term_mut();
        term.vt.set_search_highlights(&hits, current);
        term.refresh_snapshot();
    }
}

/// Applies terminal appearance derived from settings + palette to one terminal handle.
fn apply_term_style(term: &mut TermHandle, settings: &SettingsState, palette: &theme::Palette) {
    term.vt
        .set_pointer_selection_bg(palette.accent.alpha(0.28));
    term.apply_appearance(TermAppearance {
        font_size: settings.terminal_font_size(),
        cell_h: settings.terminal_cell_h(),
        font_family: settings.font_family.clone(),
        fg: palette.text,
        bg: palette.bg,
        search_match_bg: palette.warning.alpha(0.32),
        search_current_bg: palette.accent.alpha(0.62),
        scrollback_lines: settings.scrollback_lines,
    });
}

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
}

impl Default for SftpState {
    fn default() -> Self {
        Self {
            open: false,
            upload_edit: TextEdit::new(""),
            zmodem_upload_edit: TextEdit::new(""),
            download_dir: crate::store::home_dir()
                .map(|h| h.join("Downloads").to_string_lossy().into_owned())
                .unwrap_or_else(|| {
                    std::env::temp_dir()
                        .join("zzzterm-downloads")
                        .to_string_lossy()
                        .into_owned()
                }),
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
    pub selected: Option<usize>,
    pub loading: bool,
    pub initial_requested: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferStatus {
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
    pub progress: f32,
    pub speed: String,
    pub eta: String,
    pub status: TransferStatus,
}

pub fn posix_join(dir: &str, name: &str) -> String {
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

fn transfer_eta(total: u64, transferred: u64, bps: f64) -> String {
    if total == 0 || bps < 1.0 {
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

pub struct MainState {
    pub hosts: Vec<HostEntry>,
    pub folders: Vec<FolderEntry>,
    pub host_filter: String,
    pub host_filter_edit: TextEdit,
    pub tabs: Vec<TabState>,
    pub active_tab: Option<TabId>,
    pub sftp: SftpState,
    pub transfers: Vec<TransferState>,
    pub theme: ThemeMode,
    pub density: DensityProfile,
    pub sidebar_open: bool,
    pub selected_host: Option<HostId>,
    pub next_folder_id: HostId,
    /// Current drag-over target for hover feedback (None when not dragging over sidebar).
    pub drag_target: Option<DragTarget>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    General,
    #[default]
    Appearance,
    Terminal,
    Ssh,
    Transfer,
    Shortcuts,
    About,
}

impl Section {
    pub const ALL: [Section; 7] = [
        Self::General,
        Self::Appearance,
        Self::Terminal,
        Self::Ssh,
        Self::Transfer,
        Self::Shortcuts,
        Self::About,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::General => "通用",
            Self::Appearance => "外观",
            Self::Terminal => "终端",
            Self::Ssh => "SSH",
            Self::Transfer => "传输",
            Self::Shortcuts => "快捷键",
            Self::About => "关于",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(1)
    }

    pub fn from_index(i: usize) -> Self {
        Self::ALL.get(i).copied().unwrap_or(Self::Appearance)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorScheme {
    #[default]
    TokyoNight,
    TokyoDay,
    SolarizedDark,
}

impl ColorScheme {
    pub const ALL: [ColorScheme; 3] = [Self::TokyoNight, Self::TokyoDay, Self::SolarizedDark];

    pub fn label(self) -> &'static str {
        match self {
            Self::TokyoNight => "东京之夜 (深色)",
            Self::TokyoDay => "东京之夜 (浅色)",
            Self::SolarizedDark => "Solarized 深色",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::TokyoNight => 0,
            Self::TokyoDay => 1,
            Self::SolarizedDark => 2,
        }
    }

    pub fn from_index(i: usize) -> Self {
        Self::ALL.get(i).copied().unwrap_or(Self::TokyoNight)
    }
}

pub struct SettingsState {
    pub active_section: Section,
    pub theme: ThemeMode,
    pub density: DensityProfile,
    pub ui_scale: f32,
    pub show_status_bar: bool,
    pub frosted_sidebar: bool,
    pub sidebar_width: u32,
    pub scale_picker: PickerState,
    pub sidebar_width_picker: PickerState,
    pub reset_confirm: ConfirmState,
    // General
    pub restore_session: bool,
    pub check_updates: bool,
    // Terminal
    pub cursor_blink: bool,
    pub cursor_shape_idx: usize,
    pub font_family: String,
    pub font_size: f32,
    pub scrollback_lines: u32,
    pub color_scheme: ColorScheme,
    pub encoding: String,
    // Temporary edit fields for numeric terminal settings
    pub font_size_edit: TextEdit,
    pub scrollback_edit: TextEdit,
    pub font_family_edit: TextEdit,
    pub encoding_edit: TextEdit,
    // SSH
    pub keepalive: bool,
    pub agent_forwarding: bool,
    pub strict_host_key: bool,
    // Transfer
    pub zmodem_enabled: bool,
    pub sftp_concurrency: u32,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            active_section: Section::Appearance,
            theme: ThemeMode::Dark,
            density: DensityProfile::Workspace,
            ui_scale: 1.0,
            show_status_bar: true,
            frosted_sidebar: false,
            sidebar_width: 220,
            scale_picker: PickerState::default(),
            sidebar_width_picker: PickerState::default(),
            reset_confirm: ConfirmState::Idle,
            restore_session: true,
            check_updates: true,
            cursor_blink: true,
            cursor_shape_idx: 0,
            font_family: crate::theme::MONO_STACK.to_string(),
            font_size: 14.0,
            scrollback_lines: 5000,
            color_scheme: ColorScheme::TokyoNight,
            encoding: "UTF-8".to_string(),
            font_size_edit: TextEdit::new("14.0"),
            scrollback_edit: TextEdit::new("5000"),
            font_family_edit: TextEdit::new(crate::theme::MONO_STACK),
            encoding_edit: TextEdit::new("UTF-8"),
            keepalive: true,
            agent_forwarding: false,
            strict_host_key: false,
            zmodem_enabled: true,
            sftp_concurrency: 3,
        }
    }
}

impl SettingsState {
    pub fn reset_section(&mut self, section: Section) {
        let def = Self::default();
        match section {
            Section::General => {
                self.restore_session = def.restore_session;
                self.check_updates = def.check_updates;
            }
            Section::Appearance => {
                self.theme = def.theme;
                self.density = def.density;
                self.ui_scale = def.ui_scale;
                self.show_status_bar = def.show_status_bar;
                self.frosted_sidebar = def.frosted_sidebar;
                self.sidebar_width = def.sidebar_width;
            }
            Section::Terminal => {
                self.cursor_blink = def.cursor_blink;
                self.cursor_shape_idx = def.cursor_shape_idx;
                self.font_family = def.font_family.clone();
                self.font_size = def.font_size;
                self.scrollback_lines = def.scrollback_lines;
                self.color_scheme = def.color_scheme;
                self.encoding = def.encoding.clone();
                self.font_size_edit = def.font_size_edit.clone();
                self.scrollback_edit = def.scrollback_edit.clone();
                self.font_family_edit = def.font_family_edit.clone();
                self.encoding_edit = def.encoding_edit.clone();
            }
            Section::Ssh => {
                self.keepalive = def.keepalive;
                self.agent_forwarding = def.agent_forwarding;
                self.strict_host_key = def.strict_host_key;
            }
            Section::Transfer => {
                self.zmodem_enabled = def.zmodem_enabled;
                self.sftp_concurrency = def.sftp_concurrency;
            }
            Section::Shortcuts | Section::About => {}
        }
    }

    pub fn save_path() -> Option<std::path::PathBuf> {
        Some(crate::store::settings_path())
    }

    /// Overrides the per-thread config directory (used by headless tests to isolate state).
    pub fn set_config_dir_override(dir: Option<std::path::PathBuf>) {
        crate::store::set_config_dir_override(dir);
    }

    /// Effective terminal font size in points (`font_size` scaled by UI scale).
    pub fn terminal_font_size(&self) -> f32 {
        self.font_size * self.ui_scale
    }

    /// Effective terminal cell width used by both `El::grid` and layout measurement.
    pub fn terminal_cell_w(&self) -> f32 {
        theme::CELL_W * self.ui_scale * (self.font_size / theme::FONT_SIZE)
    }

    /// Effective terminal cell height used by both `El::grid` and layout measurement.
    pub fn terminal_cell_h(&self) -> f32 {
        theme::CELL_H * self.ui_scale * (self.font_size / theme::FONT_SIZE)
    }

    pub fn persist(&self) -> Result<(), String> {
        let Some(path) = Self::save_path() else {
            return Err("HOME not set".into());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let body = format!(
            "theme={}\ndensity={}\nui_scale={}\nshow_status_bar={}\nfrosted_sidebar={}\nsidebar_width={}\n\
             restore_session={}\ncheck_updates={}\ncursor_blink={}\ncursor_shape_idx={}\nfont_size={}\nscrollback_lines={}\n\
             font_family={}\ncolor_scheme={}\nencoding={}\n\
             keepalive={}\nagent_forwarding={}\nstrict_host_key={}\nzmodem_enabled={}\nsftp_concurrency={}\n",
            self.theme.index(),
            theme::density_index(self.density),
            self.ui_scale,
            self.show_status_bar as u8,
            self.frosted_sidebar as u8,
            self.sidebar_width,
            self.restore_session as u8,
            self.check_updates as u8,
            self.cursor_blink as u8,
            self.cursor_shape_idx,
            self.font_size,
            self.scrollback_lines,
            self.font_family,
            self.color_scheme.index(),
            self.encoding,
            self.keepalive as u8,
            self.agent_forwarding as u8,
            self.strict_host_key as u8,
            self.zmodem_enabled as u8,
            self.sftp_concurrency,
        );
        std::fs::write(path, body).map_err(|e| e.to_string())
    }

    pub fn load() -> Self {
        let mut s = Self::default();
        if let Some(path) = Self::save_path()
            && let Ok(text) = std::fs::read_to_string(path)
        {
            for line in text.lines() {
                let Some((k, v)) = line.split_once('=') else {
                    continue;
                };
                match k {
                    "theme" => {
                        if let Ok(i) = v.parse::<usize>() {
                            s.theme = ThemeMode::from_index(i);
                        }
                    }
                    "density" => {
                        if let Ok(i) = v.parse::<usize>() {
                            s.density = theme::density_from_index(i);
                        }
                    }
                    "ui_scale" => {
                        if let Ok(f) = v.parse::<f32>()
                            && (0.5..=3.0).contains(&f)
                        {
                            s.ui_scale = f;
                        }
                    }
                    "show_status_bar" => s.show_status_bar = v == "1",
                    "frosted_sidebar" => s.frosted_sidebar = v == "1",
                    "sidebar_width" => {
                        if let Ok(w) = v.parse::<u32>()
                            && (180..=320).contains(&w)
                        {
                            s.sidebar_width = w;
                        }
                    }
                    "restore_session" => s.restore_session = v == "1",
                    "check_updates" => s.check_updates = v == "1",
                    "cursor_blink" => s.cursor_blink = v == "1",
                    "cursor_shape_idx" => {
                        if let Ok(i) = v.parse::<usize>() {
                            s.cursor_shape_idx = i.min(2);
                        }
                    }
                    "font_size" => {
                        if let Ok(f) = v.parse::<f32>() {
                            s.font_size = f;
                        }
                    }
                    "scrollback_lines" => {
                        if let Ok(n) = v.parse::<u32>() {
                            s.scrollback_lines = n;
                        }
                    }
                    "font_family" => {
                        s.font_family = v.to_string();
                    }
                    "color_scheme" => {
                        if let Ok(i) = v.parse::<usize>() {
                            s.color_scheme = ColorScheme::from_index(i);
                        }
                    }
                    "encoding" => {
                        s.encoding = v.to_string();
                    }
                    "keepalive" => s.keepalive = v == "1",
                    "agent_forwarding" => s.agent_forwarding = v == "1",
                    "strict_host_key" => s.strict_host_key = v == "1",
                    "zmodem_enabled" => s.zmodem_enabled = v == "1",
                    "sftp_concurrency" => {
                        if let Ok(n) = v.parse::<u32>() {
                            s.sftp_concurrency = n.clamp(1, 16);
                        }
                    }
                    _ => {}
                }
            }
        }
        s
    }
}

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
    pub port_forward: TextEdit,
    pub keepalive: bool,
    pub accept_unknown_host: bool,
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
            save_to_keychain: false,
            key_path: TextEdit::new(""),
            key_passphrase: TextEdit::new(""),
            advanced_open: false,
            proxy: TextEdit::new(""),
            jump_spec: TextEdit::new(""),
            jump_password: TextEdit::new(""),
            port_forward: TextEdit::new(""),
            keepalive: true,
            accept_unknown_host: true,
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
            Some(j) => (
                format!("{}@{}:{}", j.username, j.host, j.port),
                j.password.clone(),
            ),
            None => (String::new(), String::new()),
        };
        let mut f = Self {
            name: TextEdit::new(h.name.clone()),
            host: TextEdit::new(h.host.clone()),
            port: TextEdit::new(h.port.to_string()),
            username: TextEdit::new(h.username.clone()),
            auth: h.auth,
            password: TextEdit::new(h.password.clone()),
            key_path: TextEdit::new(h.key_path.clone()),
            key_passphrase: TextEdit::new(h.key_passphrase.clone()),
            jump_spec: TextEdit::new(jump_spec),
            jump_password: TextEdit::new(jump_password),
            proxy: TextEdit::new(h.proxy.clone().unwrap_or_default()),
            port_forward: TextEdit::new(h.port_forwards.join("; ")),
            keepalive: h.keepalive,
            accept_unknown_host: h.accept_unknown_host,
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
            self.port_forward.text.as_str(),
            self.startup_command.text.as_str(),
        ]
        .join("\u{1f}")
            + &format!(
                "|{:?}|{}|{}|{}|{}",
                self.auth,
                self.save_to_keychain,
                self.keepalive,
                self.accept_unknown_host,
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
                let p = self.key_path.text.trim();
                if p.is_empty() {
                    Some("私钥路径不能为空".to_string())
                } else if !Path::new(p).is_file() {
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
                let path = self.key_path.text.trim();
                if !Path::new(path).is_file() {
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
        let jump = if self.jump_spec.text.trim().is_empty() {
            None
        } else {
            let j = parse_jump_spec(
                &self.jump_spec.text,
                username,
                self.jump_password.text.as_str(),
            )?;
            Some(Box::new(j.to_target()))
        };
        Some(SshTarget {
            host: host.to_string(),
            port,
            username: username.to_string(),
            auth,
            cols: cols as u32,
            rows: rows as u32,
            keepalive_secs: self.keepalive.then_some(30),
            interactive: true,
            jump,
            host_key_policy: if self.accept_unknown_host {
                HostKeyPolicy::Accept
            } else {
                HostKeyPolicy::Strict
            },
            proxy: if self.proxy.text.trim().is_empty() {
                None
            } else {
                Some(self.proxy.text.trim().to_string())
            },
            port_forwards: if self.port_forward.text.trim().is_empty() {
                Vec::new()
            } else {
                self.port_forward.text.trim().split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
            },
            startup_command: (!self.startup_command.text.trim().is_empty())
                .then(|| self.startup_command.text.trim().to_string()),
        })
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
        let jump = parse_jump_spec(
            &self.jump_spec.text,
            self.username.text.trim(),
            self.jump_password.text.as_str(),
        );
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
                self.port_forward.text.trim().split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
            },
            keepalive: self.keepalive,
            accept_unknown_host: self.accept_unknown_host,
            startup_command: self.startup_command.text.trim().to_string(),
        })
    }
}

impl Default for NewConnectionForm {
    fn default() -> Self {
        Self::new()
    }
}

/// Action performed when the user confirms a single-line prompt dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptAction {
    NewFolder { parent_id: Option<HostId> },
    RenameFolder { folder_id: HostId },
}

/// Lightweight single-line modal prompt (folder creation / rename).
pub struct PromptDialog {
    pub title: String,
    pub placeholder: String,
    pub edit: TextEdit,
    pub action: PromptAction,
    pub error: Option<String>,
}

pub struct AppState {
    pub main: MainState,
    pub settings: SettingsState,
    pub new_conn: Option<NewConnectionForm>,
    pub prompt: Option<PromptDialog>,
    pub settings_open: bool,
    pub palette: PaletteState,
    pub menus: Vec<MenuState>,
    pub toasts: ToastHost,
    pub close_hover: bool,
    pub open_menu: Option<rune::PopupMenuRequest>,
    /// Terminal search overlay state.
    pub search_open: bool,
    pub search_edit: TextEdit,
    /// Last measured terminal viewport size in character cells; applied to all open tabs.
    pub term_viewport_cells: (u16, u16),
    pub now: f64,
    pub terminal_focused: bool,
    pub next_host_id: HostId,
    pub next_tab_id: TabId,
    pub next_transfer_id: u64,
    pub waker_slot: Arc<Mutex<Option<Waker>>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    /// Initial state: restores the persisted workspace when available, otherwise seeds
    /// the demo hosts/folders so the first-run window is not empty.
    pub fn new() -> Self {
        let settings = SettingsState::load();
        let (hosts, folders, next_host_id, next_folder_id) = match crate::store::load_workspace() {
            Some(mut ws) => {
                for h in &mut ws.hosts {
                    h.status = HostStatus::Disconnected;
                    h.open_tab = None;
                }
                (ws.hosts, ws.folders, ws.next_host_id, ws.next_folder_id)
            }
            None => (
                Self::seed_hosts(),
                Self::seed_folders(),
                100,
                1002,
            ),
        };
        let mut main = MainState {
            hosts,
            folders,
            host_filter: String::new(),
            host_filter_edit: TextEdit::new(""),
            tabs: Vec::new(),
            active_tab: None,
            sftp: SftpState::default(),
            transfers: Vec::new(),
            theme: settings.theme,
            density: settings.density,
            sidebar_open: true,
            selected_host: None,
            next_folder_id,
            drag_target: None,
        };
        Self::sync_main_appearance_from(&settings, &mut main);
        Self {
            main,
            settings,
            new_conn: None,
            prompt: None,
            settings_open: false,
            palette: PaletteState::default(),
            menus: (0..5).map(|_| MenuState::new()).collect(),
            toasts: ToastHost::new(),
            close_hover: false,
            open_menu: None,
            search_open: false,
            search_edit: TextEdit::new(""),
            term_viewport_cells: (DEFAULT_COLS, DEFAULT_LINES),
            now: 0.0,
            terminal_focused: true,
            next_host_id,
            next_tab_id: 1,
            next_transfer_id: 1,
            waker_slot: Arc::new(Mutex::new(None)),
        }
    }

    pub fn seed_hosts() -> Vec<HostEntry> {
        vec![
            HostEntry {
                id: 1,
                name: "prod-web-01".into(),
                host: "10.0.12.21".into(),
                port: 22,
                username: "deploy".into(),
                auth: AuthMethod::PrivateKey,
                password: String::new(),
                key_path: format!(
                    "{}/.ssh/id_ed25519",
                    std::env::var("HOME").unwrap_or_default()
                ),
                key_passphrase: String::new(),
                favorite: true,
                recent: false,
                status: HostStatus::Disconnected,
                open_tab: None,
                folder_id: None,
                jump: None,
                keepalive: true,
                accept_unknown_host: true,
                startup_command: String::new(),
                proxy: None,
                port_forwards: Vec::new(),
            },
            HostEntry {
                id: 2,
                name: "gpu-box".into(),
                host: "192.168.1.80".into(),
                port: 22,
                username: "alex".into(),
                auth: AuthMethod::Agent,
                password: String::new(),
                key_path: String::new(),
                key_passphrase: String::new(),
                favorite: true,
                recent: false,
                status: HostStatus::Connecting,
                open_tab: None,
                folder_id: None,
                jump: None,
                keepalive: true,
                accept_unknown_host: true,
                startup_command: String::new(),
                proxy: None,
                port_forwards: Vec::new(),
            },
            HostEntry {
                id: 3,
                name: "local-sshd (test)".into(),
                host: "127.0.0.1".into(),
                port: 12222,
                username: "alex".into(),
                auth: AuthMethod::PrivateKey,
                password: String::new(),
                key_path: "/tmp/zzzterm-sshd/client_key".into(),
                key_passphrase: String::new(),
                favorite: false,
                recent: true,
                status: HostStatus::Connected,
                open_tab: None,
                folder_id: None,
                jump: None,
                keepalive: true,
                accept_unknown_host: true,
                startup_command: String::new(),
                proxy: None,
                port_forwards: Vec::new(),
            },
            HostEntry {
                id: 4,
                name: "staging-db".into(),
                host: "172.16.4.9".into(),
                port: 22,
                username: "root".into(),
                auth: AuthMethod::Password,
                password: String::new(),
                key_path: String::new(),
                key_passphrase: String::new(),
                favorite: false,
                recent: true,
                status: HostStatus::Disconnected,
                open_tab: None,
                folder_id: None,
                jump: None,
                keepalive: true,
                accept_unknown_host: true,
                startup_command: String::new(),
                proxy: None,
                port_forwards: Vec::new(),
            },
        ]
    }

    /// Seed default folders for the sidebar tree.
    pub fn seed_folders() -> Vec<FolderEntry> {
        vec![
            FolderEntry {
                id: 1000,
                name: "生产环境".into(),
                parent_id: None,
                expanded: true,
            },
            FolderEntry {
                id: 1001,
                name: "开发环境".into(),
                parent_id: None,
                expanded: true,
            },
        ]
    }

    /// Returns hosts assigned to a given folder (None = root level).
    pub fn hosts_in_folder(hosts: &[HostEntry], folder_id: Option<HostId>) -> Vec<&HostEntry> {
        hosts
            .iter()
            .filter(|h| h.folder_id == folder_id)
            .collect()
    }

    /// Returns sub-folders of a given folder (None = root level).
    pub fn sub_folders(folders: &[FolderEntry], parent_id: Option<HostId>) -> Vec<&FolderEntry> {
        folders
            .iter()
            .filter(|f| f.parent_id == parent_id)
            .collect()
    }

    /// Recursively builds a flat list of `(node, depth)` entries for rendering the sidebar tree.
    /// When `filter` is `Some(q)`, only hosts matching `q` (case-insensitive on name/host/username)
    /// and folders containing matching descendants are included; such folders are auto-expanded.
    /// Only expanded folders' children are included when no filter is active.
    pub fn build_sidebar_tree(
        folders: &[FolderEntry],
        hosts: &[HostEntry],
        filter: Option<&str>,
    ) -> Vec<(SidebarTreeNode, usize)> {
        let q = filter.map(|s| s.trim().to_lowercase());
        let mut entries: Vec<(SidebarTreeNode, usize)> = Vec::new();

        let host_matches = |h: &HostEntry| {
            q.as_ref().is_none_or(|q| {
                h.name.to_lowercase().contains(q)
                    || h.host.to_lowercase().contains(q)
                    || h.username.to_lowercase().contains(q)
            })
        };

        // Root-level folders first, then root-level hosts.
        for folder in Self::sub_folders(folders, None) {
            let children_match = Self::folder_matches_filter(folder.id, folders, hosts, &q);
            if q.is_some() && !children_match {
                continue;
            }
            entries.push((SidebarTreeNode::Folder(folder.id), 0));
            let expanded = folder.expanded || q.is_some();
            if expanded {
                Self::append_folder_children(
                    folder.id, folders, hosts, 1, &q, &mut entries,
                );
            }
        }
        for host in Self::hosts_in_folder(hosts, None) {
            if q.as_ref().is_none_or(|_| host_matches(host)) {
                entries.push((SidebarTreeNode::Host(host.id), 0));
            }
        }

        entries
    }

    /// Returns true if any descendant (host or sub-folder with matching hosts) matches the filter.
    fn folder_matches_filter(
        folder_id: HostId,
        folders: &[FolderEntry],
        hosts: &[HostEntry],
        q: &Option<String>,
    ) -> bool {
        let Some(q_str) = q else {
            return true;
        };
        // Any direct host matches?
        if Self::hosts_in_folder(hosts, Some(folder_id))
            .iter()
            .any(|h| h.name.to_lowercase().contains(q_str) || h.host.to_lowercase().contains(q_str) || h.username.to_lowercase().contains(q_str))
        {
            return true;
        }
        // Any sub-folder matches recursively?
        Self::sub_folders(folders, Some(folder_id))
            .iter()
            .any(|f| Self::folder_matches_filter(f.id, folders, hosts, q))
    }

    fn append_folder_children(
        folder_id: HostId,
        folders: &[FolderEntry],
        hosts: &[HostEntry],
        depth: usize,
        q: &Option<String>,
        entries: &mut Vec<(SidebarTreeNode, usize)>,
    ) {
        for sub in Self::sub_folders(folders, Some(folder_id)) {
            let children_match = q.as_ref().is_none_or(|_| Self::folder_matches_filter(sub.id, folders, hosts, q));
            if q.is_some() && !children_match {
                continue;
            }
            entries.push((SidebarTreeNode::Folder(sub.id), depth));
            let expanded = sub.expanded || q.is_some();
            if expanded {
                Self::append_folder_children(
                    sub.id, folders, hosts, depth + 1, q, entries,
                );
            }
        }
        for host in Self::hosts_in_folder(hosts, Some(folder_id)) {
            if q.as_ref().is_none_or(|q| {
                host.name.to_lowercase().contains(q)
                    || host.host.to_lowercase().contains(q)
                    || host.username.to_lowercase().contains(q)
            }) {
                entries.push((SidebarTreeNode::Host(host.id), depth));
            }
        }
    }

    /// Check whether a folder has any children (sub-folders or hosts).
    pub fn folder_has_children(
        folder_id: HostId,
        folders: &[FolderEntry],
        hosts: &[HostEntry],
    ) -> bool {
        !Self::sub_folders(folders, Some(folder_id)).is_empty()
            || !Self::hosts_in_folder(hosts, Some(folder_id)).is_empty()
    }

    pub fn system_dark(&self) -> bool {
        self.theme_is_dark()
    }

    pub fn theme_is_dark(&self) -> bool {
        self.main.theme.dark_override().unwrap_or(true)
    }

    pub fn sync_appearance(&mut self) {
        Self::sync_main_appearance_from(&self.settings, &mut self.main);
    }

    fn sync_main_appearance_from(settings: &SettingsState, main: &mut MainState) {
        main.theme = settings.theme;
        main.density = settings.density;
        let dark = main.theme.dark_override().unwrap_or(true);
        let palette = theme::Palette::resolve(settings.theme, settings.color_scheme, dark);
        let selection_bg = palette.accent.alpha(0.28);
        for tab in &mut main.tabs {
            apply_term_style(&mut tab.term, settings, &palette);
            if let Some(right) = &mut tab.term_right {
                apply_term_style(right, settings, &palette);
            }
            if tab.sel_all {
                tab.term.set_selection_highlight(Some(selection_bg));
                if let Some(right) = &mut tab.term_right {
                    right.set_selection_highlight(Some(selection_bg));
                }
            }
        }
    }

    pub fn active_tab(&self) -> Option<&TabState> {
        let id = self.main.active_tab?;
        self.main.tabs.iter().find(|t| t.id == id)
    }

    /// Palette resolved for terminal colors (System mode falls back to dark for terminals).
    fn resolve_palette(&self) -> theme::Palette {
        let dark = self.main.theme.dark_override().unwrap_or(true);
        theme::Palette::resolve(self.main.theme, self.settings.color_scheme, dark)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut TabState> {
        let id = self.main.active_tab?;
        self.main.tabs.iter_mut().find(|t| t.id == id)
    }

    /// Starts a search on the active tab (empty query clears the search).
    pub fn search_active(&mut self, query: String) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if query.is_empty() {
            tab.clear_search();
        } else {
            tab.start_search(query);
        }
    }

    /// Moves the active tab's search to the next/previous match.
    pub fn search_step(&mut self, forward: bool) -> bool {
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        if forward {
            tab.find_next()
        } else {
            tab.find_previous()
        }
    }

    /// Clears the active tab's search query and highlights.
    pub fn clear_active_search(&mut self) {
        if let Some(tab) = self.active_tab_mut() {
            tab.clear_search();
        }
    }

    pub fn open_new_connection(&mut self) {
        if self.settings_open || self.new_conn.is_some() || self.prompt.is_some() {
            return;
        }
        self.palette.close();
        let mut form = NewConnectionForm::new();
        form.accept_unknown_host = !self.settings.strict_host_key;
        form.keepalive = self.settings.keepalive;
        self.new_conn = Some(form);
    }

    /// Opens the connection editor pre-filled with an existing host.
    pub fn open_edit_connection(&mut self, host_id: HostId) {
        if self.settings_open || self.prompt.is_some() {
            return;
        }
        let Some(host) = self.main.hosts.iter().find(|h| h.id == host_id) else {
            return;
        };
        self.palette.close();
        self.new_conn = Some(NewConnectionForm::from_host(host));
    }

    pub fn open_settings(&mut self) {
        if self.new_conn.is_some() || self.settings_open || self.prompt.is_some() {
            return;
        }
        self.palette.close();
        self.settings_open = true;
        // Initialize terminal edit fields with current values
        self.settings.font_size_edit = TextEdit::new(format!("{:.1}", self.settings.font_size));
        self.settings.scrollback_edit = TextEdit::new(self.settings.scrollback_lines.to_string());
        self.settings.font_family_edit = TextEdit::new(self.settings.font_family.clone());
        self.settings.encoding_edit = TextEdit::new(self.settings.encoding.clone());
    }

    pub fn close_active_tab(&mut self) {
        if let Some(id) = self.main.active_tab {
            self.close_tab(id);
        }
    }

    pub fn close_tab(&mut self, id: TabId) {
        let Some(pos) = self.main.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let tab = self.main.tabs.remove(pos);
        tab.term.disconnect();
        for host in &mut self.main.hosts {
            if host.open_tab == Some(id) {
                host.open_tab = None;
                host.status = HostStatus::Disconnected;
            }
        }
        if self.main.active_tab == Some(id) {
            if self.main.tabs.is_empty() {
                self.main.active_tab = None;
            } else {
                let next = pos.min(self.main.tabs.len() - 1);
                self.main.active_tab = Some(self.main.tabs[next].id);
            }
        }
    }

    pub fn select_tab(&mut self, id: TabId) {
        if self.main.tabs.iter().any(|t| t.id == id) {
            self.main.active_tab = Some(id);
        }
    }

    /// Sidebar single click (`host.select(id)`): only selects/highlights the host in the sidebar;
    /// never opens a tab or initiates an SSH connection. Double-click calls `connect_host`.
    pub fn select_host(&mut self, host_id: HostId) {
        if self.main.hosts.iter().any(|h| h.id == host_id) {
            self.main.selected_host = Some(host_id);
        }
    }

    /// Toggle a folder's expanded/collapsed state.
    pub fn toggle_folder(&mut self, folder_id: HostId) {
        if let Some(f) = self.main.folders.iter_mut().find(|f| f.id == folder_id) {
            f.expanded = !f.expanded;
            self.persist_workspace_quiet();
        }
    }

    /// Writes hosts, folders and id counters to the workspace file.
    pub fn persist_workspace(&self) -> Result<(), String> {
        let data = crate::store::WorkspaceData {
            hosts: self.main.hosts.clone(),
            folders: self.main.folders.clone(),
            next_host_id: self.next_host_id,
            next_folder_id: self.main.next_folder_id,
        };
        crate::store::save_workspace(&data)
    }

    fn persist_workspace_quiet(&self) {
        if let Err(e) = self.persist_workspace() {
            eprintln!("[zzzterm] workspace persist failed: {e}");
        }
    }

    /// Opens the folder-name prompt to create a folder (at root or under `parent_id`).
    pub fn open_new_folder(&mut self, parent_id: Option<HostId>) {
        if self.settings_open || self.new_conn.is_some() || self.prompt.is_some() {
            return;
        }
        if let Some(pid) = parent_id
            && !self.main.folders.iter().any(|f| f.id == pid)
        {
            return;
        }
        self.palette.close();
        self.prompt = Some(PromptDialog {
            title: if parent_id.is_some() {
                "新建子文件夹".to_string()
            } else {
                "新建文件夹".to_string()
            },
            placeholder: "文件夹名称".to_string(),
            edit: TextEdit::new(""),
            action: PromptAction::NewFolder { parent_id },
            error: None,
        });
    }

    /// Opens the rename prompt for an existing folder.
    pub fn open_rename_folder(&mut self, folder_id: HostId) {
        if self.settings_open || self.new_conn.is_some() || self.prompt.is_some() {
            return;
        }
        let Some(folder) = self.main.folders.iter().find(|f| f.id == folder_id) else {
            return;
        };
        let current = folder.name.clone();
        self.palette.close();
        self.prompt = Some(PromptDialog {
            title: "重命名文件夹".to_string(),
            placeholder: "文件夹名称".to_string(),
            edit: TextEdit::new(current),
            action: PromptAction::RenameFolder { folder_id },
            error: None,
        });
    }

    pub fn cancel_prompt(&mut self) {
        self.prompt = None;
    }

    /// Validates and applies the active folder prompt. Returns `false` if validation failed.
    pub fn confirm_prompt(&mut self) -> bool {
        let Some(mut prompt) = self.prompt.take() else {
            return false;
        };
        let name = prompt.edit.text.trim().to_string();
        if name.is_empty() {
            prompt.error = Some("名称不能为空".to_string());
            self.prompt = Some(prompt);
            return false;
        }
        match prompt.action {
            PromptAction::NewFolder { parent_id } => {
                if let Some(pid) = parent_id
                    && !self.main.folders.iter().any(|f| f.id == pid)
                {
                    prompt.error = Some("父文件夹不存在".to_string());
                    self.prompt = Some(prompt);
                    return false;
                }
                let id = self.main.next_folder_id;
                self.main.next_folder_id += 1;
                self.main.folders.push(FolderEntry {
                    id,
                    name,
                    parent_id,
                    expanded: true,
                });
                if let Some(pid) = parent_id
                    && let Some(parent) = self.main.folders.iter_mut().find(|f| f.id == pid)
                {
                    parent.expanded = true;
                }
            }
            PromptAction::RenameFolder { folder_id } => {
                if let Some(f) = self.main.folders.iter_mut().find(|f| f.id == folder_id) {
                    f.name = name;
                }
            }
        }
        self.persist_workspace_quiet();
        true
    }

    /// Remove a host from the sidebar (and close its tab if open).
    pub fn delete_host(&mut self, host_id: HostId) {
        if let Some(pos) = self.main.hosts.iter().position(|h| h.id == host_id) {
            let host = self.main.hosts.remove(pos);
            if let Some(tab_id) = host.open_tab {
                self.close_tab(tab_id);
            }
            if self.main.selected_host == Some(host_id) {
                self.main.selected_host = None;
            }
            self.persist_workspace_quiet();
        }
    }

    /// Rename a folder.
    pub fn rename_folder(&mut self, folder_id: HostId, new_name: &str) {
        if let Some(f) = self.main.folders.iter_mut().find(|f| f.id == folder_id) {
            f.name = new_name.to_string();
            self.persist_workspace_quiet();
        }
    }

    /// Delete a folder and all its sub-folders. Hosts inside are moved to root level.
    pub fn delete_folder(&mut self, folder_id: HostId) {
        // Collect all descendant folder IDs (including self)
        let mut to_delete = Vec::new();
        Self::collect_folder_descendants(folder_id, &self.main.folders, &mut to_delete);

        // Remove those folders
        self.main.folders.retain(|f| !to_delete.contains(&f.id));

        // Move hosts in deleted folders to root
        for h in &mut self.main.hosts {
            if to_delete.contains(&h.folder_id.unwrap_or_default()) {
                h.folder_id = None;
            }
        }

        if self.main.selected_host.is_none_or(|h| {
            self.main.hosts.iter().all(|x| x.id != h)
        }) {
            self.main.selected_host = None;
        }
        self.persist_workspace_quiet();
    }

    /// Recursively collect a folder and all its descendants.
    fn collect_folder_descendants(
        folder_id: HostId,
        folders: &[FolderEntry],
        out: &mut Vec<HostId>,
    ) {
        out.push(folder_id);
        for f in Self::sub_folders(folders, Some(folder_id)) {
            Self::collect_folder_descendants(f.id, folders, out);
        }
    }

    /// Move a host into a folder (folder_id = None means root level).
    pub fn move_host_to_folder(&mut self, host_id: HostId, folder_id: Option<HostId>) {
        // Prevent moving a host into itself (not applicable, but guard against cycles for folders)
        if let Some(fid) = folder_id {
            // Don't allow moving a host into a folder that doesn't exist
            if !self.main.folders.iter().any(|f| f.id == fid) {
                return;
            }
        }
        if let Some(h) = self.main.hosts.iter_mut().find(|h| h.id == host_id) {
            h.folder_id = folder_id;
            self.persist_workspace_quiet();
        }
    }

    /// Move a folder under another folder (target = None means root level).
    /// Prevents cycles: a folder cannot be moved into its own descendant.
    pub fn move_folder(&mut self, folder_id: HostId, target: Option<HostId>) {
        if target == Some(folder_id) {
            return;
        }
        // Prevent moving a folder into its own descendant (cycle)
        if let Some(tid) = target {
            let mut descendants: Vec<HostId> = Vec::new();
            Self::collect_folder_descendants(tid, &self.main.folders, &mut descendants);
            if descendants.contains(&folder_id) {
                return;
            }
            // Target folder must exist
            if !self.main.folders.iter().any(|f| f.id == tid) {
                return;
            }
        }
        if let Some(f) = self.main.folders.iter_mut().find(|f| f.id == folder_id) {
            f.parent_id = target;
            self.persist_workspace_quiet();
        }
    }

    /// Set the current drag-over hover target for sidebar feedback.
    pub fn set_drag_target(&mut self, target: Option<DragTarget>) {
        self.main.drag_target = target;
    }

    /// Clear the drag-over hover target.
    pub fn clear_drag_target(&mut self) {
        self.main.drag_target = None;
    }

    /// Move a host to just before another host within the same folder (or root).
    /// If the target host is in a different folder, the source host is moved to that folder.
    pub fn reorder_host_before(&mut self, src_id: HostId, target_id: HostId) {
        // Find source host index and its folder
        let src_idx = self.main.hosts.iter().position(|h| h.id == src_id);
        let target_idx = self.main.hosts.iter().position(|h| h.id == target_id);
        let (src_idx, target_idx) = match (src_idx, target_idx) {
            (Some(s), Some(t)) => (s, t),
            _ => return,
        };

        // If same folder (or both root), just reorder within the Vec
        let src_folder = self.main.hosts[src_idx].folder_id;
        let target_folder = self.main.hosts[target_idx].folder_id;
        if src_folder == target_folder {
            // Remove source and re-insert before target
            let host = self.main.hosts.remove(src_idx);
            // Adjust target index if source was before target
            let insert_idx = if src_idx < target_idx { target_idx - 1 } else { target_idx };
            self.main.hosts.insert(insert_idx, host);
            self.persist_workspace_quiet();
        } else {
            // Different folders: move source to target's folder
            self.move_host_to_folder(src_id, target_folder);
        }
    }

    /// Explicit open action (command palette "跳转主机"): switches to an open tab for this host
    /// if present, otherwise connects in a new tab.
    pub fn open_host(&mut self, host_id: HostId) {
        if let Some(tab_id) = self
            .main
            .hosts
            .iter()
            .find(|h| h.id == host_id)
            .and_then(|h| h.open_tab)
            && self.main.tabs.iter().any(|t| t.id == tab_id)
        {
            self.main.active_tab = Some(tab_id);
            self.main.selected_host = Some(host_id);
            return;
        }
        self.connect_host(host_id);
    }

    pub fn connect_host(&mut self, host_id: HostId) {
        let Some(host_idx) = self.main.hosts.iter().position(|h| h.id == host_id) else {
            return;
        };
        self.main.selected_host = Some(host_id);
        let (cols, lines) = self.term_viewport_cells;
        let target = self.main.hosts[host_idx].to_target(cols, lines);
        let label = format!("{}@{}:{}", target.username, target.host, target.port);
        let title = self.main.hosts[host_idx].name.clone();
        let username_host = format!(
            "{}@{}",
            self.main.hosts[host_idx].username, self.main.hosts[host_idx].host
        );
        let id = self.push_ssh_tab(target.clone(), title, label, username_host, Some(target));
        self.main.hosts[host_idx].open_tab = Some(id);
        self.main.hosts[host_idx].status = HostStatus::Connecting;
    }

    fn push_ssh_tab(
        &mut self,
        target: SshTarget,
        title: String,
        target_label: String,
        username_host: String,
        source_target: Option<SshTarget>,
    ) -> TabId {
        let palette = self.resolve_palette();
        let cols = target.cols as u16;
        let lines = target.rows as u16;
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut term = TermHandle::ssh(
            target,
            palette.text,
            palette.bg,
            &self.settings.font_family,
            self.settings.scrollback_lines,
            &self.waker_slot,
        );
        apply_term_style(&mut term, &self.settings, &palette);
        let tab = TabState {
            id,
            title,
            conn: ConnectionStatus::Connecting,
            term,
            term_right: None,
            conn_right: None,
            sftp: TabSftpState::default(),
            sftp_enabled: self.main.sftp.open,
            split: false,
            focus_right: false,
            cols,
            lines,
            zmodem: ZmodemState::Idle,
            zmodem_detail: String::new(),
            zmodem_speed: String::new(),
            zmodem_notice: None,
            zm_cfg_sent: None,
            target_label,
            username_host,
            source_target,
            sel_all: false,
            search_query: None,
            search_matches: Vec::new(),
            search_current: 0,
            triggers: crate::trigger::TriggerEngine::default(),
        };
        self.main.tabs.push(tab);
        self.main.active_tab = Some(id);
        self.terminal_focused = true;
        id
    }

    /// Opens a local/offline terminal tab pre-fed with bytes (no SSH spawned). Used for previews,
    /// deterministic scenes and VT-level tests.
    pub fn open_offline_tab(&mut self, title: &str, target_label: &str, feed: &[u8]) -> TabId {
        let palette = self.resolve_palette();
        let (cols, lines) = self.term_viewport_cells;
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut term = TermHandle::offline(
            cols,
            lines,
            palette.text,
            palette.bg,
            &self.settings.font_family,
            self.settings.scrollback_lines,
        );
        apply_term_style(&mut term, &self.settings, &palette);
        term.feed(feed);
        let username_host = target_label
            .split(':')
            .next()
            .unwrap_or(target_label)
            .to_string();
        self.main.tabs.push(TabState {
            id,
            title: title.to_string(),
            conn: ConnectionStatus::Disconnected,
            term,
            term_right: None,
            conn_right: None,
            sftp: TabSftpState::default(),
            sftp_enabled: self.main.sftp.open,
            split: false,
            focus_right: false,
            cols,
            lines,
            zmodem: ZmodemState::Idle,
            zmodem_detail: String::new(),
            zmodem_speed: String::new(),
            zmodem_notice: None,
            zm_cfg_sent: None,
            target_label: target_label.to_string(),
            username_host,
            source_target: None,
            sel_all: false,
            search_query: None,
            search_matches: Vec::new(),
            search_current: 0,
            triggers: crate::trigger::TriggerEngine::default(),
        });
        self.main.active_tab = Some(id);
        id
    }

    /// Opens a local shell tab (PowerShell/cmd on Windows, bash/zsh on Unix).
    pub fn open_local_shell_tab(&mut self) -> Result<TabId, String> {
        let palette = self.resolve_palette();
        let (cols, lines) = self.term_viewport_cells;
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut term = TermHandle::local_shell(
            cols,
            lines,
            palette.text,
            palette.bg,
            &self.settings.font_family,
            self.settings.scrollback_lines,
        )?;
        apply_term_style(&mut term, &self.settings, &palette);
        let username_host = "local".to_string();
        self.main.tabs.push(TabState {
            id,
            title: "本地终端".to_string(),
            conn: ConnectionStatus::Connected,
            term,
            term_right: None,
            conn_right: None,
            sftp: TabSftpState::default(),
            sftp_enabled: false,
            split: false,
            focus_right: false,
            cols,
            lines,
            zmodem: ZmodemState::Idle,
            zmodem_detail: String::new(),
            zmodem_speed: String::new(),
            zmodem_notice: None,
            zm_cfg_sent: None,
            target_label: "本地终端".to_string(),
            username_host,
            source_target: None,
            sel_all: false,
            search_query: None,
            search_matches: Vec::new(),
            search_current: 0,
            triggers: crate::trigger::TriggerEngine::default(),
        });
        self.main.active_tab = Some(id);
        self.terminal_focused = true;
        Ok(id)
    }

    /// For offline tabs, duplicates as another offline tab with the same title.
    pub fn duplicate_tab(&mut self, tab_id: TabId) -> Option<TabId> {
        let idx = self.main.tabs.iter().position(|t| t.id == tab_id)?;
        let title = self.main.tabs[idx].title.clone();
        let label = self.main.tabs[idx].target_label.clone();
        let user_host = self.main.tabs[idx].username_host.clone();
        if let Some(base_target) = &self.main.tabs[idx].source_target {
            let (cols, lines) = self.term_viewport_cells;
            let mut target = base_target.clone();
            target.cols = cols as u32;
            target.rows = lines as u32;
            let new_id = self.push_ssh_tab(target.clone(), title, label, user_host, Some(target));
            Some(new_id)
        } else {
            Some(self.open_offline_tab(&title, &label, b""))
        }
    }

    /// "复制会话": opens an additional PTY+shell channel on the source tab's existing
    /// authenticated SSH session (same TCP connection and bastion tunnel), with its own
    /// terminal, SFTP channel loop and independent event channel. Falls back to `duplicate_tab`
    /// if the source session has not finished authenticating yet.
    pub fn clone_tab_via_channel(&mut self, tab_id: TabId) -> TabId {
        let (cols, lines) = self.term_viewport_cells;
        if let Some(idx) = self.main.tabs.iter().position(|t| t.id == tab_id)
            && let Some(session) = self.main.tabs[idx].term.session.as_ref()
            && let Some(new_session) =
                crate::transport::spawn_channel_clone(session, cols as u32, lines as u32)
        {
            let title = self.main.tabs[idx].title.clone();
            let label = self.main.tabs[idx].target_label.clone();
            let user_host = self.main.tabs[idx].username_host.clone();
            let palette = self.resolve_palette();
            let id = self.next_tab_id;
            self.next_tab_id += 1;
            let mut term = TermHandle::from_session(
                new_session,
                cols,
                lines,
                palette.text,
                palette.bg,
                &self.settings.font_family,
                self.settings.scrollback_lines,
                &self.waker_slot,
            );
            apply_term_style(&mut term, &self.settings, &palette);
            self.main.tabs.push(TabState {
                id,
                title,
                conn: ConnectionStatus::Connecting,
                term,
                term_right: None,
                conn_right: None,
                sftp: TabSftpState::default(),
                sftp_enabled: self.main.sftp.open,
                split: false,
                focus_right: false,
                cols,
                lines,
                zmodem: ZmodemState::Idle,
                zmodem_detail: String::new(),
                zmodem_speed: String::new(),
                zmodem_notice: None,
                zm_cfg_sent: None,
                target_label: label,
                username_host: user_host,
                source_target: self.main.tabs[idx].source_target.clone(),
                sel_all: false,
                search_query: None,
                search_matches: Vec::new(),
                search_current: 0,
                triggers: crate::trigger::TriggerEngine::default(),
            });
            self.main.active_tab = Some(id);
            self.terminal_focused = true;
            return id;
        }
        self.duplicate_tab(tab_id).unwrap_or(tab_id)
    }

    pub fn close_other_tabs(&mut self, keep_id: TabId) {
        let others: Vec<TabId> = self
            .main
            .tabs
            .iter()
            .filter(|t| t.id != keep_id)
            .map(|t| t.id)
            .collect();
        for id in others {
            self.close_tab(id);
        }
        self.main.active_tab = Some(keep_id);
    }

    /// Splits the active tab into two panes: the right pane gets an independent SSH
    /// channel cloned from the left pane's session. Falls back to no-op if the session
    /// cannot be cloned (e.g. not yet connected or offline tab).
    pub fn split_active_tab(&mut self) {
        let Some(tab_idx) = self.main.active_tab.and_then(|id| {
            self.main.tabs.iter().position(|t| t.id == id)
        }) else {
            return;
        };
        let (cols, lines) = self.term_viewport_cells;
        if self.main.tabs[tab_idx].split {
            // Already split; toggle off and restore the left pane to the full viewport.
            self.main.tabs[tab_idx].split = false;
            self.main.tabs[tab_idx].focus_right = false;
            self.main.tabs[tab_idx].term_right = None;
            self.main.tabs[tab_idx].conn_right = None;
            self.main.tabs[tab_idx].cols = cols;
            self.main.tabs[tab_idx].lines = lines;
            self.main.tabs[tab_idx].term.resize(cols, lines);
            return;
        }
        let has_session = self.main.tabs[tab_idx].term.session.is_some();
        if !has_session {
            return;
        }
        let session = self.main.tabs[tab_idx].term.session.as_ref().unwrap();
        if let Some(new_session) =
            crate::transport::spawn_channel_clone(session, cols as u32, lines as u32)
        {
            let palette = self.resolve_palette();
            let mut right_term = TermHandle::from_session(
                new_session,
                cols,
                lines,
                palette.text,
                palette.bg,
                &self.settings.font_family,
                self.settings.scrollback_lines,
                &self.waker_slot,
            );
            apply_term_style(&mut right_term, &self.settings, &palette);
            self.main.tabs[tab_idx].term_right = Some(right_term);
            self.main.tabs[tab_idx].conn_right = Some(ConnectionStatus::Connecting);
            self.main.tabs[tab_idx].split = true;
            self.main.tabs[tab_idx].focus_right = false;
        }
    }

    pub fn selection_bg_color(&self) -> Color {
        self.resolve_palette()
            .accent
            .alpha(0.28)
    }

    pub fn select_all_tab(&mut self, tab_id: TabId) -> bool {
        let sel = self.selection_bg_color();
        if let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.sel_all = true;
            tab.focused_term_mut().set_selection_highlight(Some(sel));
            return true;
        }
        false
    }

    pub fn clear_selection_tab(&mut self, tab_id: TabId) {
        if let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.sel_all = false;
            tab.term.clear_selection();
            if let Some(right) = &mut tab.term_right {
                right.clear_selection();
            }
        }
    }

    /// Copies selected text on the given tab into the OS clipboard. Returns the copied text
    /// (empty string when nothing is selected). Supports both select-all and mouse selections.
    pub fn copy_tab_selection(&mut self, tab_id: TabId, tx: &mut Tx) -> String {
        let text = self
            .main
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| {
                if t.sel_all {
                    Some(
                        t.focused_term()
                            .text_lines
                            .join("\n")
                            .trim_matches('\n')
                            .to_string(),
                    )
                } else {
                    t.focused_term().selection_text()
                }
            })
            .filter(|s| !s.is_empty());
        match text {
            Some(s) => {
                tx.copy(s.clone());
                s
            }
            None => String::new(),
        }
    }

    pub fn paste_text_into_tab(&mut self, tab_id: TabId, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.sel_all = false;
            tab.term.clear_selection();
            if let Some(right) = &mut tab.term_right {
                right.clear_selection();
            }
            let term = tab.focused_term_mut();
            term.scroll_to_bottom();
            term.send_input(text.as_bytes().to_vec());
        }
    }

    /// Sends keyboard/input bytes to the active tab's focused pane, clearing any selection and
    /// returning the viewport to the live prompt first.
    pub fn send_active_input(&mut self, bytes: Vec<u8>) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let has_sel = tab.sel_all || tab.focused_term().has_pointer_selection();
        if has_sel {
            tab.sel_all = false;
            tab.term.clear_selection();
            if let Some(right) = &mut tab.term_right {
                right.clear_selection();
            }
        }
        let term = tab.focused_term_mut();
        term.scroll_to_bottom();
        term.send_input(bytes);
    }

    /// Begins a pointer selection in a pane of the given tab (row/col are viewport cells).
    pub fn begin_terminal_selection(
        &mut self,
        tab_id: TabId,
        right: bool,
        row: u16,
        col: u16,
    ) {
        let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return;
        };
        tab.set_focus_right(right);
        tab.sel_all = false;
        tab.term.clear_selection();
        if let Some(other) = &mut tab.term_right {
            other.clear_selection();
        }
        let term = if right {
            tab.term_right.as_mut()
        } else {
            Some(&mut tab.term)
        };
        if let Some(term) = term {
            term.begin_pointer_selection(row, col);
        }
    }

    pub fn update_terminal_selection(
        &mut self,
        tab_id: TabId,
        right: bool,
        row: u16,
        col: u16,
    ) -> bool {
        let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        let term = if right {
            tab.term_right.as_mut()
        } else {
            Some(&mut tab.term)
        };
        term.is_some_and(|t| t.update_pointer_selection(row, col))
    }

    pub fn finish_terminal_selection(
        &mut self,
        tab_id: TabId,
        right: bool,
        row: u16,
        col: u16,
    ) -> bool {
        let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        let term = if right {
            tab.term_right.as_mut()
        } else {
            Some(&mut tab.term)
        };
        term.is_some_and(|t| t.finish_pointer_selection(row, col))
    }

    /// Scrolls one pane's viewport history (positive = older lines).
    pub fn scroll_pane(&mut self, tab_id: TabId, right: bool, delta: i32) -> bool {
        let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        let term = if right {
            tab.term_right.as_mut()
        } else {
            Some(&mut tab.term)
        };
        term.is_some_and(|t| t.scroll_lines(delta))
    }

    /// Switches keyboard focus between left/right panes of the active split tab.
    pub fn toggle_split_focus(&mut self) -> bool {
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        if !tab.split || tab.term_right.is_none() {
            return false;
        }
        let new_right = !tab.focus_right;
        tab.set_focus_right(new_right);
        if let Some(q) = tab.search_query.clone() {
            tab.start_search(q);
        }
        true
    }

    /// Reads the OS clipboard asynchronously via Rune and pastes into the given tab's PTY.
    pub fn paste_clipboard_into_tab(&mut self, tab_id: TabId, tx: &mut Tx) {
        tx.read_clipboard(move |s: &mut AppState, content, _tx| {
            let text = content.text();
            s.paste_text_into_tab(tab_id, text);
        });
    }

    /// Updates terminal character dimensions (from window/panel layout) for all non-split tabs,
    /// resizing both the local VT emulator and the remote PTY (`window-change`).
    pub fn apply_viewport_cells(&mut self, cols: u16, lines: u16) -> bool {
        let cols = cols.clamp(20, 500);
        let lines = lines.clamp(5, 200);
        let mut changed = self.term_viewport_cells != (cols, lines);
        self.term_viewport_cells = (cols, lines);
        for tab in &mut self.main.tabs {
            if tab.split {
                continue;
            }
            if tab.cols != cols
                || tab.lines != lines
                || tab.term.vt.cols() != cols
                || tab.term.vt.lines() != lines
            {
                tab.cols = cols;
                tab.lines = lines;
                tab.term.resize(cols, lines);
                changed = true;
            }
        }
        changed
    }

    /// Resizes one pane of a split tab to its measured pane size.
    pub fn apply_split_pane_cells(
        &mut self,
        tab_id: TabId,
        right: bool,
        cols: u16,
        lines: u16,
    ) -> bool {
        let cols = cols.clamp(20, 500);
        let lines = lines.clamp(5, 200);
        let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        if right {
            let Some(term) = tab.term_right.as_mut() else {
                return false;
            };
            if term.vt.cols() == cols && term.vt.lines() == lines {
                return false;
            }
            term.resize(cols, lines);
            true
        } else {
            if tab.cols == cols
                && tab.lines == lines
                && tab.term.vt.cols() == cols
                && tab.term.vt.lines() == lines
            {
                return false;
            }
            tab.cols = cols;
            tab.lines = lines;
            tab.term.resize(cols, lines);
            true
        }
    }

    pub fn validate_and_build_host(&mut self) -> Option<HostEntry> {
        let editing = self.new_conn.as_ref()?.editing;
        let form = self.new_conn.as_mut()?;
        if !form.validate() {
            return None;
        }
        let id = match editing {
            Some(id) => id,
            None => {
                let id = self.next_host_id;
                self.next_host_id += 1;
                id
            }
        };
        form.to_host_entry(id)
    }

    pub fn save_new_connection(&mut self, connect: bool) -> bool {
        let editing = self.new_conn.as_ref().and_then(|f| f.editing);
        let Some(host) = self.validate_and_build_host() else {
            return false;
        };
        let host_id = host.id;
        if let Some(id) = editing {
            if let Some(existing) = self.main.hosts.iter_mut().find(|h| h.id == id) {
                let folder_id = existing.folder_id;
                let favorite = existing.favorite;
                let recent = existing.recent;
                let status = existing.status;
                let open_tab = existing.open_tab;
                *existing = HostEntry {
                    folder_id,
                    favorite,
                    recent,
                    status,
                    open_tab,
                    ..host
                };
            } else {
                self.main.hosts.insert(0, host);
            }
        } else {
            self.main.hosts.insert(0, host);
        }
        if let Some(form) = &mut self.new_conn {
            form.mark_saved();
        }
        self.new_conn = None;
        self.persist_workspace_quiet();
        if connect {
            self.connect_host(host_id);
        }
        true
    }

    /// Imports concrete hosts from OpenSSH config text, skipping duplicates. Persists the
    /// workspace and returns how many new hosts were added.
    pub fn import_ssh_config_text(&mut self, text: &str) -> usize {
        let parsed = crate::ssh_config::parse_ssh_config(text);
        let mut added = 0usize;
        for h in parsed {
            let duplicate = self.main.hosts.iter().any(|existing| {
                existing.host == h.host
                    && existing.port == h.port
                    && existing.username == h.user
            });
            if duplicate {
                continue;
            }
            let id = self.next_host_id;
            self.next_host_id += 1;
            let jump = h
                .proxy_jump
                .as_deref()
                .and_then(|spec| parse_jump_spec(spec, &h.user, ""));
            let (auth, key_path) = match h.identity_file {
                Some(path) => (AuthMethod::PrivateKey, path),
                None => (AuthMethod::Agent, String::new()),
            };
            self.main.hosts.push(HostEntry {
                id,
                name: h.alias,
                host: h.host,
                port: h.port,
                username: h.user,
                auth,
                key_path,
                jump,
                ..HostEntry::default()
            });
            added += 1;
        }
        if added > 0 {
            self.persist_workspace_quiet();
        }
        added
    }

    /// Imports hosts from the user's `~/.ssh/config`.
    pub fn import_ssh_config(&mut self) -> Result<usize, String> {
        let path = crate::ssh_config::default_config_path()
            .ok_or_else(|| "无法确定用户主目录".to_string())?;
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("无法读取 {}: {e}", path.display()))?;
        if crate::ssh_config::parse_ssh_config(&text).is_empty() {
            return Err(format!("{} 中没有可导入的 Host 配置", path.display()));
        }
        Ok(self.import_ssh_config_text(&text))
    }

    pub fn test_new_connection(&mut self) {
        let Some(form) = self.new_conn.as_mut() else {
            return;
        };
        if !form.validate() {
            form.test_status = TestStatus::Idle;
            return;
        }
        let Some(target) = form.to_target(DEFAULT_COLS, DEFAULT_LINES) else {
            return;
        };
        form.test_status = TestStatus::Testing;
        let (tx, rx) = std::sync::mpsc::channel();
        let wake_cb: crate::transport::WakeCallback = Arc::new(Mutex::new(None));
        if let Ok(guard) = self.waker_slot.lock()
            && let Some(waker) = guard.as_ref()
            && let Ok(mut slot) = wake_cb.lock()
        {
            let w = waker.clone();
            *slot = Some(Box::new(move || w()));
        }
        form.test_rx = Some(rx);
        spawn_connection_test(target, tx, wake_cb);
    }

    pub fn filtered_hosts(&self) -> Vec<&HostEntry> {
        let q = self.main.host_filter.trim().to_lowercase();
        self.main
            .hosts
            .iter()
            .filter(|h| {
                q.is_empty()
                    || h.name.to_lowercase().contains(&q)
                    || h.host.to_lowercase().contains(&q)
                    || h.username.to_lowercase().contains(&q)
            })
            .collect()
    }

    pub fn sftp_request_list(&mut self, path: String) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if let Some(session) = &tab.term.session {
            tab.sftp.loading = true;
            tab.sftp.error = None;
            session.sftp_list(path);
        }
    }

    pub fn sftp_refresh(&mut self) {
        let path = self
            .active_tab()
            .map(|t| {
                if t.sftp.cwd.is_empty() {
                    t.sftp.home.clone()
                } else {
                    t.sftp.cwd.clone()
                }
            })
            .unwrap_or_default();
        if !path.is_empty() {
            self.sftp_request_list(path);
        }
    }

    pub fn sftp_go_to(&mut self, path: String) {
        self.sftp_request_list(path);
    }

    pub fn sftp_up(&mut self) {
        if let Some(tab) = self.active_tab() {
            let parent = posix_parent(&tab.sftp.cwd);
            self.sftp_go_to(parent);
        }
    }

    pub fn sftp_activate_entry(&mut self, index: usize) {
        let target = {
            let Some(tab) = self.active_tab() else { return };
            let Some(entry) = tab.sftp.files.get(index) else {
                return;
            };
            if entry.kind == FileKind::Dir {
                Some(posix_join(&tab.sftp.cwd, &entry.name))
            } else {
                None
            }
        };
        match target {
            Some(path) => self.sftp_go_to(path),
            None => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.sftp.selected = Some(index);
                }
            }
        }
    }

    pub fn sftp_select(&mut self, index: usize) {
        if let Some(tab) = self.active_tab_mut() {
            tab.sftp.selected = Some(index);
        }
    }

    pub fn sftp_upload_from_edit(&mut self) {
        let text = self.main.sftp.upload_edit.text.trim().to_string();
        if text.is_empty() {
            if let Some(tab) = self.active_tab_mut() {
                tab.sftp.error = Some("请先在本地路径框输入要上传的文件路径".into());
            }
            return;
        }
        self.sftp_upload_local(std::path::PathBuf::from(text));
    }

    pub fn sftp_upload_local(&mut self, local: std::path::PathBuf) {
        if let Some(tab) = self.active_tab_mut()
            && tab.zmodem.is_busy()
        {
            tab.sftp.error =
                Some("ZMODEM 传输进行中，同一标签页不允许同时发起 SFTP 传输（互斥保护）".into());
            return;
        }
        let Some(name) = local.file_name().map(|s| s.to_string_lossy().to_string()) else {
            return;
        };
        let ctx: Option<(u64, tokio::sync::mpsc::UnboundedSender<SftpCommand>, String)> =
            self.active_tab_mut().and_then(|tab| {
                tab.sftp.error = None;
                let tx = tab.term.session.as_ref().map(|s| s.sftp_tx.clone())?;
                Some((tab.id, tx, tab.sftp.cwd.clone()))
            });
        let Some((tab_id, tx, cwd)) = ctx else { return };
        let id = self.next_transfer_id;
        self.next_transfer_id += 1;
        let _ = tx.send(SftpCommand::Upload {
            id,
            local,
            remote: posix_join(&cwd, &name),
        });
        self.main.transfers.push(TransferState {
            id,
            tab_id,
            name,
            is_upload: true,
            progress: 0.0,
            speed: "0 B/s".into(),
            eta: "计算中…".into(),
            status: TransferStatus::Running,
        });
    }

    pub fn sftp_download_selected(&mut self) {
        let selected_name = self.active_tab().and_then(|tab| {
            let idx = tab.sftp.selected?;
            let entry = tab.sftp.files.get(idx)?;
            (entry.kind == FileKind::File).then(|| entry.name.clone())
        });
        let Some(name) = selected_name else {
            if let Some(t) = self.active_tab_mut() {
                t.sftp.error = Some("请先在文件列表中选择一个要下载的文件".into());
            }
            return;
        };
        let local = std::path::PathBuf::from(&self.main.sftp.download_dir).join(&name);
        self.sftp_download_named(&name, local);
    }

    pub fn sftp_download_named(&mut self, name: &str, local: std::path::PathBuf) {
        if let Some(tab) = self.active_tab_mut()
            && tab.zmodem.is_busy()
        {
            tab.sftp.error =
                Some("ZMODEM 传输进行中，同一标签页不允许同时发起 SFTP 传输（互斥保护）".into());
            return;
        }
        let ctx: Option<(u64, tokio::sync::mpsc::UnboundedSender<SftpCommand>, String)> =
            self.active_tab_mut().and_then(|tab| {
                tab.sftp.error = None;
                let tx = tab.term.session.as_ref().map(|s| s.sftp_tx.clone())?;
                Some((tab.id, tx, tab.sftp.cwd.clone()))
            });
        let Some((tab_id, tx, cwd)) = ctx else { return };
        let id = self.next_transfer_id;
        self.next_transfer_id += 1;
        let _ = tx.send(SftpCommand::Download {
            id,
            remote: posix_join(&cwd, name),
            local,
        });
        self.main.transfers.push(TransferState {
            id,
            tab_id,
            name: name.to_string(),
            is_upload: false,
            progress: 0.0,
            speed: "0 B/s".into(),
            eta: "计算中…".into(),
            status: TransferStatus::Running,
        });
    }

    pub fn cancel_transfer(&mut self, id: u64) {
        let info = self
            .main
            .transfers
            .iter()
            .find(|t| t.id == id)
            .map(|t| (t.tab_id, t.status.clone()));
        let Some((tab_id, status)) = info else { return };
        if status == TransferStatus::Running {
            if let Some(tab) = self.main.tabs.iter().find(|t| t.id == tab_id)
                && let Some(session) = &tab.term.session
            {
                session.sftp_cancel(id);
            }
        } else {
            self.main.transfers.retain(|t| t.id != id);
        }
    }

    pub fn sftp_running_on_tab(&self, tab_id: TabId) -> bool {
        self.main
            .transfers
            .iter()
            .any(|t| t.tab_id == tab_id && t.status == TransferStatus::Running)
    }

    /// Starts (or supplies a file for a pending remote `rz`) a ZMODEM upload on the active tab.
    /// Returns `false` without starting anything if mutual exclusion or state forbids it.
    pub fn zmodem_send_file(&mut self, path: std::path::PathBuf) -> bool {
        let tab_id = self.main.active_tab;
        let sftp_busy = tab_id.is_some_and(|id| self.sftp_running_on_tab(id));
        let enabled = self.settings.zmodem_enabled;
        if let Some(tab) = self.active_tab_mut() {
            if !enabled {
                tab.zmodem_notice = Some("ZMODEM 自动嗅探已在设置中关闭".into());
                return false;
            }
            if sftp_busy {
                tab.zmodem_notice = Some("SFTP 传输进行中，ZMODEM 已被互斥阻止".into());
                return false;
            }
            if tab.zmodem.is_busy() && !matches!(tab.zmodem, ZmodemState::Offering) {
                return false;
            }
            if let Some(session) = &tab.term.session {
                session.zmodem_send_file(path);
                return true;
            }
        }
        false
    }

    pub fn zmodem_send_from_edit(&mut self) {
        let text = self.main.sftp.zmodem_upload_edit.text.trim().to_string();
        if text.is_empty() {
            if let Some(tab) = self.active_tab_mut() {
                tab.zmodem_notice = Some("请先在输入框中填写要上传的本地文件路径".into());
            }
            return;
        }
        self.zmodem_send_file(std::path::PathBuf::from(text));
    }

    pub fn zmodem_cancel(&mut self) {
        if let Some(tab) = self.active_tab_mut() {
            if let Some(session) = &tab.term.session {
                session.zmodem_cancel();
            }
            if matches!(tab.zmodem, ZmodemState::Error(_)) {
                tab.zmodem = ZmodemState::Idle;
            }
            tab.zmodem_speed.clear();
        }
    }

    pub fn zmodem_dismiss(&mut self) {
        if let Some(tab) = self.active_tab_mut() {
            if matches!(tab.zmodem, ZmodemState::Error(_)) {
                tab.zmodem = ZmodemState::Idle;
            }
            tab.zmodem_notice = None;
            tab.zmodem_detail.clear();
        }
    }

    fn apply_zm_event(&mut self, tab_id: TabId, ev: ZmTransportEvent) -> bool {
        let sftp_busy = self.sftp_running_on_tab(tab_id);
        if sftp_busy
            && matches!(
                ev,
                ZmTransportEvent::Detected { .. } | ZmTransportEvent::FileStarted { .. }
            )
        {
            // Mutual exclusion: refuse to run ZMODEM alongside SFTP on the same tab.
            if let Some(tab) = self.main.tabs.iter().find(|t| t.id == tab_id)
                && let Some(session) = &tab.term.session
            {
                session.zmodem_cancel();
            }
            if let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.zmodem = ZmodemState::Idle;
                tab.zmodem_speed.clear();
                tab.zmodem_notice = Some("SFTP 传输进行中，已互斥取消本次 ZMODEM 会话".into());
            }
            return true;
        }

        let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        match ev {
            ZmTransportEvent::Detected { kind } => {
                tab.zmodem = ZmodemState::Offering;
                tab.zmodem_speed.clear();
                tab.zmodem_notice = None;
                tab.zmodem_detail = match kind {
                    ZmInitKind::ZrqInit => "检测到远端 sz 发起 ZRQINIT，准备接收文件".to_string(),
                    ZmInitKind::ZrInit => {
                        "远端 rz 已发送 ZRINIT，请输入本地文件路径后点击发送".to_string()
                    }
                };
            }
            ZmTransportEvent::FileStarted {
                is_upload,
                name,
                total,
            } => {
                tab.zmodem = ZmodemState::Transferring {
                    name,
                    progress: 0.0,
                };
                tab.zmodem_notice = None;
                tab.zmodem_speed = "0 B/s".into();
                tab.zmodem_detail = format!(
                    "{} · {}",
                    if is_upload { "上传" } else { "下载" },
                    human_size(total)
                );
            }
            ZmTransportEvent::Progress {
                name,
                transferred,
                total,
                bps,
            } => {
                let progress = if total > 0 {
                    (transferred as f32 / total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                tab.zmodem = ZmodemState::Transferring { name, progress };
                tab.zmodem_speed = format!("{}/s", human_size(bps.max(0.0) as u64));
            }
            ZmTransportEvent::FileCompleted { name, saved_to } => {
                tab.zmodem = ZmodemState::Finishing;
                tab.zmodem_speed.clear();
                tab.zmodem_detail = match saved_to {
                    Some(p) => format!("{name} 已保存到 {}", p.display()),
                    None => format!("{name} 已发送完毕，正在结束会话"),
                };
            }
            ZmTransportEvent::Completed => {
                let prev_detail = std::mem::take(&mut tab.zmodem_detail);
                tab.zmodem = ZmodemState::Idle;
                tab.zmodem_speed.clear();
                tab.zmodem_notice = Some(if prev_detail.is_empty() {
                    "ZMODEM 传输完成".into()
                } else {
                    format!("传输完成：{prev_detail}")
                });
            }
            ZmTransportEvent::Cancelled => {
                tab.zmodem = ZmodemState::Idle;
                tab.zmodem_speed.clear();
                tab.zmodem_notice = Some("ZMODEM 传输已取消".into());
            }
            ZmTransportEvent::Failed(e) => {
                tab.zmodem = ZmodemState::Error(e);
                tab.zmodem_speed.clear();
                tab.zmodem_notice = None;
            }
        }
        true
    }

    fn apply_sftp_event(&mut self, tab_id: TabId, ev: SftpEvent, tx: &mut Tx) -> bool {
        match ev {
            SftpEvent::Ready { home } => {
                if let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.sftp.ready = true;
                    tab.sftp.home = home.clone();
                    if tab.sftp.cwd.is_empty() {
                        tab.sftp.cwd = home;
                    }
                    tab.sftp.error = None;
                    return true;
                }
            }
            SftpEvent::List { path, entries } => {
                if let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.sftp.cwd = path;
                    tab.sftp.files = entries
                        .into_iter()
                        .map(|e| FileEntry {
                            kind: if e.is_dir {
                                FileKind::Dir
                            } else {
                                FileKind::File
                            },
                            name: e.name,
                            meta: if e.is_dir {
                                "目录".to_string()
                            } else {
                                human_size(e.size.unwrap_or(0))
                            },
                        })
                        .collect();
                    tab.sftp.selected = None;
                    tab.sftp.loading = false;
                    tab.sftp.error = None;
                    return true;
                }
            }
            SftpEvent::Progress {
                id,
                transferred,
                total,
                speed_bps,
            } => {
                if let Some(item) = self.main.transfers.iter_mut().find(|t| t.id == id) {
                    item.progress = if total > 0 {
                        (transferred as f32 / total as f32).clamp(0.0, 1.0)
                    } else {
                        item.progress
                    };
                    item.speed = format!("{}/s", human_size(speed_bps.max(0.0) as u64));
                    item.eta = transfer_eta(total, transferred, speed_bps);
                    return true;
                }
            }
            SftpEvent::Done { id } => {
                if let Some(item) = self.main.transfers.iter_mut().find(|t| t.id == id) {
                    item.progress = 1.0;
                    item.speed.clear();
                    item.eta = "已完成".into();
                    item.status = TransferStatus::Done;
                    return true;
                }
            }
            SftpEvent::Cancelled { id } => {
                if let Some(item) = self.main.transfers.iter_mut().find(|t| t.id == id) {
                    item.speed.clear();
                    item.eta = "已取消".into();
                    item.status = TransferStatus::Cancelled;
                    return true;
                }
            }
            SftpEvent::Failed { context, id, error } => {
                if let Some(tid) = id
                    && let Some(item) = self.main.transfers.iter_mut().find(|t| t.id == tid)
                {
                    item.eta = "失败".into();
                    item.status = TransferStatus::Failed(error.clone());
                }
                if context != "upload"
                    && context != "download"
                    && let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id)
                {
                    tab.sftp.loading = false;
                    tab.sftp.error = Some(error.clone());
                }
                self.toasts.push(
                    anomaly_rune_ui::Toast::danger(format!("SFTP {context} 失败"))
                        .description(error),
                    tx,
                );
                return true;
            }
        }
        false
    }

    pub fn pump(&mut self, now: f64, tx: &mut Tx) -> bool {
        self.now = now;
        let mut changed = false;
        let host_map: Vec<(TabId, HostId)> = self
            .main
            .hosts
            .iter()
            .filter_map(|h| h.open_tab.map(|tid| (tid, h.id)))
            .collect();
        let mut host_status_updates: Vec<(HostId, HostStatus)> = Vec::new();
        let mut sftp_events: Vec<(TabId, SftpEvent)> = Vec::new();
        let mut zm_events: Vec<(TabId, ZmTransportEvent)> = Vec::new();
        for tab in &mut self.main.tabs {
            let mut pane_output = false;
            let mut conn = tab.conn.clone();
            if tab.term.pump(&mut conn) {
                changed = true;
                pane_output = true;
            }
            // Scan terminal output for trigger matches.
            if !tab.term.text_lines.is_empty() {
                let text = tab.term.text_lines.join("\n");
                let trigger_result = tab.triggers.scan(&text);
                if !trigger_result.send_input.is_empty() {
                    tab.term.send_input(trigger_result.send_input);
                    changed = true;
                }
                for msg in &trigger_result.notifications {
                    self.toasts.push(
                        anomaly_rune_ui::Toast::warning("触发器命中").description(msg.clone()),
                        tx,
                    );
                    changed = true;
                }
            }
            for ev in tab.term.drain_sftp() {
                sftp_events.push((tab.id, ev));
            }
            for ev in tab.term.drain_zm() {
                zm_events.push((tab.id, ev));
            }
            // Pump right pane if split
            if let Some(right) = &mut tab.term_right {
                let mut right_conn = tab.conn_right.clone().unwrap_or(ConnectionStatus::Disconnected);
                if right.pump(&mut right_conn) {
                    changed = true;
                    pane_output = true;
                }
                for ev in right.drain_sftp() {
                    sftp_events.push((tab.id, ev));
                }
                for ev in right.drain_zm() {
                    zm_events.push((tab.id, ev));
                }
                if right_conn != tab.conn_right.clone().unwrap_or(ConnectionStatus::Disconnected) {
                    tab.conn_right = Some(right_conn.clone());
                    changed = true;
                }
                // Host key check result for right pane
                if let Some(result) = right.host_key_result.take() {
                    match &result {
                        crate::known_hosts::HostKeyCheckResult::Added { fingerprint } => {
                            self.toasts.push(
                                anomaly_rune_ui::Toast::warning("主机密钥已添加")
                                    .description(format!(
                                        "右侧窗格 {} 的主机密钥 ({}) 保存到 known_hosts",
                                        tab.target_label, fingerprint
                                    )),
                                tx,
                            );
                            changed = true;
                        }
                        crate::known_hosts::HostKeyCheckResult::RejectedMismatch { fingerprint, saved_fingerprints } => {
                            self.toasts.push(
                                anomaly_rune_ui::Toast::danger("右侧窗格主机密钥不匹配")
                                    .description(format!(
                                        "{} 的服务器密钥与 known_hosts 不符（指纹：{}，已保存：{}）。连接已拒绝。",
                                        tab.target_label, fingerprint, saved_fingerprints.join(", ")
                                    )),
                                tx,
                            );
                            changed = true;
                        }
                        crate::known_hosts::HostKeyCheckResult::RejectedUnknown { fingerprint } => {
                            self.toasts.push(
                                anomaly_rune_ui::Toast::danger("右侧窗格未知主机密钥已拒绝")
                                    .description(format!(
                                        "{} 的主机密钥 ({}) 不在 known_hosts 中，且启用了严格主机密钥校验。连接已拒绝。",
                                        tab.target_label, fingerprint
                                    )),
                                tx,
                            );
                            changed = true;
                        }
                        _ => {}
                    }
                }
            }
            if conn != tab.conn {
                tab.conn = conn.clone();
                changed = true;
            }
            // Host key check result: notify the user when a new key was accepted/added.
            if let Some(result) = tab.term.host_key_result.take() {
                match &result {
                    crate::known_hosts::HostKeyCheckResult::Added { fingerprint } => {
                        self.toasts.push(
                            anomaly_rune_ui::Toast::warning("主机密钥已添加")
                                .description(format!(
                                    "已将 {} 的主机密钥 ({}) 保存到 known_hosts",
                                    tab.target_label, fingerprint
                                )),
                            tx,
                        );
                        changed = true;
                    }
                    crate::known_hosts::HostKeyCheckResult::Accepted { .. } => {
                        // Known host: silently accepted, no UI needed.
                    }
                    crate::known_hosts::HostKeyCheckResult::RejectedMismatch { fingerprint, saved_fingerprints } => {
                        self.toasts.push(
                            anomaly_rune_ui::Toast::danger("主机密钥不匹配")
                                .description(format!(
                                    "{} 的服务器密钥与 known_hosts 不符（指纹：{}，已保存：{}）。连接已拒绝，可能存在中间人攻击风险。",
                                    tab.target_label, fingerprint, saved_fingerprints.join(", ")
                                )),
                            tx,
                        );
                        changed = true;
                    }
                    crate::known_hosts::HostKeyCheckResult::RejectedUnknown { fingerprint } => {
                        self.toasts.push(
                            anomaly_rune_ui::Toast::danger("未知主机密钥已拒绝")
                                .description(format!(
                                    "{} 的主机密钥 ({}) 不在 known_hosts 中，且启用了严格主机密钥校验。连接已拒绝。",
                                    tab.target_label, fingerprint
                                )),
                            tx,
                        );
                        changed = true;
                    }
                }
            }
            if pane_output {
                tab.refresh_search_after_output();
            }
            if let Some((_, hid)) = host_map.iter().find(|(tid, _)| *tid == tab.id) {
                let new_status = match tab.conn {
                    ConnectionStatus::Connected => HostStatus::Connected,
                    ConnectionStatus::Connecting => HostStatus::Connecting,
                    ConnectionStatus::Disconnected | ConnectionStatus::Error(_) => {
                        HostStatus::Disconnected
                    }
                };
                host_status_updates.push((*hid, new_status));
            }
        }
        for (hid, new_status) in host_status_updates {
            if let Some(h) = self.main.hosts.iter_mut().find(|h| h.id == hid)
                && h.status != new_status
            {
                h.status = new_status;
            }
        }
        for (tab_id, ev) in sftp_events {
            changed |= self.apply_sftp_event(tab_id, ev, tx);
        }
        for (tab_id, ev) in zm_events {
            changed |= self.apply_zm_event(tab_id, ev);
        }
        // Sync per-tab sniffer policy: disabled while SFTP is transferring on that tab, and when
        // the user turned ZMODEM auto-sniffing off in Settings.
        let busy_tab_ids: std::collections::HashSet<TabId> = self
            .main
            .transfers
            .iter()
            .filter(|t| t.status == TransferStatus::Running)
            .map(|t| t.tab_id)
            .collect();
        for tab in &mut self.main.tabs {
            let want_enabled = self.settings.zmodem_enabled && !busy_tab_ids.contains(&tab.id);
            let want_dir = self.main.sftp.download_dir.clone();
            let desired = (want_enabled, want_dir.clone());
            if tab.zm_cfg_sent.as_ref() != Some(&desired)
                && let Some(session) = &tab.term.session
            {
                session.zmodem_config(want_enabled, std::path::PathBuf::from(&want_dir));
                tab.zm_cfg_sent = Some(desired);
            }
        }
        // Lazily list the home directory once SFTP subsystem is ready and panel is open.
        if self.main.sftp.open
            && let Some(active_id) = self.main.active_tab
            && let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == active_id)
            && tab.sftp.ready
            && !tab.sftp.initial_requested
        {
            tab.sftp.initial_requested = true;
            tab.sftp.loading = true;
            let path = if tab.sftp.cwd.is_empty() {
                tab.sftp.home.clone()
            } else {
                tab.sftp.cwd.clone()
            };
            if let Some(session) = &tab.term.session {
                session.sftp_list(path);
            }
        }
        if self.main.host_filter != self.main.host_filter_edit.text {
            self.main.host_filter = self.main.host_filter_edit.text.clone();
            changed = true;
        }
        if let Some(form) = &mut self.new_conn {
            changed |= form.confirm_close.tick(now);
            if matches!(form.test_status, TestStatus::Testing)
                && let Some(rx) = &form.test_rx
            {
                match rx.try_recv() {
                    Ok(Ok(())) => {
                        form.test_status = TestStatus::Ok;
                        changed = true;
                    }
                    Ok(Err(e)) => {
                        form.test_status = TestStatus::Failed(e);
                        changed = true;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        form.test_status = TestStatus::Failed("测试线程已断开".to_string());
                        changed = true;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
            }
        }
        changed |= self.settings.reset_confirm.tick(now);
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offline_state() -> (AppState, TabId) {
        SettingsState::set_config_dir_override(Some(
            std::env::temp_dir().join("zzzterm-model-test-cfg"),
        ));
        let mut s = AppState::new();
        let tid = s.open_offline_tab("test", "user@127.0.0.1:22", b"$ ");
        s.main.sftp.open = true;
        (s, tid)
    }

    #[test]
    fn zmodem_lifecycle_transitions_and_reset() {
        let (mut s, tid) = offline_state();
        assert!(!s.active_tab().unwrap().zmodem.is_busy());

        s.apply_zm_event(
            tid,
            ZmTransportEvent::Detected {
                kind: ZmInitKind::ZrqInit,
            },
        );
        assert_eq!(s.active_tab().unwrap().zmodem, ZmodemState::Offering);
        assert!(s.active_tab().unwrap().zmodem.is_busy());

        s.apply_zm_event(
            tid,
            ZmTransportEvent::FileStarted {
                is_upload: false,
                name: "a.bin".into(),
                total: 1000,
            },
        );
        assert!(
            matches!(s.active_tab().unwrap().zmodem, ZmodemState::Transferring { ref name, .. } if name == "a.bin")
        );

        s.apply_zm_event(
            tid,
            ZmTransportEvent::Progress {
                name: "a.bin".into(),
                transferred: 500,
                total: 1000,
                bps: 2500.0,
            },
        );
        match s.active_tab().unwrap().zmodem {
            ZmodemState::Transferring { progress, .. } => assert!((progress - 0.5).abs() < 1e-4),
            ref other => panic!("expected Transferring, got {other:?}"),
        }

        s.apply_zm_event(
            tid,
            ZmTransportEvent::FileCompleted {
                name: "a.bin".into(),
                saved_to: Some("/tmp/a.bin".into()),
            },
        );
        assert_eq!(s.active_tab().unwrap().zmodem, ZmodemState::Finishing);
        assert!(s.active_tab().unwrap().zmodem.is_busy());

        s.apply_zm_event(tid, ZmTransportEvent::Completed);
        assert_eq!(s.active_tab().unwrap().zmodem, ZmodemState::Idle);
        assert!(!s.active_tab().unwrap().zmodem.is_busy());
        assert!(s.active_tab().unwrap().zmodem_notice.is_some());

        s.apply_zm_event(tid, ZmTransportEvent::Failed("boom".into()));
        assert_eq!(
            s.active_tab().unwrap().zmodem,
            ZmodemState::Error("boom".into())
        );
        s.zmodem_dismiss();
        assert_eq!(s.active_tab().unwrap().zmodem, ZmodemState::Idle);
        assert!(s.active_tab().unwrap().zmodem_notice.is_none());
    }

    #[test]
    fn zmodem_and_sftp_mutual_exclusion_both_directions() {
        let (mut s, tid) = offline_state();

        // ZMODEM busy -> SFTP upload/download refused.
        s.apply_zm_event(
            tid,
            ZmTransportEvent::Detected {
                kind: ZmInitKind::ZrqInit,
            },
        );
        s.sftp_upload_local("/tmp/local_file.bin".into());
        s.sftp_download_named("remote.bin", "/tmp/local_dl.bin".into());
        assert!(
            s.main.transfers.is_empty(),
            "no SFTP transfer may start while ZMODEM busy"
        );
        assert!(
            s.active_tab()
                .unwrap()
                .sftp
                .error
                .as_deref()
                .unwrap_or("")
                .contains("ZMODEM")
        );

        // SFTP Running -> ZMODEM refused (both manual send API and incoming sniffer events).
        s.active_tab_mut().unwrap().zmodem = ZmodemState::Idle;
        s.main.transfers.push(TransferState {
            id: 42,
            tab_id: tid,
            name: "big.bin".into(),
            is_upload: true,
            progress: 0.2,
            speed: "1 MB/s".into(),
            eta: "10s".into(),
            status: TransferStatus::Running,
        });
        assert!(s.sftp_running_on_tab(tid));
        assert!(!s.zmodem_send_file("/tmp/local_file.bin".into()));
        assert!(
            s.active_tab()
                .unwrap()
                .zmodem_notice
                .as_deref()
                .unwrap_or("")
                .contains("互斥")
        );

        s.apply_zm_event(
            tid,
            ZmTransportEvent::Detected {
                kind: ZmInitKind::ZrqInit,
            },
        );
        assert_eq!(
            s.active_tab().unwrap().zmodem,
            ZmodemState::Idle,
            "sniffer start must be refused while SFTP Running"
        );
        assert!(
            s.active_tab()
                .unwrap()
                .zmodem_notice
                .as_deref()
                .unwrap_or("")
                .contains("互斥")
        );

        s.apply_zm_event(
            tid,
            ZmTransportEvent::FileStarted {
                is_upload: false,
                name: "x".into(),
                total: 10,
            },
        );
        assert_eq!(s.active_tab().unwrap().zmodem, ZmodemState::Idle);

        // Once SFTP is no longer Running, ZMODEM transitions are accepted again.
        s.main.transfers[0].status = TransferStatus::Done;
        assert!(!s.sftp_running_on_tab(tid));
        s.apply_zm_event(
            tid,
            ZmTransportEvent::Detected {
                kind: ZmInitKind::ZrqInit,
            },
        );
        assert_eq!(s.active_tab().unwrap().zmodem, ZmodemState::Offering);
    }

    fn fresh_state(name: &str) -> AppState {
        let dir = std::env::temp_dir().join(format!(
            "zzzterm-model-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        SettingsState::set_config_dir_override(Some(dir));
        AppState::new()
    }

    #[test]
    fn host_edit_updates_in_place_and_persists() {
        let mut s = fresh_state("host-edit");
        let initial_count = s.main.hosts.len();
        let hid = s.main.hosts[0].id;
        s.move_host_to_folder(hid, Some(1000));
        s.open_edit_connection(hid);
        {
            let f = s.new_conn.as_mut().unwrap();
            assert_eq!(f.editing, Some(hid));
            f.name = TextEdit::new("edited-name");
            f.host = TextEdit::new("192.0.2.55");
            f.port = TextEdit::new("2200");
            f.username = TextEdit::new("ops");
            f.password = TextEdit::new("pw");
            f.auth = AuthMethod::Password;
            f.startup_command = TextEdit::new("tmux");
            f.accept_unknown_host = false;
            f.keepalive = false;
        }
        assert!(s.save_new_connection(false));
        assert!(s.new_conn.is_none());
        assert_eq!(s.main.hosts.len(), initial_count, "edit must not add a host");
        let h = s.main.hosts.iter().find(|h| h.id == hid).unwrap();
        assert_eq!(h.name, "edited-name");
        assert_eq!(h.host, "192.0.2.55");
        assert_eq!(h.port, 2200);
        assert_eq!(h.auth, AuthMethod::Password);
        assert_eq!(h.folder_id, Some(1000), "folder membership is preserved");
        assert!(!h.keepalive);
        assert!(!h.accept_unknown_host);
        assert_eq!(h.startup_command, "tmux");
        let target = h.to_target(80, 24);
        assert_eq!(target.keepalive_secs, None);
        assert_eq!(target.host_key_policy, HostKeyPolicy::Strict);
        assert_eq!(target.startup_command.as_deref(), Some("tmux"));

        let reloaded = AppState::new();
        assert_eq!(reloaded.main.hosts.len(), initial_count);
        let h2 = reloaded
            .main
            .hosts
            .iter()
            .find(|h| h.id == hid)
            .expect("edited host persisted");
        assert_eq!(h2.host, "192.0.2.55");
        assert_eq!(h2.folder_id, Some(1000));
        assert_eq!(h2.startup_command, "tmux");
        assert!(!h2.accept_unknown_host);
    }

    #[test]
    fn folder_prompts_create_rename_and_persist() {
        let mut s = fresh_state("folders");
        s.open_new_folder(None);
        assert!(s.prompt.is_some());
        assert!(!s.confirm_prompt(), "empty name must be rejected");
        assert!(s.prompt.is_some());
        assert!(s.prompt.as_ref().unwrap().error.is_some());
        s.prompt.as_mut().unwrap().edit = TextEdit::new("运维");
        assert!(s.confirm_prompt());
        assert!(s.prompt.is_none());
        let fid = s
            .main
            .folders
            .iter()
            .find(|f| f.name == "运维")
            .expect("folder created")
            .id;
        assert!(fid >= 1002, "new folder id must not collide with seeds");

        s.open_new_folder(Some(fid));
        s.prompt.as_mut().unwrap().edit = TextEdit::new("数据库");
        assert!(s.confirm_prompt());
        let child = s.main.folders.iter().find(|f| f.name == "数据库").unwrap();
        assert_eq!(child.parent_id, Some(fid));
        let child_id = child.id;

        s.open_rename_folder(fid);
        s.prompt.as_mut().unwrap().edit = TextEdit::new("生产运维");
        assert!(s.confirm_prompt());
        assert!(s.main.folders.iter().any(|f| f.name == "生产运维"));

        // Delete parent moves children up to root rather than deleting hosts.
        s.delete_folder(fid);
        assert!(!s.main.folders.iter().any(|f| f.id == fid));
        assert!(!s.main.folders.iter().any(|f| f.id == child_id));

        let reloaded = AppState::new();
        assert!(!reloaded.main.folders.iter().any(|f| f.name == "生产运维"));
        assert!(!reloaded.main.folders.iter().any(|f| f.id == fid));
    }

    #[test]
    fn import_ssh_config_dedupes_and_persists() {
        let mut s = fresh_state("import");
        let text = "Host alpha\n  HostName 192.0.2.1\n  User u\n  Port 2200\n  IdentityFile /k\n\
                    Host beta\n  HostName 192.0.2.2\n  ProxyJump jump@192.0.2.3:2222\n\
                    Host *\n  User ignored\n";
        assert_eq!(s.import_ssh_config_text(text), 2);
        let alpha = s.main.hosts.iter().find(|h| h.name == "alpha").unwrap();
        assert_eq!(alpha.host, "192.0.2.1");
        assert_eq!(alpha.port, 2200);
        assert_eq!(alpha.username, "u");
        assert_eq!(alpha.auth, AuthMethod::PrivateKey);
        assert_eq!(alpha.key_path, "/k");
        let beta = s.main.hosts.iter().find(|h| h.name == "beta").unwrap();
        assert_eq!(beta.auth, AuthMethod::Agent);
        let jump = beta.jump.as_ref().expect("proxy jump imported");
        assert_eq!(jump.host, "192.0.2.3");
        assert_eq!(jump.port, 2222);
        assert_eq!(jump.username, "jump");
        assert_eq!(s.import_ssh_config_text(text), 0, "duplicates are skipped");

        let reloaded = AppState::new();
        assert!(reloaded.main.hosts.iter().any(|h| h.name == "alpha"));
        assert!(reloaded.main.hosts.iter().any(|h| h.name == "beta"));
    }

    fn offline_term(feed: &[u8]) -> TermHandle {
        let mut t = TermHandle::offline(
            80,
            24,
            Color::srgb(0xffffff),
            Color::srgb(0x000000),
            "monospace",
            500,
        );
        t.feed(feed);
        t
    }

    #[test]
    fn split_pane_focus_routes_search_and_resize() {
        let mut s = fresh_state("split-focus");
        let tab = TabState {
            id: 1,
            title: "split".into(),
            conn: ConnectionStatus::Disconnected,
            term: offline_term(b"left only\r\n"),
            term_right: Some(offline_term(b"right text\r\n")),
            conn_right: None,
            sftp: TabSftpState::default(),
            sftp_enabled: false,
            split: true,
            focus_right: false,
            cols: 80,
            lines: 24,
            zmodem: ZmodemState::Idle,
            zmodem_detail: String::new(),
            zmodem_speed: String::new(),
            zmodem_notice: None,
            zm_cfg_sent: None,
            target_label: "test".into(),
            username_host: "test".into(),
            source_target: None,
            sel_all: false,
            search_query: None,
            search_matches: Vec::new(),
            search_current: 0,
            triggers: crate::trigger::TriggerEngine::default(),
        };
        s.main.tabs.push(tab);
        s.main.active_tab = Some(1);

        assert!(s.active_tab().unwrap().focused_term().text_lines.iter().any(|l| l.contains("left only")));
        assert!(s.toggle_split_focus());
        assert!(s.active_tab().unwrap().focus_right);
        assert!(s.active_tab().unwrap().focused_term().text_lines.iter().any(|l| l.contains("right text")));
        assert!(s.toggle_split_focus());
        assert!(!s.active_tab().unwrap().focus_right);

        // Pane resize targets the requested pane only.
        assert!(s.apply_split_pane_cells(1, true, 40, 12));
        {
            let t = s.active_tab().unwrap();
            assert_eq!(t.term.vt.cols(), 80);
            assert_eq!(t.term_right.as_ref().unwrap().vt.cols(), 40);
            assert_eq!(t.term_right.as_ref().unwrap().vt.lines(), 12);
        }
        assert!(s.apply_split_pane_cells(1, false, 90, 20));
        assert_eq!(s.active_tab().unwrap().term.vt.cols(), 90);

        // Search follows the focused pane.
        s.active_tab_mut().unwrap().set_focus_right(true);
        s.active_tab_mut().unwrap().start_search("right".into());
        assert_eq!(s.active_tab().unwrap().search_matches.len(), 1);
        s.active_tab_mut().unwrap().set_focus_right(false);
        s.active_tab_mut().unwrap().start_search("left".into());
        assert_eq!(s.active_tab().unwrap().search_matches.len(), 1);
        let left_hit = s.active_tab().unwrap().search_matches[0];
        assert_eq!((left_hit.line, left_hit.col, left_hit.len), (0, 0, 4));
    }

    #[test]
    fn scroll_and_return_to_bottom_on_input() {
        let mut s = fresh_state("scroll");
        let mut text = String::new();
        for i in 0..80 {
            text.push_str(&format!("row-{i:03}\r\n"));
        }
        let id = s.open_offline_tab("scroll", "test", text.as_bytes());
        assert_eq!(s.active_tab().unwrap().term.vt.display_offset(), 0);
        assert!(s.scroll_pane(id, false, 5));
        assert_eq!(s.active_tab().unwrap().term.vt.display_offset(), 5);
        assert!(!s.scroll_pane(id, true, 3), "no right pane");
        s.send_active_input(b"x".to_vec());
        assert_eq!(
            s.active_tab().unwrap().term.vt.display_offset(),
            0,
            "typing returns the viewport to the live prompt"
        );
    }
}
