//! Terminal handles, tab state, search and pointer selection integration.

use std::rc::Rc;
use std::sync::{Arc, Mutex};

use rune::{Color, GridRow, Waker};

use crate::local_shell::LocalShell;
use crate::theme;
use crate::transport::{SftpEvent, SshSessionHandle, SshTarget, TransportEvent, spawn_ssh};
use crate::vt::{MouseMode, SearchHit, TermAppearance, VtTerm, VtTermConfig};
use crate::zmodem::ZmTransportEvent;

use super::hosts::{ConnectionStatus, HostId, TabId, ZmodemState};
use super::settings::SettingsState;
use super::sftp::TabSftpState;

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
    pub(crate) host_key_result: Option<crate::known_hosts::HostKeyCheckResult>,
    /// Reason for the most recent disconnect/error (cleared on reconnect).
    pub disconnect_reason: Option<String>,
    /// Most recent non-fatal transport notice (e.g. port-forward failure).
    pub last_notice: Option<String>,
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
            VtTermConfig::new(cols, lines, font_family, scrollback_lines, fg, bg),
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
            disconnect_reason: None,
            last_notice: None,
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
            VtTermConfig::new(cols, lines, font_family, scrollback_lines, fg, bg),
            waker_slot,
        )
    }

    pub fn from_session(
        session: SshSessionHandle,
        config: VtTermConfig,
        waker_slot: &Arc<Mutex<Option<Waker>>>,
    ) -> Self {
        let cmd_tx = session.cmd_tx.clone();
        let vt = VtTerm::new(config, move |reply| {
            let _ = cmd_tx.send(crate::transport::TransportCommand::Input(
                reply.into_bytes(),
            ));
        });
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
            disconnect_reason: None,
            last_notice: None,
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
        if let Some(shell) = &self.local_shell {
            shell.set_waker(waker.clone());
        }
    }

    /// Creates a TermHandle backed by a local shell process (no SSH connection).
    pub fn local_shell(
        config: VtTermConfig,
        shell_cmd: Option<&str>,
        waker: Option<Waker>,
    ) -> Result<Self, String> {
        let local_shell = LocalShell::spawn(config.cols, config.lines, shell_cmd, waker)?;
        let reply_handler = local_shell.reply_handler();
        let vt = VtTerm::new(config, move |reply| reply_handler(reply));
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
            disconnect_reason: None,
            last_notice: None,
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
                    TransportEvent::Connected => {
                        *conn = ConnectionStatus::Connected;
                        self.disconnect_reason = None;
                    }
                    TransportEvent::Output(bytes) => {
                        self.received_bytes += bytes.len() as u64;
                        self.vt.feed(&bytes);
                    }
                    TransportEvent::Disconnected(reason) => {
                        *conn = ConnectionStatus::Disconnected;
                        self.disconnect_reason = Some(reason);
                    }
                    TransportEvent::Error(msg) => {
                        self.disconnect_reason = Some(msg.clone());
                        *conn = ConnectionStatus::Error(msg);
                    }
                    TransportEvent::Notice(msg) => {
                        self.last_notice = Some(msg);
                    }
                    TransportEvent::Zmodem(zm) => self.zm_events.push(zm),
                    TransportEvent::HostKey(result) => {
                        self.host_key_result = Some(result);
                    }
                }
            }
        }
        // Local shell output and exit status.
        if let Some(shell) = &mut self.local_shell {
            for bytes in shell.drain_output() {
                self.received_bytes += bytes.len() as u64;
                self.vt.feed(&bytes);
                changed = true;
            }
            if !shell.is_running() && *conn != ConnectionStatus::Disconnected {
                *conn = ConnectionStatus::Disconnected;
                self.disconnect_reason = Some("本地终端已退出".to_string());
                changed = true;
            }
        }
        if changed {
            self.refresh_snapshot();
        }
        changed
    }

    pub fn send_input(&self, bytes: Vec<u8>) {
        let encoded = self.vt.encode_input(&bytes);
        if let Some(session) = &self.session {
            session.send_input(encoded.clone());
        }
        if let Some(shell) = &self.local_shell {
            shell.send_input(&encoded);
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
        if let Some(shell) = &mut self.local_shell {
            shell.resize(cols, lines);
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
    pub fn begin_pointer_selection(&mut self, row: u16, col: u16, clicks: u32) {
        self.sel_bg = None;
        self.vt.begin_pointer_selection(row, col, clicks);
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

    pub fn bracketed_paste(&self) -> bool {
        self.vt.bracketed_paste()
    }

    pub fn take_bell(&mut self) -> bool {
        self.vt.take_bell()
    }

    /// Returns (display_offset, history_size, visible_lines) for scrollbar rendering.
    pub fn scroll_info(&self) -> (usize, usize, u16) {
        (
            self.vt.display_offset(),
            self.vt.history_size(),
            self.vt.lines(),
        )
    }

    /// Sets the viewport offset from the bottom (0 = live bottom, history = top).
    pub fn set_scroll_offset(&mut self, offset: usize) -> bool {
        if self.vt.set_display_offset(offset) {
            self.refresh_snapshot();
            true
        } else {
            false
        }
    }

    pub fn mouse_mode(&self) -> MouseMode {
        self.vt.mouse_mode()
    }

    pub fn hyperlink_at(&self, row: u16, col: u16) -> Option<String> {
        self.vt.hyperlink_at(row, col)
    }

    pub fn send_mouse_report(&self, button: u8, col: u16, row: u16, release: bool, sgr: bool) {
        let bytes = VtTerm::encode_mouse_report(button, col, row, release, sgr);
        if !bytes.is_empty() {
            self.send_input(bytes);
        }
    }

    pub fn pane_size(&self) -> (u16, u16) {
        (self.vt.cols(), self.vt.lines())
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
    pub split: bool,
    /// Which pane receives keyboard/paste/search actions when split.
    pub focus_right: bool,
    pub cols: u16,
    pub lines: u16,
    pub zmodem: ZmodemState,
    pub zmodem_detail: String,
    pub zmodem_speed: String,
    pub zmodem_notice: Option<String>,
    pub(crate) zm_cfg_sent: Option<(bool, String)>,
    /// Sniffer policy last sent to the split right pane (if any).
    pub(crate) zm_cfg_sent_right: Option<(bool, String)>,
    /// Whether the active ZMODEM session belongs to the right split pane.
    pub zm_pane_right: bool,
    pub target_label: String,
    pub username_host: String,
    /// Original SSH target (when connected via SSH); used by "复制标签页" to open a fresh connection.
    pub source_target: Option<SshTarget>,
    /// Saved host this tab belongs to (None for quick-connect/offline/ephemeral tabs).
    pub host_id: Option<HostId>,
    /// True for local shell tabs restored across sessions.
    pub is_local: bool,
    /// Restore a split pane once the connection establishes.
    pub pending_split: bool,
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

    /// Returns the SSH session for the given pane (left = false, right = true).
    pub fn session_for_pane(&self, right: bool) -> Option<&SshSessionHandle> {
        if right {
            self.term_right.as_ref()?.session.as_ref()
        } else {
            self.term.session.as_ref()
        }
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
        if hits != self.search_matches {
            let current_line = self.search_matches.get(self.search_current).map(|h| h.line);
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
        }
        // `VtTerm::feed` clears highlights on every output chunk; always re-apply them
        // even when the set of matches did not change.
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

/// Seconds since the Unix epoch (0 if the clock is unavailable).
pub(crate) fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn valid_sftp_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
}

/// Best-effort local user name used as the default for quick connect.
pub(crate) fn local_username() -> String {
    for key in ["USER", "USERNAME"] {
        if let Ok(v) = std::env::var(key)
            && !v.trim().is_empty()
        {
            return v.trim().to_string();
        }
    }
    "root".to_string()
}

/// Applies terminal appearance derived from settings + palette to one terminal handle.
pub(crate) fn apply_term_style(
    term: &mut TermHandle,
    settings: &SettingsState,
    palette: &theme::Palette,
) {
    term.vt.set_pointer_selection_bg(palette.accent.alpha(0.28));
    term.apply_appearance(TermAppearance {
        font_size: settings.terminal_font_size(),
        cell_h: settings.terminal_cell_h(),
        font_family: settings.font_family.clone(),
        fg: palette.text,
        bg: palette.bg,
        search_match_bg: palette.warning.alpha(0.32),
        search_current_bg: palette.accent.alpha(0.62),
        scrollback_lines: settings.scrollback_lines,
        encoding: settings.encoding.clone(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::TransportEvent;

    #[test]
    fn valid_sftp_name_rejects_control_characters() {
        assert!(valid_sftp_name("normal.txt"));
        assert!(!valid_sftp_name("bad\nname"));
        assert!(!valid_sftp_name("bad\x1bname"));
        assert!(!valid_sftp_name(".."));
        assert!(!valid_sftp_name("a/b"));
        assert!(!valid_sftp_name("a\\b"));
        assert!(!valid_sftp_name(""));
    }

    #[test]
    fn notice_event_does_not_mark_connection_as_error() {
        let (handle, _cmd_rx, _sftp_rx, event_tx) =
            crate::transport::test_session_handle_with_events();
        let waker_slot = Arc::new(Mutex::new(None));
        let mut term = TermHandle::from_session(
            handle,
            VtTermConfig::new(
                80,
                24,
                "monospace",
                100,
                Color::srgb(0xffffff),
                Color::srgb(0),
            ),
            &waker_slot,
        );
        let mut conn = ConnectionStatus::Connecting;
        event_tx.send(TransportEvent::Connected).unwrap();
        event_tx
            .send(TransportEvent::Notice(
                "port forward channel open failed".into(),
            ))
            .unwrap();
        assert!(term.pump(&mut conn));
        assert_eq!(
            conn,
            ConnectionStatus::Connected,
            "non-fatal notice must not turn the session into an error banner"
        );
        assert!(
            term.last_notice
                .as_deref()
                .unwrap_or("")
                .contains("port forward")
        );
    }
}
