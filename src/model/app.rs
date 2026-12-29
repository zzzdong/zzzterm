//! Application state and pure state transitions.

use std::sync::{Arc, Mutex};

use anomaly_rune_ui::{DensityProfile, MenuState, PaletteState, ToastHost};
use rune::{Color, TextEdit, Tx, WakeKey, Waker};

use crate::known_hosts::HostKeyPolicy;
use crate::theme::{self, ThemeMode};
use crate::transport::{SftpCommand, SftpEvent, SshAuth, SshTarget, spawn_connection_test};
use crate::vt::MouseMode;
use crate::zmodem::{ZmInitKind, ZmTransportEvent};

use super::dialogs::*;
use super::form::*;
use super::hosts::*;
use super::settings::*;
use super::sftp::*;
use super::terminal::{
    TabState, TermHandle, apply_term_style, local_username, now_unix, valid_sftp_name,
};

pub struct MainState {
    pub hosts: Vec<HostEntry>,
    pub folders: Vec<FolderEntry>,
    pub host_filter: String,
    pub host_filter_edit: TextEdit,
    pub quick_connect_edit: TextEdit,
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

/// Caret blink frequency (Hz) and duty cycle of the "on" phase.
const CURSOR_BLINK_HZ: f64 = 1.6;
const CURSOR_BLINK_ON_DUTY: f64 = 0.5;
/// Keyed wake that drives caret phase transitions even while the terminal is idle.
const CURSOR_BLINK_WAKE: WakeKey = WakeKey::new(0x7a7a_7465_726d_626c);

pub struct AppState {
    pub main: MainState,
    pub settings: SettingsState,
    pub new_conn: Option<NewConnectionForm>,
    pub prompt: Option<PromptDialog>,
    pub confirm: Option<ConfirmDialog>,
    pub settings_open: bool,
    pub palette: PaletteState,
    pub menus: Vec<MenuState>,
    pub toasts: ToastHost,
    pub close_hover: bool,
    pub open_menu: Option<rune::PopupMenuRequest>,
    /// Terminal search overlay state.
    pub search_open: bool,
    pub search_edit: TextEdit,
    /// Active tab when the search overlay was opened; used to reset it on tab switches.
    search_tab: Option<TabId>,
    /// Cached local shell discovery results (avoid PATH scans on every UI frame).
    pub local_shells: Vec<(String, String)>,
    /// Last measured terminal viewport size in character cells; applied to all open tabs.
    pub term_viewport_cells: (u16, u16),
    pub now: f64,
    /// Last observed caret blink phase; used to trigger a repaint on phase flips.
    pub blink_on: bool,
    /// Last observed font epoch; re-applies terminal appearance when fonts finish loading.
    font_epoch: u64,
    pub terminal_focused: bool,
    pub next_host_id: HostId,
    pub next_tab_id: TabId,
    pub next_transfer_id: u64,
    pub waker_slot: Arc<Mutex<Option<Waker>>>,
    /// Encoded session snapshot last written to disk (change-detection cache).
    last_session_sig: String,
    /// Last settings snapshot persisted (change-detection cache for crash-safe settings).
    settings_persist_sig: String,
    /// Visual bell flash deadline (`now`);
    pub bell_flash_until: f64,
    /// Active pressed mouse button per pane for app-mouse passthrough `(tab, right, button)`.
    pub mouse_pressed: Option<(TabId, bool, u8)>,
    /// Known-hosts management modal visibility.
    pub known_hosts_open: bool,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    /// Initial state: restores the persisted workspace when available, otherwise
    /// starts with an empty workspace.
    pub fn new() -> Self {
        let settings = SettingsState::load();
        let (mut hosts, folders, next_host_id, next_folder_id) =
            match crate::store::load_workspace() {
                Some(mut ws) => {
                    for h in &mut ws.hosts {
                        h.status = HostStatus::Disconnected;
                        h.open_tab = None;
                    }
                    (ws.hosts, ws.folders, ws.next_host_id, ws.next_folder_id)
                }
                None => (Vec::new(), Vec::new(), 1, 1),
            };
        crate::secrets::SecretsVault::default_store().apply_to_hosts(&mut hosts);
        let sftp_state = SftpState {
            download_dir: settings.download_dir.clone(),
            download_dir_edit: TextEdit::new(&settings.download_dir),
            ..SftpState::default()
        };
        let mut main = MainState {
            hosts,
            folders,
            host_filter: String::new(),
            host_filter_edit: TextEdit::new(""),
            quick_connect_edit: TextEdit::new(""),
            tabs: Vec::new(),
            active_tab: None,
            sftp: sftp_state,
            transfers: Vec::new(),
            theme: settings.theme,
            density: settings.density,
            sidebar_open: true,
            selected_host: None,
            next_folder_id,
            drag_target: None,
        };
        Self::sync_main_appearance_from(&settings, &mut main);
        let settings_sig = settings.serialized();
        let mut state = Self {
            main,
            settings,
            new_conn: None,
            prompt: None,
            confirm: None,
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
            blink_on: true,
            font_epoch: 0,
            terminal_focused: true,
            next_host_id,
            next_tab_id: 1,
            next_transfer_id: 1,
            waker_slot: Arc::new(Mutex::new(None)),
            search_tab: None,
            local_shells: crate::local_shell::LocalShell::discover_shells(),
            last_session_sig: String::new(),
            settings_persist_sig: settings_sig,
            bell_flash_until: 0.0,
            mouse_pressed: None,
            known_hosts_open: false,
        };
        if state.settings.restore_session {
            state.restore_session_from_disk();
        }
        state.last_session_sig = state.session_snapshot_encoded();
        state
    }

    /// Restores tabs saved by the previous run (host tabs reconnect, local tabs respawn).
    fn restore_session_from_disk(&mut self) {
        let Some(session) = crate::store::load_session() else {
            return;
        };
        let mut restored_ids: Vec<Option<TabId>> = Vec::with_capacity(session.tabs.len());
        for saved in &session.tabs {
            let tab_id = match saved.kind {
                crate::store::SessionTabKind::Host => saved
                    .host_id
                    .and_then(|hid| self.connect_host_inner(hid, true)),
                crate::store::SessionTabKind::Local => self.open_local_shell_tab().ok(),
            };
            if let Some(id) = tab_id
                && let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == id)
            {
                if !saved.title.trim().is_empty() {
                    tab.title = saved.title.clone();
                }
                if saved.split {
                    tab.pending_split = true;
                }
            }
            restored_ids.push(tab_id);
        }
        if let Some(idx) = session.active
            && let Some(Some(tab_id)) = restored_ids.get(idx)
        {
            self.main.active_tab = Some(*tab_id);
        }
    }

    /// Encodes the current restorable tabs for session persistence.
    fn session_snapshot(&self) -> crate::store::SessionData {
        let mut tabs = Vec::new();
        let mut active = None;
        for tab in &self.main.tabs {
            let entry = if tab.is_local {
                Some(crate::store::SessionTab {
                    kind: crate::store::SessionTabKind::Local,
                    host_id: None,
                    title: tab.title.clone(),
                    split: false,
                })
            } else {
                tab.host_id.map(|host_id| crate::store::SessionTab {
                    kind: crate::store::SessionTabKind::Host,
                    host_id: Some(host_id),
                    title: tab.title.clone(),
                    split: tab.split || tab.pending_split,
                })
            };
            if let Some(entry) = entry {
                if self.main.active_tab == Some(tab.id) {
                    active = Some(tabs.len());
                }
                tabs.push(entry);
            }
        }
        crate::store::SessionData { tabs, active }
    }

    fn session_snapshot_encoded(&self) -> String {
        crate::store::encode_session(&self.session_snapshot())
    }

    /// Persists the active tab layout immediately (normally also done by `pump`).
    pub fn save_session_now(&mut self) {
        if !self.settings.restore_session {
            return;
        }
        let encoded = self.session_snapshot_encoded();
        if encoded == self.last_session_sig {
            return;
        }
        let data = self.session_snapshot();
        if crate::store::save_session(&data).is_ok() {
            self.last_session_sig = encoded;
        }
    }

    /// Returns hosts assigned to a given folder (None = root level).
    pub fn hosts_in_folder(hosts: &[HostEntry], folder_id: Option<HostId>) -> Vec<&HostEntry> {
        hosts.iter().filter(|h| h.folder_id == folder_id).collect()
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
        Self::build_sidebar_tree_sorted(folders, hosts, filter, false)
    }

    /// Like [`Self::build_sidebar_tree`], optionally ordering hosts by most recent use
    /// (`HostEntry::last_used`, newest first, stable for equal timestamps).
    pub fn build_sidebar_tree_sorted(
        folders: &[FolderEntry],
        hosts: &[HostEntry],
        filter: Option<&str>,
        sort_by_recent: bool,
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
                    folder.id,
                    folders,
                    hosts,
                    1,
                    &q,
                    sort_by_recent,
                    &mut entries,
                );
            }
        }
        let mut root_hosts: Vec<&HostEntry> = Self::hosts_in_folder(hosts, None)
            .into_iter()
            .filter(|h| q.as_ref().is_none_or(|_| host_matches(h)))
            .collect();
        if sort_by_recent {
            root_hosts.sort_by_key(|h| std::cmp::Reverse(h.last_used));
        }
        for host in root_hosts {
            entries.push((SidebarTreeNode::Host(host.id), 0));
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
        let mut seen = Vec::new();
        Self::folder_matches_filter_inner(folder_id, folders, hosts, q, &mut seen)
    }

    fn folder_matches_filter_inner(
        folder_id: HostId,
        folders: &[FolderEntry],
        hosts: &[HostEntry],
        q: &Option<String>,
        seen: &mut Vec<HostId>,
    ) -> bool {
        let Some(q_str) = q else {
            return true;
        };
        if seen.contains(&folder_id) {
            return false;
        }
        seen.push(folder_id);
        // Any direct host matches?
        if Self::hosts_in_folder(hosts, Some(folder_id))
            .iter()
            .any(|h| {
                h.name.to_lowercase().contains(q_str)
                    || h.host.to_lowercase().contains(q_str)
                    || h.username.to_lowercase().contains(q_str)
            })
        {
            return true;
        }
        // Any sub-folder matches recursively?
        let matched = Self::sub_folders(folders, Some(folder_id))
            .iter()
            .any(|f| Self::folder_matches_filter_inner(f.id, folders, hosts, q, seen));
        seen.pop();
        matched
    }

    fn append_folder_children(
        folder_id: HostId,
        folders: &[FolderEntry],
        hosts: &[HostEntry],
        depth: usize,
        q: &Option<String>,
        sort_by_recent: bool,
        entries: &mut Vec<(SidebarTreeNode, usize)>,
    ) {
        if depth > folders.len() + 1 {
            return;
        }
        for sub in Self::sub_folders(folders, Some(folder_id)) {
            let children_match = q
                .as_ref()
                .is_none_or(|_| Self::folder_matches_filter(sub.id, folders, hosts, q));
            if q.is_some() && !children_match {
                continue;
            }
            entries.push((SidebarTreeNode::Folder(sub.id), depth));
            let expanded = sub.expanded || q.is_some();
            if expanded {
                Self::append_folder_children(
                    sub.id,
                    folders,
                    hosts,
                    depth + 1,
                    q,
                    sort_by_recent,
                    entries,
                );
            }
        }
        let mut children: Vec<&HostEntry> = Self::hosts_in_folder(hosts, Some(folder_id))
            .into_iter()
            .filter(|host| {
                q.as_ref().is_none_or(|q| {
                    host.name.to_lowercase().contains(q)
                        || host.host.to_lowercase().contains(q)
                        || host.username.to_lowercase().contains(q)
                })
            })
            .collect();
        if sort_by_recent {
            children.sort_by_key(|h| std::cmp::Reverse(h.last_used));
        }
        for host in children {
            entries.push((SidebarTreeNode::Host(host.id), depth));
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

    /// Opens an ad-hoc SSH tab from `[user@]host[:port]` without saving a host entry.
    pub fn quick_connect(&mut self, spec: &str) -> Result<TabId, String> {
        let spec = spec.trim();
        if spec.is_empty() {
            return Err("请输入 user@host[:port]".into());
        }
        let default_user = local_username();
        let parsed = parse_jump_spec(spec, &default_user, "")
            .ok_or_else(|| "格式应为 [user@]host[:port]（端口 1–65535）".to_string())?;
        let (cols, lines) = self.term_viewport_cells;
        let target = SshTarget {
            host: parsed.host.clone(),
            port: parsed.port,
            username: parsed.username.clone(),
            auth: SshAuth::Password(String::new()),
            cols: cols as u32,
            rows: lines as u32,
            keepalive_secs: self.settings.keepalive.then_some(30),
            interactive: true,
            jump: None,
            host_key_policy: if self.settings.strict_host_key {
                HostKeyPolicy::Strict
            } else {
                HostKeyPolicy::Ask
            },
            proxy: None,
            port_forwards: Vec::new(),
            startup_command: None,
            agent_forwarding: self.settings.agent_forwarding,
            known_hosts_path: None,
            host_key_result: std::sync::Arc::new(std::sync::Mutex::new(None)),
        };
        let username_host = format!("{}@{}", parsed.username, parsed.host);
        let title = username_host.clone();
        let label = format!("{}@{}:{}", parsed.username, parsed.host, parsed.port);
        let id = self.push_ssh_tab(
            target.clone(),
            title,
            label,
            username_host,
            Some(target),
            None,
        );
        self.terminal_focused = true;
        Ok(id)
    }

    /// Starts a fresh SSH session for an existing tab, keeping its title and tab id.
    /// Returns `false` if the tab has no SSH target to reconnect to.
    pub fn reconnect_tab(&mut self, tab_id: TabId) -> bool {
        let Some(tab) = self.main.tabs.iter().find(|t| t.id == tab_id) else {
            return false;
        };
        let cols = tab.cols.max(20);
        let lines = tab.lines.max(5);
        let host_target = tab
            .host_id
            .and_then(|hid| self.main.hosts.iter().find(|h| h.id == hid))
            .map(|h| h.to_target(cols, lines));
        let target = match host_target.or_else(|| {
            tab.source_target.clone().map(|mut t| {
                t.cols = cols as u32;
                t.rows = lines as u32;
                t
            })
        }) {
            Some(mut t) => {
                t.agent_forwarding = self.settings.agent_forwarding;
                t
            }
            None => return false,
        };
        let host_id = tab.host_id;
        let was_split = tab.split || tab.pending_split;
        // Abort in-flight transfers bound to the old session before replacing the handle;
        // otherwise their queue entries would never receive a completion event.
        {
            let old_term = self.main.tabs.iter().find(|t| t.id == tab_id);
            if let Some(old) = old_term {
                old.term.disconnect();
                if let Some(right) = &old.term_right {
                    right.disconnect();
                }
            }
        }
        for item in &mut self.main.transfers {
            if item.tab_id == tab_id
                && matches!(
                    item.status,
                    TransferStatus::Running | TransferStatus::Queued
                )
            {
                item.status = TransferStatus::Failed("会话已重连".into());
                item.speed.clear();
                item.eta = "失败".into();
            }
        }
        if let Some(hid) = host_id {
            if let Some(h) = self.main.hosts.iter_mut().find(|h| h.id == hid) {
                h.status = HostStatus::Connecting;
                h.open_tab = Some(tab_id);
                h.last_used = now_unix();
            }
            self.persist_workspace_quiet();
        }
        let palette = self.resolve_palette();
        let mut term = TermHandle::ssh(
            target.clone(),
            palette.text,
            palette.bg,
            &self.settings.font_family,
            self.settings.scrollback_lines,
            &self.waker_slot,
        );
        apply_term_style(&mut term, &self.settings, &palette);
        if let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.term = term;
            tab.conn = ConnectionStatus::Connecting;
            tab.term_right = None;
            tab.conn_right = None;
            tab.split = false;
            tab.focus_right = false;
            tab.pending_split = was_split;
            tab.source_target = Some(target);
            tab.sftp = TabSftpState::default();
            tab.zmodem = ZmodemState::Idle;
            tab.zmodem_detail.clear();
            tab.zmodem_speed.clear();
            tab.zmodem_notice = None;
            tab.zm_cfg_sent = None;
            tab.zm_cfg_sent_right = None;
            tab.zm_pane_right = false;
            tab.sel_all = false;
            tab.search_query = None;
            tab.search_matches.clear();
            tab.search_current = 0;
        }
        self.main.active_tab = Some(tab_id);
        self.terminal_focused = true;
        true
    }

    /// Opens the rename prompt for a tab title.
    pub fn open_rename_tab(&mut self, tab_id: TabId) {
        if self.settings_open
            || self.new_conn.is_some()
            || self.prompt.is_some()
            || self.confirm.is_some()
        {
            return;
        }
        let Some(tab) = self.main.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        let current = tab.title.clone();
        self.palette.close();
        self.prompt = Some(PromptDialog {
            title: "重命名标签页".to_string(),
            placeholder: "标签页名称".to_string(),
            edit: TextEdit::new(current),
            action: PromptAction::RenameTab { tab_id },
            error: None,
        });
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
        if self.settings_open
            || self.new_conn.is_some()
            || self.prompt.is_some()
            || self.confirm.is_some()
        {
            return;
        }
        self.palette.close();
        let mut form = NewConnectionForm::new();
        form.accept_unknown_host = false;
        form.strict_host_key = self.settings.strict_host_key;
        form.keepalive = self.settings.keepalive;
        self.new_conn = Some(form);
    }

    /// Opens the connection editor pre-filled with an existing host.
    pub fn open_edit_connection(&mut self, host_id: HostId) {
        if self.settings_open || self.prompt.is_some() || self.confirm.is_some() {
            return;
        }
        let Some(host) = self.main.hosts.iter().find(|h| h.id == host_id) else {
            return;
        };
        self.palette.close();
        self.new_conn = Some(NewConnectionForm::from_host(host));
    }

    pub fn open_settings(&mut self) {
        if self.new_conn.is_some()
            || self.settings_open
            || self.prompt.is_some()
            || self.confirm.is_some()
        {
            return;
        }
        self.palette.close();
        self.settings_open = true;
        self.local_shells = crate::local_shell::LocalShell::discover_shells();
        // Initialize edit fields with current values
        self.settings.font_size_edit = TextEdit::new(format!("{:.1}", self.settings.font_size));
        self.settings.scrollback_edit = TextEdit::new(self.settings.scrollback_lines.to_string());
        self.settings.font_family_edit = TextEdit::new(self.settings.font_family.clone());
        self.settings.encoding_edit = TextEdit::new(self.settings.encoding.clone());
        self.settings.ssh_config_path_edit = TextEdit::new(self.settings.ssh_config_path.clone());
        self.settings.download_dir = self.main.sftp.download_dir.clone();
        self.main.sftp.download_dir_edit = TextEdit::new(&self.main.sftp.download_dir);
    }

    pub fn close_active_tab(&mut self) {
        if let Some(id) = self.main.active_tab {
            self.close_tab(id);
        }
    }

    /// Disconnects the active tab's SSH session(s) without closing the tab.
    pub fn disconnect_active_tab(&mut self) {
        if let Some(tab) = self.active_tab() {
            tab.term.disconnect();
            if let Some(right) = &tab.term_right {
                right.disconnect();
            }
        }
    }

    pub fn close_tab(&mut self, id: TabId) {
        let Some(pos) = self.main.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let tab = self.main.tabs.remove(pos);
        tab.term.disconnect();
        if let Some(right) = &tab.term_right {
            right.disconnect();
        }
        for item in &mut self.main.transfers {
            if item.tab_id == id
                && matches!(
                    item.status,
                    TransferStatus::Running | TransferStatus::Queued
                )
            {
                item.status = TransferStatus::Failed("标签页已关闭".into());
                item.speed.clear();
                item.eta = "失败".into();
            }
        }
        for host in &mut self.main.hosts {
            if host.open_tab == Some(id) {
                let replacement = self
                    .main
                    .tabs
                    .iter()
                    .find(|t| t.host_id == Some(host.id))
                    .map(|t| t.id);
                host.open_tab = replacement;
                if replacement.is_none() {
                    host.status = HostStatus::Disconnected;
                }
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

    /// Returns host entries safe to persist/export: secrets are kept only for hosts whose
    /// `persist_secrets` flag is set (in-memory runtime credentials are never mutated).
    fn hosts_for_storage(hosts: &[HostEntry]) -> Vec<HostEntry> {
        hosts
            .iter()
            .map(|h| {
                let mut copy = h.clone();
                if !h.persist_secrets {
                    copy.password.clear();
                    copy.key_passphrase.clear();
                    if let Some(jump) = copy.jump.as_mut() {
                        jump.password.clear();
                    }
                }
                copy
            })
            .collect()
    }

    /// Writes hosts, folders and id counters to the workspace file. Secrets are never written
    /// to the workspace; remembered ones are stored in the credential vault instead.
    pub fn persist_workspace(&self) -> Result<(), String> {
        let vault_path = crate::store::config_dir().join("secrets.conf");
        let mut vault = crate::secrets::SecretsVault::new(vault_path);
        vault.save_for_hosts(&self.main.hosts)?;
        let hosts = {
            let mut copy = self.main.hosts.clone();
            for h in &mut copy {
                h.password.clear();
                h.key_passphrase.clear();
                if let Some(jump) = h.jump.as_mut() {
                    jump.password.clear();
                    jump.key_passphrase.clear();
                }
            }
            copy
        };
        let data = crate::store::WorkspaceData {
            hosts,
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
        if self.settings_open
            || self.new_conn.is_some()
            || self.prompt.is_some()
            || self.confirm.is_some()
        {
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
        if self.settings_open
            || self.new_conn.is_some()
            || self.prompt.is_some()
            || self.confirm.is_some()
        {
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
        let mut persist_workspace = false;
        match prompt.action.clone() {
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
                persist_workspace = true;
            }
            PromptAction::RenameFolder { folder_id } => {
                if let Some(f) = self.main.folders.iter_mut().find(|f| f.id == folder_id) {
                    f.name = name;
                }
                persist_workspace = true;
            }
            PromptAction::RenameTab { tab_id } => {
                if let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.title = name;
                }
            }
            PromptAction::NewSftpDir { tab_id } => {
                if !valid_sftp_name(&name) {
                    prompt.error = Some("名称不能包含 / 或为 . / ..".to_string());
                    self.prompt = Some(prompt);
                    return false;
                }
                self.sftp_mkdir_in(tab_id, &name);
            }
            PromptAction::RenameSftpEntry { tab_id, from } => {
                if !valid_sftp_name(&name) {
                    prompt.error = Some("名称不能包含 / 或为 . / ..".to_string());
                    self.prompt = Some(prompt);
                    return false;
                }
                self.sftp_rename_in(tab_id, &from, &name);
            }
            PromptAction::MoveSftpEntry { tab_id, from } => {
                if name.chars().any(char::is_control) {
                    prompt.error = Some("路径包含非法字符".to_string());
                    self.prompt = Some(prompt);
                    return false;
                }
                self.sftp_move_in(tab_id, &from, &name);
            }
            PromptAction::ChmodSftpEntry { tab_id, from } => {
                let Ok(mode) = u32::from_str_radix(name.trim(), 8) else {
                    prompt.error = Some("权限须为八进制数字，例如 644 或 755".to_string());
                    self.prompt = Some(prompt);
                    return false;
                };
                if mode > 0o7777 {
                    prompt.error = Some("权限超出范围 (最大 7777)".to_string());
                    self.prompt = Some(prompt);
                    return false;
                }
                self.sftp_chmod_in(tab_id, &from, mode);
            }
        }
        if persist_workspace {
            self.persist_workspace_quiet();
        }
        true
    }

    /// Remove a host from the sidebar (and close all tabs opened for it).
    pub fn delete_host(&mut self, host_id: HostId) {
        if let Some(pos) = self.main.hosts.iter().position(|h| h.id == host_id) {
            self.main.hosts.remove(pos);
            let tab_ids: Vec<TabId> = self
                .main
                .tabs
                .iter()
                .filter(|t| t.host_id == Some(host_id))
                .map(|t| t.id)
                .collect();
            for tab_id in tab_ids {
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

        if self
            .main
            .selected_host
            .is_none_or(|h| self.main.hosts.iter().all(|x| x.id != h))
        {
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
        if out.contains(&folder_id) {
            return;
        }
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
            let insert_idx = if src_idx < target_idx {
                target_idx - 1
            } else {
                target_idx
            };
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
        let _ = self.connect_host_inner(host_id, false);
    }

    fn connect_host_inner(&mut self, host_id: HostId, restoring: bool) -> Option<TabId> {
        let host_idx = self.main.hosts.iter().position(|h| h.id == host_id)?;
        self.main.selected_host = Some(host_id);
        let (cols, lines) = self.term_viewport_cells;
        let mut target = self.main.hosts[host_idx].to_target(cols, lines);
        target.agent_forwarding = self.settings.agent_forwarding;
        let label = format!("{}@{}:{}", target.username, target.host, target.port);
        let title = self.main.hosts[host_idx].name.clone();
        let username_host = format!(
            "{}@{}",
            self.main.hosts[host_idx].username, self.main.hosts[host_idx].host
        );
        if !restoring {
            self.main.hosts[host_idx].last_used = now_unix();
        }
        let id = self.push_ssh_tab(
            target.clone(),
            title,
            label,
            username_host,
            Some(target),
            Some(host_id),
        );
        self.main.hosts[host_idx].open_tab = Some(id);
        self.main.hosts[host_idx].status = HostStatus::Connecting;
        if !restoring {
            self.persist_workspace_quiet();
        }
        Some(id)
    }

    fn push_ssh_tab(
        &mut self,
        target: SshTarget,
        title: String,
        target_label: String,
        username_host: String,
        source_target: Option<SshTarget>,
        host_id: Option<HostId>,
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
            split: false,
            focus_right: false,
            cols,
            lines,
            zmodem: ZmodemState::Idle,
            zmodem_detail: String::new(),
            zmodem_speed: String::new(),
            zmodem_notice: None,
            zm_cfg_sent: None,
            zm_cfg_sent_right: None,
            zm_pane_right: false,
            target_label,
            username_host,
            source_target,
            host_id,
            is_local: false,
            pending_split: false,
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
            split: false,
            focus_right: false,
            cols,
            lines,
            zmodem: ZmodemState::Idle,
            zmodem_detail: String::new(),
            zmodem_speed: String::new(),
            zmodem_notice: None,
            zm_cfg_sent: None,
            zm_cfg_sent_right: None,
            zm_pane_right: false,
            target_label: target_label.to_string(),
            username_host,
            source_target: None,
            host_id: None,
            is_local: false,
            pending_split: false,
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
        let config = crate::vt::VtTermConfig::new(
            cols,
            lines,
            &self.settings.font_family,
            self.settings.scrollback_lines,
            palette.text,
            palette.bg,
        );
        let waker = self
            .waker_slot
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().cloned());
        let mut term = TermHandle::local_shell(
            config,
            (!self.settings.local_shell_command.is_empty())
                .then_some(self.settings.local_shell_command.as_str()),
            waker,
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
            split: false,
            focus_right: false,
            cols,
            lines,
            zmodem: ZmodemState::Idle,
            zmodem_detail: String::new(),
            zmodem_speed: String::new(),
            zmodem_notice: None,
            zm_cfg_sent: None,
            zm_cfg_sent_right: None,
            zm_pane_right: false,
            target_label: "本地终端".to_string(),
            username_host,
            source_target: None,
            host_id: None,
            is_local: true,
            pending_split: false,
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
            let new_id = self.push_ssh_tab(
                target.clone(),
                title,
                label,
                user_host,
                Some(target),
                self.main.tabs[idx].host_id,
            );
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
                crate::vt::VtTermConfig::new(
                    cols,
                    lines,
                    &self.settings.font_family,
                    self.settings.scrollback_lines,
                    palette.text,
                    palette.bg,
                ),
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
                split: false,
                focus_right: false,
                cols,
                lines,
                zmodem: ZmodemState::Idle,
                zmodem_detail: String::new(),
                zmodem_speed: String::new(),
                zmodem_notice: None,
                zm_cfg_sent: None,
                zm_cfg_sent_right: None,
                zm_pane_right: false,
                target_label: label,
                username_host: user_host,
                source_target: self.main.tabs[idx].source_target.clone(),
                host_id: self.main.tabs[idx].host_id,
                is_local: false,
                pending_split: false,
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
        if let Some(id) = self.main.active_tab {
            self.split_tab(id);
        }
    }

    fn split_tab(&mut self, tab_id: TabId) {
        let Some(tab_idx) = self.main.tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        let (cols, lines) = self.term_viewport_cells;
        if self.main.tabs[tab_idx].split {
            // Already split; toggle off and restore the left pane to the full viewport.
            self.main.tabs[tab_idx].split = false;
            self.main.tabs[tab_idx].pending_split = false;
            self.main.tabs[tab_idx].focus_right = false;
            self.main.tabs[tab_idx].term_right = None;
            self.main.tabs[tab_idx].conn_right = None;
            self.main.tabs[tab_idx].zm_cfg_sent_right = None;
            self.main.tabs[tab_idx].zm_pane_right = false;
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
                crate::vt::VtTermConfig::new(
                    cols,
                    lines,
                    &self.settings.font_family,
                    self.settings.scrollback_lines,
                    palette.text,
                    palette.bg,
                ),
                &self.waker_slot,
            );
            apply_term_style(&mut right_term, &self.settings, &palette);
            self.main.tabs[tab_idx].term_right = Some(right_term);
            self.main.tabs[tab_idx].conn_right = Some(ConnectionStatus::Connecting);
            self.main.tabs[tab_idx].zm_cfg_sent_right = None;
            self.main.tabs[tab_idx].split = true;
            self.main.tabs[tab_idx].pending_split = false;
            self.main.tabs[tab_idx].focus_right = false;
        }
    }

    /// Completes splits requested by session restore once their connection is up.
    fn sync_pending_splits(&mut self) {
        let ids: Vec<TabId> = self
            .main
            .tabs
            .iter()
            .filter(|t| {
                t.pending_split
                    && !t.split
                    && t.conn == ConnectionStatus::Connected
                    && t.term.session.is_some()
            })
            .map(|t| t.id)
            .collect();
        for id in ids {
            self.split_tab(id);
        }
    }

    pub fn selection_bg_color(&self) -> Color {
        self.resolve_palette().accent.alpha(0.28)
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
        // Multi-line paste can execute unintended commands; require explicit confirmation.
        if text.contains('\n') || text.contains('\r') {
            let lines = text.lines().count().max(1);
            let preview: String = text.chars().take(200).collect();
            self.confirm = Some(ConfirmDialog {
                title: "确认粘贴多行文本".to_string(),
                message: format!(
                    "即将向终端粘贴 {lines} 行文本：\n{}{}",
                    preview.replace('\r', "\\r").replace('\n', "\\n"),
                    if text.chars().count() > 200 {
                        "…"
                    } else {
                        ""
                    }
                ),
                confirm_label: "粘贴".to_string(),
                action: ConfirmAction::PasteText {
                    tab_id,
                    text: text.to_string(),
                },
            });
            return;
        }
        self.paste_text_confirmed(tab_id, text);
    }

    fn paste_text_confirmed(&mut self, tab_id: TabId, text: &str) {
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
            let bracketed = term.bracketed_paste();
            let payload = if bracketed {
                let mut bytes = Vec::with_capacity(text.len() + 12);
                bytes.extend_from_slice(b"\x1b[200~");
                bytes.extend_from_slice(text.as_bytes());
                bytes.extend_from_slice(b"\x1b[201~");
                bytes
            } else {
                text.as_bytes().to_vec()
            };
            term.send_input(payload);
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
        clicks: u32,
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
            term.begin_pointer_selection(row, col, clicks);
        }
    }

    pub fn pane_size(&self, tab_id: TabId, right: bool) -> Option<(u16, u16)> {
        let tab = self.main.tabs.iter().find(|t| t.id == tab_id)?;
        let term = if right {
            tab.term_right.as_ref()?
        } else {
            &tab.term
        };
        Some(term.pane_size())
    }

    pub fn pane_scroll_info(&self, tab_id: TabId, right: bool) -> Option<(usize, usize, u16)> {
        let tab = self.main.tabs.iter().find(|t| t.id == tab_id)?;
        let term = if right {
            tab.term_right.as_ref()?
        } else {
            &tab.term
        };
        Some(term.scroll_info())
    }

    /// Sets a pane's scroll position from a bottom-relative ratio (0 = bottom, 1 = top).
    pub fn scroll_pane_ratio(&mut self, tab_id: TabId, right: bool, ratio_bottom: f32) -> bool {
        let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        let term = if right {
            tab.term_right.as_mut()
        } else {
            Some(&mut tab.term)
        };
        let Some(term) = term else {
            return false;
        };
        let (_, history, _) = term.scroll_info();
        let target = (ratio_bottom.clamp(0.0, 1.0) * history as f32).round() as usize;
        term.set_scroll_offset(target)
    }

    pub fn pane_mouse_mode(&self, tab_id: TabId, right: bool) -> MouseMode {
        let Some(tab) = self.main.tabs.iter().find(|t| t.id == tab_id) else {
            return MouseMode::default();
        };
        let term = if right {
            tab.term_right.as_ref()
        } else {
            Some(&tab.term)
        };
        term.map(|t| t.mouse_mode()).unwrap_or_default()
    }

    pub fn pane_hyperlink_at(
        &self,
        tab_id: TabId,
        right: bool,
        row: u16,
        col: u16,
    ) -> Option<String> {
        let tab = self.main.tabs.iter().find(|t| t.id == tab_id)?;
        let term = if right {
            tab.term_right.as_ref()?
        } else {
            &tab.term
        };
        term.hyperlink_at(row, col)
    }

    pub fn send_pane_mouse_report(
        &mut self,
        tab_id: TabId,
        right: bool,
        button: u8,
        col: u16,
        row: u16,
        release: bool,
    ) -> bool {
        let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        let term = if right {
            tab.term_right.as_mut()
        } else {
            Some(&mut tab.term)
        };
        let Some(term) = term else {
            return false;
        };
        let sgr = term.mouse_mode().sgr;
        term.send_mouse_report(button, col, row, release, sgr);
        true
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
                let last_used = existing.last_used;
                *existing = HostEntry {
                    folder_id,
                    favorite,
                    recent,
                    status,
                    open_tab,
                    last_used,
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
        // In-memory credentials stay available for the current session; `persist_workspace`
        // redacts them for hosts with `persist_secrets == false` on every write/export.
        if connect {
            self.connect_host(host_id);
        }
        self.persist_workspace_quiet();
        true
    }

    /// Imports concrete hosts from OpenSSH config text, skipping duplicates. Persists the
    /// workspace and returns how many new hosts were added.
    pub fn import_ssh_config_text(&mut self, text: &str) -> usize {
        let parsed = crate::ssh_config::parse_ssh_config(text);
        let mut added = 0usize;
        for h in parsed {
            let duplicate = self.main.hosts.iter().any(|existing| {
                existing.host == h.host && existing.port == h.port && existing.username == h.user
            });
            if duplicate {
                continue;
            }
            let id = self.next_host_id;
            self.next_host_id += 1;
            let mut jump = h
                .proxy_jump
                .as_deref()
                .and_then(|spec| parse_jump_spec(spec, &h.user, ""));
            // Reuse the imported identity file for the bastion when none was specified.
            let (auth, key_path) = match h.identity_file {
                Some(path) => {
                    if let Some(j) = jump.as_mut() {
                        j.auth = AuthMethod::PrivateKey;
                        j.key_path = crate::store::expand_tilde(&path);
                    }
                    (AuthMethod::PrivateKey, path)
                }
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
                keepalive: self.settings.keepalive,
                accept_unknown_host: false,
                strict_host_key: self.settings.strict_host_key,
                ..HostEntry::default()
            });
            added += 1;
        }
        if added > 0 {
            self.persist_workspace_quiet();
        }
        added
    }

    /// Imports hosts from the configured OpenSSH config (`~/.ssh/config` by default).
    pub fn import_ssh_config(&mut self) -> Result<usize, String> {
        let path = self
            .settings
            .resolved_ssh_config_path()
            .ok_or_else(|| "无法确定用户主目录".to_string())?;
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("无法读取 {}: {e}", path.display()))?;
        if crate::ssh_config::parse_ssh_config(&text).is_empty() {
            return Err(format!("{} 中没有可导入的 Host 配置", path.display()));
        }
        Ok(self.import_ssh_config_text(&text))
    }

    /// Exports the workspace (hosts + folders) to JSON in the config directory. Secrets
    /// are included only when `settings.export_include_secrets` is enabled.
    pub fn export_workspace_file(&self) -> Result<std::path::PathBuf, String> {
        let data = crate::store::WorkspaceData {
            hosts: Self::hosts_for_storage(&self.main.hosts),
            folders: self.main.folders.clone(),
            next_host_id: self.next_host_id,
            next_folder_id: self.main.next_folder_id,
        };
        crate::store::export_workspace_json(&data, self.settings.export_include_secrets)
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
            tab.sftp.pending_list_path = Some(path.clone());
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
        self.sftp_click_entry(index, false);
    }

    /// Handles a click on a file row: plain click opens directories or selects one file;
    /// `multi` (Ctrl/Cmd-click) toggles the row in the multi-selection.
    pub fn sftp_click_entry(&mut self, index: usize, multi: bool) {
        let target = {
            let Some(tab) = self.active_tab() else { return };
            let Some(entry) = tab.sftp.files.get(index) else {
                return;
            };
            if entry.kind == FileKind::Dir && !multi {
                Some(posix_join(&tab.sftp.cwd, &entry.name))
            } else {
                None
            }
        };
        match target {
            Some(path) => self.sftp_go_to(path),
            None => {
                if let Some(tab) = self.active_tab_mut() {
                    if multi {
                        if let Some(pos) = tab.sftp.selected.iter().position(|i| *i == index) {
                            tab.sftp.selected.remove(pos);
                        } else {
                            tab.sftp.selected.push(index);
                        }
                    } else {
                        tab.sftp.selected = vec![index];
                    }
                }
            }
        }
    }

    pub fn sftp_select(&mut self, index: usize) {
        if let Some(tab) = self.active_tab_mut() {
            tab.sftp.selected = vec![index];
        }
    }

    fn sftp_selected_entries(&self) -> Vec<(String, bool)> {
        let Some(tab) = self.active_tab() else {
            return Vec::new();
        };
        tab.sftp
            .selected
            .iter()
            .filter_map(|idx| tab.sftp.files.get(*idx))
            .map(|e| (e.name.clone(), e.kind == FileKind::Dir))
            .collect()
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

    fn effective_download_dir(&self) -> String {
        let dir = self.main.sftp.download_dir.trim();
        if dir.is_empty() {
            crate::store::default_download_dir()
                .to_string_lossy()
                .into_owned()
        } else {
            dir.to_string()
        }
    }

    pub fn sftp_upload_local(&mut self, local: std::path::PathBuf) {
        let Some(tab_id) = self.main.active_tab else {
            return;
        };
        if self.sftp_tab_zmodem_busy(tab_id) {
            self.set_sftp_error(
                tab_id,
                "ZMODEM 传输进行中，同一标签页不允许同时发起 SFTP 传输（互斥保护）",
            );
            return;
        }
        let Some(name) = local.file_name().map(|s| s.to_string_lossy().to_string()) else {
            return;
        };
        if !valid_sftp_name(&name) {
            self.set_sftp_error(tab_id, "本地文件名包含 SFTP 不支持的字符");
            return;
        }
        if local.is_dir() {
            self.sftp_upload_local_dir(tab_id, &local);
            return;
        }
        let Some((cwd, files, session_ready)) =
            self.main.tabs.iter().find(|t| t.id == tab_id).map(|t| {
                (
                    t.sftp.cwd.clone(),
                    t.sftp
                        .files
                        .iter()
                        .map(|f| f.name.clone())
                        .collect::<Vec<_>>(),
                    t.term.session.is_some(),
                )
            })
        else {
            return;
        };
        if !session_ready {
            self.set_sftp_error(tab_id, "SFTP 会话未就绪");
            return;
        }
        if let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.sftp.error = None;
        }
        let remote = posix_join(&cwd, &name);
        let exists = files.iter().any(|f| f == &name);
        if exists {
            match self.settings.overwrite_policy {
                OverwritePolicy::Overwrite => {
                    self.enqueue_transfer(tab_id, name, true, local, remote, true);
                }
                OverwritePolicy::Skip => {
                    self.set_sftp_error(tab_id, &format!("{name} 已存在，已按覆盖策略跳过"));
                }
                OverwritePolicy::Ask => {
                    self.confirm = Some(ConfirmDialog {
                        title: "覆盖远程文件".to_string(),
                        message: format!("远程目录中已存在 {name}，是否覆盖？"),
                        confirm_label: "覆盖".to_string(),
                        action: ConfirmAction::OverwriteUpload {
                            tab_id,
                            local,
                            name,
                            remote,
                        },
                    });
                }
            }
            return;
        }
        self.enqueue_transfer(tab_id, name, true, local, remote, false);
    }

    /// Recursively uploads a local directory into the current remote directory.
    fn sftp_upload_local_dir(&mut self, tab_id: TabId, root: &std::path::Path) {
        let Some(root_name) = root.file_name().map(|s| s.to_string_lossy().to_string()) else {
            return;
        };
        if !valid_sftp_name(&root_name) {
            self.set_sftp_error(tab_id, "目录名包含 SFTP 不支持的字符");
            return;
        }
        let Some(cwd) = self
            .main
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| t.sftp.cwd.clone())
        else {
            return;
        };
        let overwrite = self.settings.overwrite_policy == OverwritePolicy::Overwrite;
        let mut files = Vec::new();
        collect_local_files(root, &root_name, &mut files);
        if files.is_empty() {
            self.set_sftp_error(tab_id, "本地目录为空");
            return;
        }
        for (local_path, relative) in files {
            let name = local_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let base = cwd.trim_end_matches('/');
            let remote = format!("{base}/{relative}");
            if let Some(parent_remote) = remote.rsplit_once('/').map(|(d, _)| d.to_string())
                && parent_remote != cwd
                && let Some(session) = self
                    .main
                    .tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .and_then(|t| t.term.session.as_ref())
            {
                let _ = session.sftp_tx.send(SftpCommand::Mkdir {
                    path: parent_remote,
                });
            }
            self.enqueue_transfer(tab_id, name, true, local_path, remote, overwrite);
        }
    }

    pub fn sftp_download_selected(&mut self) {
        let Some(tab_id) = self.main.active_tab else {
            return;
        };
        let download_dir = self.effective_download_dir();
        let items: Vec<(String, std::path::PathBuf)> = {
            let Some(tab) = self.main.tabs.iter().find(|t| t.id == tab_id) else {
                return;
            };
            tab.sftp
                .selected
                .iter()
                .filter_map(|idx| tab.sftp.files.get(*idx))
                .filter(|f| f.kind == FileKind::File)
                .map(|f| {
                    (
                        f.name.clone(),
                        std::path::PathBuf::from(&download_dir).join(&f.name),
                    )
                })
                .collect()
        };
        if items.is_empty() {
            self.set_sftp_error(tab_id, "请先在文件列表中选择一个要下载的文件");
            return;
        }
        self.request_downloads(tab_id, items);
    }

    pub fn sftp_download_named(&mut self, name: &str, local: std::path::PathBuf) {
        let Some(tab_id) = self.main.active_tab else {
            return;
        };
        self.request_downloads(tab_id, vec![(name.to_string(), local)]);
    }

    /// Applies the overwrite policy to download destinations and enqueues or confirms.
    fn request_downloads(&mut self, tab_id: TabId, items: Vec<(String, std::path::PathBuf)>) {
        if self.sftp_tab_zmodem_busy(tab_id) {
            self.set_sftp_error(
                tab_id,
                "ZMODEM 传输进行中，同一标签页不允许同时发起 SFTP 传输（互斥保护）",
            );
            return;
        }
        if let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.sftp.error = None;
        }
        let policy = self.settings.overwrite_policy;
        let mut enqueue_now = Vec::new();
        let mut collisions = Vec::new();
        let mut skipped = 0usize;
        for (name, local) in items {
            if local.exists() {
                match policy {
                    OverwritePolicy::Overwrite => enqueue_now.push((name, local)),
                    OverwritePolicy::Skip => skipped += 1,
                    OverwritePolicy::Ask => collisions.push((name, local)),
                }
            } else {
                enqueue_now.push((name, local));
            }
        }
        for (name, local) in enqueue_now {
            self.enqueue_download_raw(tab_id, name, local);
        }
        if skipped > 0 {
            self.set_sftp_error(tab_id, &format!("已跳过 {skipped} 个已存在的本地文件"));
        }
        if !collisions.is_empty() {
            let names: Vec<String> = collisions.iter().map(|(n, _)| n.clone()).collect();
            self.confirm = Some(ConfirmDialog {
                title: "覆盖本地文件".to_string(),
                message: format!("以下本地文件已存在：\n{}\n\n是否覆盖？", names.join("、")),
                confirm_label: "覆盖".to_string(),
                action: ConfirmAction::OverwriteDownloads {
                    tab_id,
                    items: collisions,
                },
            });
        }
    }

    fn enqueue_download_raw(&mut self, tab_id: TabId, name: String, local: std::path::PathBuf) {
        if !valid_sftp_name(&name) {
            self.set_sftp_error(tab_id, "远程文件名包含非法字符");
            return;
        }
        let Some(cwd) = self
            .main
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| t.sftp.cwd.clone())
        else {
            return;
        };
        let remote = posix_join(&cwd, &name);
        self.enqueue_transfer(tab_id, name, false, local, remote, true);
    }

    fn enqueue_transfer(
        &mut self,
        tab_id: TabId,
        name: String,
        is_upload: bool,
        local: std::path::PathBuf,
        remote: String,
        overwrite: bool,
    ) {
        let has_session = self
            .main
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .is_some_and(|t| t.term.session.is_some());
        if !has_session {
            self.set_sftp_error(tab_id, "SFTP 会话未就绪");
            return;
        }
        let id = self.next_transfer_id;
        self.next_transfer_id += 1;
        self.main.transfers.push(TransferState {
            id,
            tab_id,
            name,
            is_upload,
            local,
            remote,
            overwrite,
            progress: 0.0,
            speed: String::new(),
            eta: "排队中".into(),
            status: TransferStatus::Queued,
        });
        // Bound transfer history so long sessions do not accumulate unbounded UI rows.
        const MAX_TRANSFER_HISTORY: usize = 64;
        if self.main.transfers.len() > MAX_TRANSFER_HISTORY {
            let excess = self.main.transfers.len() - MAX_TRANSFER_HISTORY;
            let mut removed = 0;
            self.main.transfers.retain(|t| {
                if removed < excess
                    && matches!(
                        t.status,
                        TransferStatus::Done
                            | TransferStatus::Cancelled
                            | TransferStatus::Failed(_)
                    )
                {
                    removed += 1;
                    false
                } else {
                    true
                }
            });
        }
        self.dispatch_sftp_transfers(tab_id);
    }

    /// Starts queued transfers for a tab up to the configured concurrency limit.
    fn dispatch_sftp_transfers(&mut self, tab_id: TabId) {
        let limit = self.settings.sftp_concurrency.clamp(1, 16) as usize;
        let tx = match self
            .main
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.term.session.as_ref())
        {
            Some(session) => session.sftp_tx.clone(),
            None => {
                for item in self
                    .main
                    .transfers
                    .iter_mut()
                    .filter(|t| t.tab_id == tab_id && t.status == TransferStatus::Queued)
                {
                    item.status = TransferStatus::Failed("会话已断开".into());
                    item.eta = "失败".into();
                }
                return;
            }
        };
        let download_dir = self.effective_download_dir();
        let running = self
            .main
            .transfers
            .iter()
            .filter(|t| t.tab_id == tab_id && t.status == TransferStatus::Running)
            .count();
        let mut slots = limit.saturating_sub(running);
        if slots == 0 {
            return;
        }
        let queued: Vec<u64> = self
            .main
            .transfers
            .iter()
            .filter(|t| t.tab_id == tab_id && t.status == TransferStatus::Queued)
            .map(|t| t.id)
            .collect();
        for id in queued {
            if slots == 0 {
                break;
            }
            let Some(item) = self.main.transfers.iter_mut().find(|t| t.id == id) else {
                continue;
            };
            let cmd = if item.is_upload {
                SftpCommand::Upload {
                    id,
                    local: item.local.clone(),
                    remote: item.remote.clone(),
                    overwrite: item.overwrite,
                }
            } else {
                SftpCommand::Download {
                    id,
                    remote: item.remote.clone(),
                    local: item.local.clone(),
                    download_root: std::path::PathBuf::from(&download_dir),
                }
            };
            match tx.send(cmd) {
                Ok(()) => {
                    item.status = TransferStatus::Running;
                    item.eta = "计算中…".into();
                    item.speed = "0 B/s".into();
                    slots -= 1;
                }
                Err(_) => {
                    item.status = TransferStatus::Failed("SFTP 通道已关闭".into());
                    item.eta = "失败".into();
                }
            }
        }
    }

    fn sftp_tab_zmodem_busy(&self, tab_id: TabId) -> bool {
        self.main
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .is_some_and(|t| t.zmodem.is_busy())
    }

    fn set_sftp_error(&mut self, tab_id: TabId, msg: &str) {
        if let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.sftp.error = Some(msg.to_string());
        }
    }

    /// Opens the prompt to create a remote directory in the active tab.
    pub fn sftp_request_mkdir(&mut self) {
        let Some(tab_id) = self.main.active_tab else {
            return;
        };
        if !self
            .main
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .is_some_and(|t| t.sftp.ready)
        {
            return;
        }
        self.prompt = Some(PromptDialog {
            title: "新建远程文件夹".to_string(),
            placeholder: "文件夹名称".to_string(),
            edit: TextEdit::new(""),
            action: PromptAction::NewSftpDir { tab_id },
            error: None,
        });
    }

    pub fn sftp_mkdir_in(&mut self, tab_id: TabId, name: &str) {
        if !valid_sftp_name(name) {
            self.set_sftp_error(tab_id, "名称包含非法字符");
            return;
        }
        let ctx = self
            .main
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| {
                let session = t.term.session.as_ref()?;
                Some((session.sftp_tx.clone(), posix_join(&t.sftp.cwd, name)))
            });
        let Some((tx, path)) = ctx else {
            self.set_sftp_error(tab_id, "SFTP 会话未就绪");
            return;
        };
        let _ = tx.send(SftpCommand::Mkdir { path });
    }

    /// Opens the rename prompt for the single selected remote entry.
    pub fn sftp_request_rename(&mut self) {
        let Some(tab_id) = self.main.active_tab else {
            return;
        };
        let selected = self.sftp_selected_entries();
        if selected.len() != 1 {
            self.set_sftp_error(tab_id, "请选择一个要重命名的项目");
            return;
        }
        let (from, _) = selected[0].clone();
        self.prompt = Some(PromptDialog {
            title: "重命名远程项目".to_string(),
            placeholder: "新名称".to_string(),
            edit: TextEdit::new(from.clone()),
            action: PromptAction::RenameSftpEntry { tab_id, from },
            error: None,
        });
    }

    pub fn sftp_rename_in(&mut self, tab_id: TabId, from: &str, to: &str) {
        if !valid_sftp_name(to) {
            self.set_sftp_error(tab_id, "新名称包含非法字符");
            return;
        }
        let ctx = self
            .main
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| {
                let session = t.term.session.as_ref()?;
                Some((
                    session.sftp_tx.clone(),
                    posix_join(&t.sftp.cwd, from),
                    posix_join(&t.sftp.cwd, to),
                ))
            });
        let Some((tx, from_path, to_path)) = ctx else {
            self.set_sftp_error(tab_id, "SFTP 会话未就绪");
            return;
        };
        if from_path == to_path {
            return;
        }
        let _ = tx.send(SftpCommand::Rename {
            from: from_path,
            to: to_path,
        });
    }

    /// Opens the prompt to move the selected remote entry to another remote path.
    pub fn sftp_request_move(&mut self) {
        let Some(tab_id) = self.main.active_tab else {
            return;
        };
        let selected = self.sftp_selected_entries();
        if selected.len() != 1 {
            self.set_sftp_error(tab_id, "请选择一个要移动的项目");
            return;
        }
        let (from, _) = selected[0].clone();
        let current = self
            .active_tab()
            .map(|t| posix_join(&t.sftp.cwd, &from))
            .unwrap_or_else(|| from.clone());
        self.prompt = Some(PromptDialog {
            title: "移动远程项目".to_string(),
            placeholder: "目标绝对路径（也可填新名称）".to_string(),
            edit: TextEdit::new(current),
            action: PromptAction::MoveSftpEntry { tab_id, from },
            error: None,
        });
    }

    /// Opens the prompt to change permissions (octal) of the selected remote entry.
    pub fn sftp_request_chmod(&mut self) {
        let Some(tab_id) = self.main.active_tab else {
            return;
        };
        let selected = self.sftp_selected_entries();
        if selected.len() != 1 {
            self.set_sftp_error(tab_id, "请选择一个要修改权限的项目");
            return;
        }
        let (from, is_dir) = selected[0].clone();
        self.prompt = Some(PromptDialog {
            title: "修改权限 (chmod)".to_string(),
            placeholder: "八进制权限，例如 644 或 755".to_string(),
            edit: TextEdit::new(if is_dir { "755" } else { "644" }),
            action: PromptAction::ChmodSftpEntry { tab_id, from },
            error: None,
        });
    }

    /// Normalizes a user-supplied remote path relative to `cwd`, rejecting traversal or
    /// control characters. Returns `None` when invalid.
    fn normalize_remote_target(cwd: &str, input: &str) -> Option<String> {
        let text = input.trim();
        if text.is_empty() || text.chars().any(|c| c.is_control() || c == '\\') {
            return None;
        }
        let raw = if text.starts_with('/') {
            text.to_string()
        } else if cwd.is_empty() || cwd == "/" {
            format!("/{text}")
        } else {
            format!("{}/{}", cwd.trim_end_matches('/'), text)
        };
        let mut segments: Vec<&str> = Vec::new();
        for seg in raw.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    segments.pop();
                }
                s => segments.push(s),
            }
        }
        Some(format!("/{}", segments.join("/")))
    }

    pub fn sftp_move_in(&mut self, tab_id: TabId, from: &str, to: &str) {
        let ctx = self
            .main
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| {
                let session = t.term.session.as_ref()?;
                let from_path = posix_join(&t.sftp.cwd, from);
                let to_path = Self::normalize_remote_target(&t.sftp.cwd, to)?;
                Some((session.sftp_tx.clone(), from_path, to_path))
            });
        let Some((tx, from_path, to_path)) = ctx else {
            self.set_sftp_error(tab_id, "目标路径非法或会话未就绪");
            return;
        };
        if from_path == to_path {
            return;
        }
        let _ = tx.send(SftpCommand::Rename {
            from: from_path,
            to: to_path,
        });
    }

    pub fn sftp_chmod_in(&mut self, tab_id: TabId, from: &str, mode: u32) {
        let ctx = self
            .main
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| {
                let session = t.term.session.as_ref()?;
                Some((session.sftp_tx.clone(), posix_join(&t.sftp.cwd, from)))
            });
        let Some((tx, path)) = ctx else {
            self.set_sftp_error(tab_id, "SFTP 会话未就绪");
            return;
        };
        let _ = tx.send(SftpCommand::Chmod { path, mode });
    }

    /// Opens a confirmation dialog to delete the selected remote entries.
    pub fn sftp_delete_selected(&mut self) {
        let Some(tab_id) = self.main.active_tab else {
            return;
        };
        let items = self.sftp_selected_entries();
        if items.is_empty() {
            self.set_sftp_error(tab_id, "请先选择要删除的文件或目录");
            return;
        }
        let names: Vec<String> = items.iter().map(|(n, _)| n.clone()).collect();
        self.confirm = Some(ConfirmDialog {
            title: "删除远程文件".to_string(),
            message: format!("确定要删除以下项目吗？\n{}", names.join("、")),
            confirm_label: "删除".to_string(),
            action: ConfirmAction::DeleteSftp { tab_id, items },
        });
    }

    fn sftp_remove_items(&mut self, tab_id: TabId, items: &[(String, bool)]) {
        let ctx = self
            .main
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| {
                let session = t.term.session.as_ref()?;
                Some((session.sftp_tx.clone(), t.sftp.cwd.clone()))
            });
        let Some((tx, cwd)) = ctx else {
            self.set_sftp_error(tab_id, "SFTP 会话未就绪");
            return;
        };
        for (name, is_dir) in items {
            let _ = tx.send(SftpCommand::Remove {
                path: posix_join(&cwd, name),
                is_dir: *is_dir,
            });
        }
    }

    pub fn cancel_confirm(&mut self) {
        self.confirm = None;
    }

    /// Applies the active confirmation dialog. Returns `false` when no dialog is open.
    pub fn accept_confirm(&mut self) -> bool {
        let Some(dialog) = self.confirm.take() else {
            return false;
        };
        match dialog.action {
            ConfirmAction::DeleteSftp { tab_id, items } => {
                self.sftp_remove_items(tab_id, &items);
            }
            ConfirmAction::OverwriteDownloads { tab_id, items } => {
                if self.sftp_tab_zmodem_busy(tab_id) {
                    self.set_sftp_error(tab_id, "ZMODEM 传输进行中，无法开始 SFTP 下载");
                } else {
                    for (name, local) in items {
                        self.enqueue_download_raw(tab_id, name, local);
                    }
                }
            }
            ConfirmAction::TrustHostKey {
                tab_id,
                host,
                port,
                algorithm,
                base64_key,
            } => {
                let path = crate::known_hosts::KnownHosts::default_store()
                    .path()
                    .clone();
                if let Err(e) = crate::known_hosts::record_confirmed_key(
                    &path,
                    &host,
                    port,
                    &algorithm,
                    &base64_key,
                ) {
                    if let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.conn = ConnectionStatus::Error(e);
                    }
                } else {
                    self.reconnect_tab(tab_id);
                }
            }
            ConfirmAction::PasteText { tab_id, text } => {
                self.paste_text_confirmed(tab_id, &text);
            }
            ConfirmAction::OverwriteUpload {
                tab_id,
                local,
                name,
                remote,
            } => {
                if self.sftp_tab_zmodem_busy(tab_id) {
                    self.set_sftp_error(tab_id, "ZMODEM 传输进行中，无法开始 SFTP 上传");
                } else {
                    self.enqueue_transfer(tab_id, name, true, local, remote, true);
                }
            }
        }
        true
    }

    pub fn cancel_transfer(&mut self, id: u64) {
        let info = self
            .main
            .transfers
            .iter()
            .find(|t| t.id == id)
            .map(|t| (t.tab_id, t.status.clone()));
        let Some((tab_id, status)) = info else { return };
        match status {
            TransferStatus::Running => {
                if let Some(tab) = self.main.tabs.iter().find(|t| t.id == tab_id)
                    && let Some(session) = &tab.term.session
                {
                    session.sftp_cancel(id);
                }
            }
            TransferStatus::Queued => {
                if let Some(item) = self.main.transfers.iter_mut().find(|t| t.id == id) {
                    item.status = TransferStatus::Cancelled;
                    item.eta = "已取消".into();
                    item.speed.clear();
                }
            }
            _ => {
                self.main.transfers.retain(|t| t.id != id);
            }
        }
    }

    pub fn sftp_running_on_tab(&self, tab_id: TabId) -> bool {
        self.main.transfers.iter().any(|t| {
            t.tab_id == tab_id
                && matches!(t.status, TransferStatus::Running | TransferStatus::Queued)
        })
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
            let right = tab.zm_pane_right;
            if let Some(session) = tab.session_for_pane(right) {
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
            let right = tab.zm_pane_right;
            if let Some(session) = tab.session_for_pane(right) {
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

    #[cfg(test)]
    fn apply_zm_event(&mut self, tab_id: TabId, ev: ZmTransportEvent) -> bool {
        self.apply_zm_event_for(tab_id, false, ev)
    }

    fn apply_zm_event_for(
        &mut self,
        tab_id: TabId,
        from_right: bool,
        ev: ZmTransportEvent,
    ) -> bool {
        let sftp_busy = self.sftp_running_on_tab(tab_id);
        if sftp_busy
            && matches!(
                ev,
                ZmTransportEvent::Detected { .. } | ZmTransportEvent::FileStarted { .. }
            )
        {
            // Mutual exclusion: refuse to run ZMODEM alongside SFTP on the same tab.
            if let Some(tab) = self.main.tabs.iter().find(|t| t.id == tab_id)
                && let Some(session) = tab.session_for_pane(from_right)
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
                tab.zm_pane_right = from_right;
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
                    // Ignore responses for directories the user has already navigated away from.
                    if tab.sftp.pending_list_path.as_deref() != Some(path.as_str()) {
                        return false;
                    }
                    tab.sftp.cwd = path;
                    tab.sftp.pending_list_path = None;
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
                    tab.sftp.selected.clear();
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
                let tab = if let Some(item) = self.main.transfers.iter_mut().find(|t| t.id == id) {
                    item.progress = 1.0;
                    item.speed.clear();
                    item.eta = "已完成".into();
                    item.status = TransferStatus::Done;
                    Some(item.tab_id)
                } else {
                    None
                };
                if let Some(tab) = tab {
                    self.dispatch_sftp_transfers(tab);
                    return true;
                }
            }
            SftpEvent::Cancelled { id } => {
                let tab = if let Some(item) = self.main.transfers.iter_mut().find(|t| t.id == id) {
                    item.speed.clear();
                    item.eta = "已取消".into();
                    item.status = TransferStatus::Cancelled;
                    Some(item.tab_id)
                } else {
                    None
                };
                if let Some(tab) = tab {
                    self.dispatch_sftp_transfers(tab);
                    return true;
                }
            }
            SftpEvent::Failed { context, id, error } => {
                let mut dispatched = None;
                if let Some(tid) = id
                    && let Some(item) = self.main.transfers.iter_mut().find(|t| t.id == tid)
                {
                    item.eta = "失败".into();
                    item.status = TransferStatus::Failed(error.clone());
                    dispatched = Some(item.tab_id);
                }
                if context != "upload"
                    && context != "download"
                    && let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == tab_id)
                {
                    tab.sftp.loading = false;
                    if context == "list" {
                        tab.sftp.pending_list_path = None;
                    }
                    tab.sftp.error = Some(error.clone());
                }
                self.toasts.push(
                    anomaly_rune_ui::Toast::danger(format!("SFTP {context} 失败"))
                        .description(error),
                    tx,
                );
                if let Some(tab) = dispatched {
                    self.dispatch_sftp_transfers(tab);
                }
                return true;
            }
            SftpEvent::OperationOk { context } => {
                let _ = context;
                let target = self
                    .main
                    .tabs
                    .iter_mut()
                    .find(|t| t.id == tab_id)
                    .and_then(|tab| {
                        tab.sftp.error = None;
                        let session = tab.term.session.as_ref()?;
                        let path = if tab.sftp.cwd.is_empty() {
                            tab.sftp.home.clone()
                        } else {
                            tab.sftp.cwd.clone()
                        };
                        tab.sftp.loading = true;
                        tab.sftp.pending_list_path = Some(path.clone());
                        Some((session.sftp_tx.clone(), path))
                    });
                if let Some((tx, path)) = target {
                    let _ = tx.send(SftpCommand::List { path });
                    return true;
                }
            }
        }
        false
    }

    /// Whether the terminal caret should be drawn at the current logical clock.
    pub fn cursor_blink_on(&self) -> bool {
        !self.settings.cursor_blink
            || ((self.now * CURSOR_BLINK_HZ).rem_euclid(1.0)) < CURSOR_BLINK_ON_DUTY
    }

    /// Logical-clock time of the next blink phase boundary after `now`.
    fn next_cursor_blink_deadline(now: f64) -> f64 {
        let phase = (now * CURSOR_BLINK_HZ).rem_euclid(1.0);
        let until_flip = if phase < CURSOR_BLINK_ON_DUTY {
            CURSOR_BLINK_ON_DUTY - phase
        } else {
            1.0 - phase
        };
        now + (until_flip / CURSOR_BLINK_HZ).max(0.001)
    }

    pub fn pump(&mut self, now: f64, tx: &mut Tx) -> bool {
        self.now = now;
        let mut changed = false;
        // Persist settings whenever they change (even if the window closes while the
        // settings modal is still open).
        let settings_sig = self.settings.serialized();
        if settings_sig != self.settings_persist_sig && self.settings.persist().is_ok() {
            self.settings_persist_sig = settings_sig;
        }
        // Global search overlay belongs to one tab; reset it when the active tab changes.
        if self.search_open {
            if self.search_tab != self.main.active_tab {
                if let Some(old_tab) = self.search_tab
                    && let Some(tab) = self.main.tabs.iter_mut().find(|t| t.id == old_tab)
                {
                    tab.clear_search();
                }
                self.search_open = false;
                self.search_edit = TextEdit::new("");
                self.search_tab = None;
                changed = true;
            }
        } else {
            self.search_tab = self.main.active_tab;
        }
        // Rune only commits a view when poll returns true, so blink phases must
        // both arm a wake and report the state flip here.
        let blink_on = self.cursor_blink_on();
        changed |= blink_on != self.blink_on;
        self.blink_on = blink_on;
        if self.settings.cursor_blink && self.active_tab().is_some() {
            tx.wake_at_key(CURSOR_BLINK_WAKE, Self::next_cursor_blink_deadline(now));
        } else {
            tx.cancel_wake(CURSOR_BLINK_WAKE);
        }
        // Measured cell width depends on the resolved font; refresh styles when fonts load.
        let font_epoch = rune::text::font_epoch();
        if font_epoch != self.font_epoch {
            self.font_epoch = font_epoch;
            self.sync_appearance();
            changed = true;
        }
        let mut host_status_updates: Vec<(HostId, HostStatus)> = Vec::new();
        let mut sftp_events: Vec<(TabId, SftpEvent)> = Vec::new();
        let mut zm_events: Vec<(TabId, bool, ZmTransportEvent)> = Vec::new();
        for tab in &mut self.main.tabs {
            let mut pane_output = false;
            let mut left_output = false;
            let mut conn = tab.conn.clone();
            if tab.term.pump(&mut conn) {
                changed = true;
                pane_output = true;
                left_output = true;
            }
            if tab.term.take_bell() {
                self.bell_flash_until = now + 0.15;
                changed = true;
            }
            // Scan terminal output for trigger matches only when new output arrived
            // and at least one trigger is configured (avoids per-poll whole-screen joins).
            if left_output && !tab.triggers.is_empty() && !tab.term.text_lines.is_empty() {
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
                zm_events.push((tab.id, false, ev));
            }
            // Pump right pane if split
            if let Some(right) = &mut tab.term_right {
                let mut right_conn = tab
                    .conn_right
                    .clone()
                    .unwrap_or(ConnectionStatus::Disconnected);
                if right.pump(&mut right_conn) {
                    changed = true;
                    pane_output = true;
                }
                if right.take_bell() {
                    self.bell_flash_until = now + 0.15;
                    changed = true;
                }
                // The split right pane is not an SFTP pane; ignore its subsystem events.
                let _ = right.drain_sftp();
                for ev in right.drain_zm() {
                    zm_events.push((tab.id, true, ev));
                }
                if right_conn
                    != tab
                        .conn_right
                        .clone()
                        .unwrap_or(ConnectionStatus::Disconnected)
                {
                    tab.conn_right = Some(right_conn.clone());
                    changed = true;
                }
                // Host key check result for right pane
                if let Some(result) = right.host_key_result.take() {
                    match &result {
                        crate::known_hosts::HostKeyCheckResult::Added { fingerprint } => {
                            self.toasts.push(
                                anomaly_rune_ui::Toast::warning("主机密钥已添加").description(
                                    format!(
                                        "右侧窗格 {} 的主机密钥 ({}) 保存到 known_hosts",
                                        tab.target_label, fingerprint
                                    ),
                                ),
                                tx,
                            );
                            changed = true;
                        }
                        crate::known_hosts::HostKeyCheckResult::RejectedMismatch {
                            fingerprint,
                            saved_fingerprints,
                        } => {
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
                        crate::known_hosts::HostKeyCheckResult::PendingConfirmation {
                            fingerprint,
                            host,
                            port,
                            algorithm,
                            base64_key,
                        } => {
                            self.confirm = Some(ConfirmDialog {
                                title: "确认未知主机密钥".to_string(),
                                message: format!(
                                    "{}（{}:{}）首次连接，主机密钥指纹：\n{}\n\n确认信任并保存到 known_hosts？",
                                    tab.target_label, host, port, fingerprint
                                ),
                                confirm_label: "信任并重连".to_string(),
                                action: ConfirmAction::TrustHostKey {
                                    tab_id: tab.id,
                                    host: host.clone(),
                                    port: *port,
                                    algorithm: algorithm.clone(),
                                    base64_key: base64_key.clone(),
                                },
                            });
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
                            anomaly_rune_ui::Toast::warning("主机密钥已添加").description(format!(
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
                    crate::known_hosts::HostKeyCheckResult::RejectedMismatch {
                        fingerprint,
                        saved_fingerprints,
                    } => {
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
                    crate::known_hosts::HostKeyCheckResult::PendingConfirmation {
                        fingerprint,
                        host,
                        port,
                        algorithm,
                        base64_key,
                    } => {
                        self.confirm = Some(ConfirmDialog {
                            title: "确认未知主机密钥".to_string(),
                            message: format!(
                                "{}（{}:{}）首次连接，主机密钥指纹：\n{}\n\n确认信任并保存到 known_hosts？",
                                tab.target_label, host, port, fingerprint
                            ),
                            confirm_label: "信任并重连".to_string(),
                            action: ConfirmAction::TrustHostKey {
                                tab_id: tab.id,
                                host: host.clone(),
                                port: *port,
                                algorithm: algorithm.clone(),
                                base64_key: base64_key.clone(),
                            },
                        });
                        changed = true;
                    }
                }
            }
            if pane_output {
                tab.refresh_search_after_output();
            }
            if let Some(hid) = tab.host_id {
                let new_status = match tab.conn {
                    ConnectionStatus::Connected => HostStatus::Connected,
                    ConnectionStatus::Connecting => HostStatus::Connecting,
                    ConnectionStatus::Disconnected | ConnectionStatus::Error(_) => {
                        HostStatus::Disconnected
                    }
                };
                host_status_updates.push((hid, new_status));
            }
        }
        // Aggregate all tabs of a host (multiple tabs can share one host id).
        let mut merged_status: std::collections::HashMap<HostId, HostStatus> =
            std::collections::HashMap::new();
        let priority = |s: HostStatus| match s {
            HostStatus::Connected => 3,
            HostStatus::Connecting => 2,
            HostStatus::Disconnected => 1,
        };
        for (hid, status) in host_status_updates {
            merged_status
                .entry(hid)
                .and_modify(|cur| {
                    if priority(status) > priority(*cur) {
                        *cur = status;
                    }
                })
                .or_insert(status);
        }
        for (hid, new_status) in merged_status {
            if let Some(h) = self.main.hosts.iter_mut().find(|h| h.id == hid)
                && h.status != new_status
            {
                h.status = new_status;
                changed = true;
            }
        }
        for (tab_id, ev) in sftp_events {
            changed |= self.apply_sftp_event(tab_id, ev, tx);
        }
        for (tab_id, from_right, ev) in zm_events {
            changed |= self.apply_zm_event_for(tab_id, from_right, ev);
        }
        // Sync per-tab sniffer policy: disabled while SFTP is transferring on that tab, and when
        // the user turned ZMODEM auto-sniffing off in Settings.
        let busy_tab_ids: std::collections::HashSet<TabId> = self
            .main
            .transfers
            .iter()
            .filter(|t| matches!(t.status, TransferStatus::Running | TransferStatus::Queued))
            .map(|t| t.tab_id)
            .collect();
        let download_dir = self.effective_download_dir();
        for tab in &mut self.main.tabs {
            let want_enabled = self.settings.zmodem_enabled && !busy_tab_ids.contains(&tab.id);
            let want_dir = download_dir.clone();
            let desired = (want_enabled, want_dir.clone());
            if tab.zm_cfg_sent.as_ref() != Some(&desired)
                && let Some(session) = &tab.term.session
            {
                session.zmodem_config(want_enabled, std::path::PathBuf::from(&want_dir));
                tab.zm_cfg_sent = Some(desired.clone());
            }
            if let Some(right) = &tab.term_right
                && tab.zm_cfg_sent_right.as_ref() != Some(&desired)
                && let Some(session) = &right.session
            {
                session.zmodem_config(want_enabled, std::path::PathBuf::from(&want_dir));
                tab.zm_cfg_sent_right = Some(desired);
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
            tab.sftp.pending_list_path = Some(path.clone());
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
        // Complete splits requested by session restore once connections are ready.
        self.sync_pending_splits();
        // Persist open-tab layout when it changed (throttled naturally by comparison).
        if self.settings.restore_session {
            let encoded = self.session_snapshot_encoded();
            if encoded != self.last_session_sig {
                let data = self.session_snapshot();
                if crate::store::save_session(&data).is_ok() {
                    self.last_session_sig = encoded;
                }
            }
        }
        changed
    }
}

/// Collects files under `root` as `(absolute_path, relative/posix/path)`.
fn collect_local_files(
    dir: &std::path::Path,
    prefix: &str,
    out: &mut Vec<(std::path::PathBuf, String)>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !valid_sftp_name(&name) {
            continue;
        }
        let path = entry.path();
        let relative = format!("{prefix}/{name}");
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir {
            collect_local_files(&path, &relative, out);
        } else if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            out.push((path, relative));
        }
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
            local: std::path::PathBuf::new(),
            remote: String::new(),
            overwrite: false,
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
        let mut s = AppState::new();
        // Unit-test fixture: production startup begins with an empty workspace.
        s.main.hosts.push(HostEntry {
            id: 4,
            name: "test-host".into(),
            host: "192.0.2.1".into(),
            ..HostEntry::default()
        });
        s.main.folders.push(FolderEntry {
            id: 1000,
            name: "test-folder".into(),
            parent_id: None,
            expanded: true,
        });
        s.next_host_id = 100;
        s.main.next_folder_id = 1002;
        s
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
            f.strict_host_key = true;
            f.keepalive = false;
        }
        assert!(s.save_new_connection(false));
        assert!(s.new_conn.is_none());
        assert_eq!(
            s.main.hosts.len(),
            initial_count,
            "edit must not add a host"
        );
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
    fn unchecked_save_to_keychain_does_not_persist_secrets() {
        let mut s = fresh_state("keychain-opt-out");
        s.open_new_connection();
        {
            let f = s.new_conn.as_mut().unwrap();
            f.name = TextEdit::new("secret-host");
            f.host = TextEdit::new("192.0.2.9");
            f.username = TextEdit::new("ops");
            f.password = TextEdit::new("super-secret");
            f.key_passphrase = TextEdit::new("pass-secret");
            f.jump_spec = TextEdit::new("jump@192.0.2.10:22");
            f.jump_password = TextEdit::new("jump-secret");
            f.save_to_keychain = false;
        }
        assert!(s.save_new_connection(false));
        let h = s
            .main
            .hosts
            .iter()
            .find(|h| h.name == "secret-host")
            .unwrap();
        let hid = h.id;
        assert_eq!(h.password, "super-secret", "in-memory credential is usable");
        assert_eq!(
            h.jump.as_ref().unwrap().password,
            "jump-secret",
            "in-memory jump credential is usable"
        );
        let reloaded = AppState::new();
        let h2 = reloaded
            .main
            .hosts
            .iter()
            .find(|h| h.name == "secret-host")
            .unwrap();
        assert!(
            h2.password.is_empty(),
            "unchecked checkbox must not persist password"
        );
        assert!(h2.jump.as_ref().unwrap().password.is_empty());
        let raw = std::fs::read_to_string(crate::store::workspace_path()).unwrap();
        assert!(!raw.contains("super-secret"));
        // Any later workspace mutation must keep redacting the in-memory secrets.
        s.toggle_folder(1000);
        s.move_host_to_folder(hid, Some(1000));
        let raw_after = std::fs::read_to_string(crate::store::workspace_path()).unwrap();
        assert!(
            !raw_after.contains("super-secret")
                && !raw_after.contains("pass-secret")
                && !raw_after.contains("jump-secret"),
            "later persists must still redact secrets: {raw_after}"
        );
        assert_eq!(
            s.main.hosts.iter().find(|x| x.id == hid).unwrap().password,
            "super-secret",
            "redaction must never mutate the runtime copy"
        );
        // Export with include_secrets=true must also respect the per-host opt-out.
        s.settings.export_include_secrets = true;
        let export = std::fs::read_to_string(s.export_workspace_file().unwrap()).unwrap();
        assert!(!export.contains("super-secret") && !export.contains("jump-secret"));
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
        s.settings.strict_host_key = true;
        s.settings.keepalive = false;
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
        assert!(
            !alpha.accept_unknown_host,
            "imported hosts must follow the strict host-key setting"
        );
        assert!(!alpha.keepalive);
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
            split: true,
            focus_right: false,
            cols: 80,
            lines: 24,
            zmodem: ZmodemState::Idle,
            zmodem_detail: String::new(),
            zmodem_speed: String::new(),
            zmodem_notice: None,
            zm_cfg_sent: None,
            zm_cfg_sent_right: None,
            zm_pane_right: false,
            target_label: "test".into(),
            username_host: "test".into(),
            source_target: None,
            host_id: None,
            is_local: false,
            pending_split: false,
            sel_all: false,
            search_query: None,
            search_matches: Vec::new(),
            search_current: 0,
            triggers: crate::trigger::TriggerEngine::default(),
        };
        s.main.tabs.push(tab);
        s.main.active_tab = Some(1);

        assert!(
            s.active_tab()
                .unwrap()
                .focused_term()
                .text_lines
                .iter()
                .any(|l| l.contains("left only"))
        );
        assert!(s.toggle_split_focus());
        assert!(s.active_tab().unwrap().focus_right);
        assert!(
            s.active_tab()
                .unwrap()
                .focused_term()
                .text_lines
                .iter()
                .any(|l| l.contains("right text"))
        );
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

    fn make_closed_port_host(s: &mut AppState) {
        if let Some(h) = s.main.hosts.iter_mut().find(|h| h.id == 4) {
            h.host = "127.0.0.1".into();
            h.port = 1;
            h.auth = AuthMethod::Password;
            h.password = "x".into();
        }
    }

    #[test]
    fn session_persists_and_restores_tabs() {
        let mut s = fresh_state("session-restore");
        make_closed_port_host(&mut s);
        let t1 = s.connect_host_inner(4, false).expect("first tab");
        if let Some(tab) = s.main.tabs.iter_mut().find(|t| t.id == t1) {
            tab.title = "custom-name".into();
        }
        let t2 = s.connect_host_inner(4, false).expect("second tab");
        if let Some(tab) = s.main.tabs.iter_mut().find(|t| t.id == t2) {
            tab.pending_split = true;
        }
        s.main.active_tab = Some(t2);
        s.save_session_now();
        let saved = crate::store::load_session().expect("session file");
        assert_eq!(saved.tabs.len(), 2);
        assert_eq!(saved.active, Some(1));
        assert!(saved.tabs[1].split);

        let mut restored = AppState::new();
        assert_eq!(restored.main.tabs.len(), 2, "tabs restored on startup");
        assert_eq!(restored.main.tabs[0].title, "custom-name");
        assert_eq!(restored.main.tabs[0].host_id, Some(4));
        assert!(restored.main.tabs[1].pending_split);
        assert_eq!(
            restored.main.active_tab,
            Some(restored.main.tabs[1].id),
            "active tab restored"
        );
        for id in restored.main.tabs.iter().map(|t| t.id).collect::<Vec<_>>() {
            restored.close_tab(id);
        }
        for id in s.main.tabs.iter().map(|t| t.id).collect::<Vec<_>>() {
            s.close_tab(id);
        }
    }

    #[test]
    fn reconnect_replaces_session_and_is_explicit() {
        let mut s = fresh_state("reconnect");
        make_closed_port_host(&mut s);
        let id = s.connect_host_inner(4, false).expect("tab");
        if let Some(tab) = s.main.tabs.iter_mut().find(|t| t.id == id) {
            tab.term.feed(b"OLD_MARKER");
            assert!(tab.term.text_lines.iter().any(|l| l.contains("OLD_MARKER")));
        }
        assert!(!s.reconnect_tab(9999), "unknown tab does nothing");
        assert!(s.reconnect_tab(id));
        let tab = s.active_tab().unwrap();
        assert_eq!(tab.id, id, "reconnect keeps tab identity");
        assert_eq!(tab.conn, ConnectionStatus::Connecting);
        assert_eq!(tab.host_id, Some(4));
        assert!(
            !tab.term.text_lines.iter().any(|l| l.contains("OLD_MARKER")),
            "reconnect starts a fresh terminal session"
        );
        s.close_tab(id);
    }

    #[test]
    fn quick_connect_creates_ephemeral_tab_and_validates_spec() {
        let mut s = fresh_state("quick-connect");
        assert!(s.quick_connect("").is_err());
        assert!(s.quick_connect("host:notaport").is_err());
        let id = s.quick_connect("alice@127.0.0.1:1").expect("valid spec");
        let tab = s.main.tabs.iter().find(|t| t.id == id).unwrap();
        assert_eq!(tab.title, "alice@127.0.0.1");
        assert_eq!(tab.username_host, "alice@127.0.0.1");
        assert_eq!(tab.target_label, "alice@127.0.0.1:1");
        assert_eq!(tab.host_id, None);
        assert_eq!(tab.source_target.as_ref().unwrap().port, 1);
        s.close_tab(id);
    }

    #[test]
    fn tab_rename_prompt_updates_title() {
        let mut s = fresh_state("tab-rename");
        let id = s.open_offline_tab("orig", "test", b"");
        s.open_rename_tab(id);
        assert!(s.prompt.is_some());
        s.prompt.as_mut().unwrap().edit = TextEdit::new("新标签");
        assert!(s.confirm_prompt());
        assert_eq!(
            s.main.tabs.iter().find(|t| t.id == id).unwrap().title,
            "新标签"
        );
    }

    #[test]
    fn sidebar_tree_can_sort_by_recent_usage() {
        let mut hosts = vec![
            HostEntry {
                id: 1,
                name: "a".into(),
                ..HostEntry::default()
            },
            HostEntry {
                id: 2,
                name: "b".into(),
                last_used: 300,
                ..HostEntry::default()
            },
            HostEntry {
                id: 3,
                name: "c".into(),
                last_used: 100,
                ..HostEntry::default()
            },
        ];
        let tree = AppState::build_sidebar_tree_sorted(&[], &hosts, None, true);
        let ids: Vec<u64> = tree
            .iter()
            .filter_map(|(n, _)| match n {
                SidebarTreeNode::Host(id) => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec![2, 3, 1]);
        let tree = AppState::build_sidebar_tree_sorted(&[], &hosts, None, false);
        let ids: Vec<u64> = tree
            .iter()
            .filter_map(|(n, _)| match n {
                SidebarTreeNode::Host(id) => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec![1, 2, 3]);
        hosts.clear();
    }

    fn sftp_test_tab(
        s: &mut AppState,
        name: &str,
    ) -> (TabId, tokio::sync::mpsc::UnboundedReceiver<SftpCommand>) {
        let id = s.open_offline_tab(name, "test", b"");
        let (handle, _cmd_rx, sftp_rx) = crate::transport::test_session_handle();
        if let Some(tab) = s.main.tabs.iter_mut().find(|t| t.id == id) {
            tab.term.session = Some(handle);
            tab.sftp.cwd = "/remote".into();
        }
        (id, sftp_rx)
    }

    #[test]
    fn sftp_transfer_queue_respects_concurrency() {
        let mut s = fresh_state("sftp-queue");
        let (id, mut sftp_rx) = sftp_test_tab(&mut s, "queue");
        s.settings.sftp_concurrency = 2;
        let dir = std::env::temp_dir().join(format!("zzzterm-sftp-queue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..4 {
            s.sftp_download_named(&format!("f{i}.txt"), dir.join(format!("f{i}.txt")));
        }
        let counts = |s: &AppState, st: &TransferStatus| {
            s.main.transfers.iter().filter(|t| &t.status == st).count()
        };
        assert_eq!(counts(&s, &TransferStatus::Running), 2);
        assert_eq!(counts(&s, &TransferStatus::Queued), 2);
        assert!(sftp_rx.try_recv().is_ok());
        assert!(sftp_rx.try_recv().is_ok());
        assert!(
            sftp_rx.try_recv().is_err(),
            "only concurrency-limit commands sent"
        );

        let first_done = s
            .main
            .transfers
            .iter()
            .find(|t| t.status == TransferStatus::Running)
            .unwrap()
            .id;
        let mut tx = Tx::default();
        assert!(s.apply_sftp_event(id, SftpEvent::Done { id: first_done }, &mut tx));
        assert_eq!(counts(&s, &TransferStatus::Running), 2);
        assert_eq!(counts(&s, &TransferStatus::Queued), 1);
        assert!(
            sftp_rx.try_recv().is_ok(),
            "next queued transfer dispatched"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sftp_overwrite_policy_skip_ask_confirm_and_overwrite() {
        let mut s = fresh_state("sftp-overwrite");
        let (_id, mut sftp_rx) = sftp_test_tab(&mut s, "overwrite");
        let dir =
            std::env::temp_dir().join(format!("zzzterm-sftp-overwrite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("existing.txt");
        std::fs::write(&local, b"old").unwrap();

        s.settings.overwrite_policy = OverwritePolicy::Skip;
        s.sftp_download_named("existing.txt", local.clone());
        assert!(s.main.transfers.is_empty());
        assert!(
            s.active_tab()
                .unwrap()
                .sftp
                .error
                .as_deref()
                .unwrap_or("")
                .contains("跳过")
        );

        s.settings.overwrite_policy = OverwritePolicy::Ask;
        s.sftp_download_named("existing.txt", local.clone());
        assert!(s.main.transfers.is_empty());
        assert!(matches!(
            s.confirm.as_ref().map(|c| &c.action),
            Some(ConfirmAction::OverwriteDownloads { .. })
        ));
        assert!(s.accept_confirm());
        assert_eq!(s.main.transfers.len(), 1);
        assert!(matches!(
            s.main.transfers[0].status,
            TransferStatus::Running | TransferStatus::Queued
        ));

        s.settings.overwrite_policy = OverwritePolicy::Overwrite;
        s.sftp_download_named("existing.txt", local.clone());
        assert_eq!(s.main.transfers.len(), 2);

        // Upload collision: remote list already has `dup.txt`.
        let upload_local = dir.join("dup.txt");
        std::fs::write(&upload_local, b"new").unwrap();
        s.main.tabs[0].sftp.files.push(FileEntry {
            kind: FileKind::File,
            name: "dup.txt".into(),
            meta: "3 B".into(),
        });
        s.settings.overwrite_policy = OverwritePolicy::Ask;
        s.sftp_upload_local(upload_local.clone());
        assert!(matches!(
            s.confirm.as_ref().map(|c| &c.action),
            Some(ConfirmAction::OverwriteUpload { .. })
        ));
        assert!(s.accept_confirm());
        assert_eq!(s.main.transfers.len(), 3);
        assert!(s.main.transfers[2].is_upload);
        // Drain queued/running command channel and clean up.
        while sftp_rx.try_recv().is_ok() {}
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sftp_remote_operations_and_refresh_events() {
        let mut s = fresh_state("sftp-ops");
        let (id, mut sftp_rx) = sftp_test_tab(&mut s, "ops");
        s.sftp_mkdir_in(id, "logs");
        match sftp_rx.try_recv().unwrap() {
            SftpCommand::Mkdir { path } => assert_eq!(path, "/remote/logs"),
            other => panic!("expected Mkdir, got {other:?}"),
        }
        s.sftp_rename_in(id, "a.txt", "b.txt");
        match sftp_rx.try_recv().unwrap() {
            SftpCommand::Rename { from, to } => {
                assert_eq!(from, "/remote/a.txt");
                assert_eq!(to, "/remote/b.txt");
            }
            other => panic!("expected Rename, got {other:?}"),
        }
        s.main.tabs[0].sftp.files = vec![
            FileEntry {
                kind: FileKind::File,
                name: "a.txt".into(),
                meta: "1 B".into(),
            },
            FileEntry {
                kind: FileKind::Dir,
                name: "old".into(),
                meta: "目录".into(),
            },
        ];
        s.main.tabs[0].sftp.selected = vec![0, 1];
        s.sftp_delete_selected();
        assert!(matches!(
            s.confirm.as_ref().map(|c| &c.action),
            Some(ConfirmAction::DeleteSftp { .. })
        ));
        assert!(s.accept_confirm());
        let mut removed = Vec::new();
        while let Ok(cmd) = sftp_rx.try_recv() {
            if let SftpCommand::Remove { path, is_dir } = cmd {
                removed.push((path, is_dir));
            }
        }
        assert_eq!(
            removed,
            vec![
                ("/remote/a.txt".to_string(), false),
                ("/remote/old".to_string(), true)
            ]
        );
        // OperationOk triggers a directory refresh.
        let mut tx = Tx::default();
        assert!(s.apply_sftp_event(
            id,
            SftpEvent::OperationOk {
                context: "mkdir".into()
            },
            &mut tx
        ));
        match sftp_rx.try_recv() {
            Ok(SftpCommand::List { path }) => assert_eq!(path, "/remote"),
            other => panic!("expected List refresh, got {other:?}"),
        }
        assert!(s.active_tab().unwrap().sftp.loading);
    }

    #[test]
    fn mouse_report_routing_and_settings_persistence() {
        let mut s = fresh_state("mouse-settings");
        let id = s.open_offline_tab("mouse", "test", b"");
        let (handle, mut cmd_rx, _sftp_rx) = crate::transport::test_session_handle();
        if let Some(tab) = s.main.tabs.iter_mut().find(|t| t.id == id) {
            tab.term.session = Some(handle);
            tab.term.feed(b"\x1b[?1000h\x1b[?1006h");
        }
        assert!(s.pane_mouse_mode(id, false).enabled);
        assert!(s.pane_mouse_mode(id, false).sgr);
        assert!(s.send_pane_mouse_report(id, false, 0, 2, 3, false));
        match cmd_rx.try_recv() {
            Ok(crate::transport::TransportCommand::Input(bytes)) => {
                assert_eq!(String::from_utf8_lossy(&bytes), "\x1b[<0;3;4M");
            }
            other => panic!("expected mouse report input, got {other:?}"),
        }

        s.settings.sort_by_recent = true;
        s.settings.overwrite_policy = OverwritePolicy::Skip;
        s.settings.ssh_config_path = "~/custom_ssh_config".into();
        s.settings.export_include_secrets = true;
        s.settings.download_dir = "/tmp/zzzterm-downloads".into();
        let mut tx = Tx::default();
        s.pump(0.0, &mut tx);
        let loaded = SettingsState::load();
        assert!(loaded.sort_by_recent);
        assert_eq!(loaded.overwrite_policy, OverwritePolicy::Skip);
        assert_eq!(loaded.ssh_config_path, "~/custom_ssh_config");
        assert!(loaded.export_include_secrets);
        assert_eq!(
            loaded.download_dir, "/tmp/zzzterm-downloads",
            "settings changes must persist on the next pump without closing the modal"
        );
        let reloaded = AppState::new();
        assert_eq!(reloaded.main.sftp.download_dir, "/tmp/zzzterm-downloads");
    }

    #[test]
    fn custom_ssh_config_path_import_and_export_workspace() {
        let mut s = fresh_state("ssh-import-export");
        let dir = std::env::temp_dir().join(format!("zzzterm-ssh-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("config");
        std::fs::write(&cfg, "Host custombox\n  HostName 192.0.2.77\n  User bob\n").unwrap();
        s.settings.ssh_config_path = cfg.to_string_lossy().to_string();
        assert_eq!(s.import_ssh_config().unwrap(), 1);
        assert!(s.main.hosts.iter().any(|h| h.name == "custombox"));

        s.settings.export_include_secrets = false;
        let path = s.export_workspace_file().unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("custombox"));
        assert!(!text.contains("s3cret"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_highlights_survive_new_output_when_hits_are_unchanged() {
        let mut s = fresh_state("search-highlight");
        s.open_offline_tab("t", "test", b"foo\r\n");
        s.search_active("foo".into());
        assert!(s.active_tab().unwrap().term.vt.has_search_highlights());
        // Output arrives on the same line: hits are identical but feed cleared highlights.
        s.active_tab_mut().unwrap().term.feed(b"x");
        assert!(!s.active_tab().unwrap().term.vt.has_search_highlights());
        s.active_tab_mut().unwrap().refresh_search_after_output();
        assert!(
            s.active_tab().unwrap().term.vt.has_search_highlights(),
            "refresh must re-apply highlights even when matches did not change"
        );
    }

    #[test]
    fn switching_tabs_closes_search_on_the_old_tab() {
        let mut s = fresh_state("search-tab-switch");
        let t1 = s.open_offline_tab("a", "test", b"foo\r\n");
        let t2 = s.open_offline_tab("b", "test", b"bar\r\n");
        s.select_tab(t1);
        s.search_tab = Some(t1);
        s.search_open = true;
        s.search_active("foo".into());
        assert!(
            s.main
                .tabs
                .iter()
                .find(|t| t.id == t1)
                .unwrap()
                .search_query
                .is_some()
        );
        s.select_tab(t2);
        let mut tx = Tx::default();
        s.pump(0.0, &mut tx);
        assert!(!s.search_open);
        let old = s.main.tabs.iter().find(|t| t.id == t1).unwrap();
        assert!(
            old.search_query.is_none() && old.search_matches.is_empty(),
            "old tab search state must be cleared when switching tabs"
        );
    }

    #[test]
    fn stale_sftp_list_response_does_not_overwrite_current_directory() {
        let mut s = fresh_state("sftp-list-race");
        let (id, mut sftp_rx) = sftp_test_tab(&mut s, "race");
        s.main.active_tab = Some(id);
        s.sftp_request_list("/a".into());
        s.sftp_request_list("/b".into());
        assert_eq!(s.main.tabs[0].sftp.pending_list_path.as_deref(), Some("/b"));
        while sftp_rx.try_recv().is_ok() {}
        let mut tx = Tx::default();
        let entry = crate::transport::SftpEntry {
            name: "x".into(),
            is_dir: false,
            size: Some(1),
            mtime: None,
        };
        assert!(!s.apply_sftp_event(
            id,
            SftpEvent::List {
                path: "/a".into(),
                entries: vec![entry.clone()],
            },
            &mut tx
        ));
        assert_eq!(s.main.tabs[0].sftp.cwd, "/remote", "stale list ignored");
        assert!(s.apply_sftp_event(
            id,
            SftpEvent::List {
                path: "/b".into(),
                entries: vec![entry],
            },
            &mut tx
        ));
        assert_eq!(s.main.tabs[0].sftp.cwd, "/b");
        assert!(s.main.tabs[0].sftp.pending_list_path.is_none());
    }

    #[test]
    fn confirming_overwrite_download_is_blocked_while_zmodem_is_active() {
        let mut s = fresh_state("overwrite-zmodem");
        let (id, _sftp_rx) = sftp_test_tab(&mut s, "busy");
        s.main.active_tab = Some(id);
        s.main.tabs[0].zmodem = ZmodemState::Offering;
        s.confirm = Some(ConfirmDialog {
            title: "覆盖".into(),
            message: "m".into(),
            confirm_label: "覆盖".into(),
            action: ConfirmAction::OverwriteDownloads {
                tab_id: id,
                items: vec![("a.txt".into(), std::path::PathBuf::from("/tmp/zzz-a.txt"))],
            },
        });
        assert!(s.accept_confirm());
        assert!(s.main.transfers.is_empty());
        assert!(
            s.main.tabs[0]
                .sftp
                .error
                .as_deref()
                .unwrap_or("")
                .contains("ZMODEM")
        );
    }

    #[test]
    fn multiple_tabs_for_one_host_close_and_delete_together() {
        let mut s = fresh_state("multi-host-tabs");
        let hid = s.main.hosts[0].id;
        let t1 = s.open_offline_tab("one", "test", b"");
        let t2 = s.open_offline_tab("two", "test", b"");
        for tab in &mut s.main.tabs {
            if tab.id == t1 || tab.id == t2 {
                tab.host_id = Some(hid);
            }
            if tab.id == t2 {
                tab.conn = ConnectionStatus::Connected;
            }
        }
        s.main.hosts[0].open_tab = Some(t1);
        let mut tx = Tx::default();
        s.pump(0.0, &mut tx);
        assert_eq!(s.main.hosts[0].status, HostStatus::Connected);
        s.close_tab(t1);
        assert_eq!(
            s.main.hosts[0].open_tab,
            Some(t2),
            "closing one tab must repoint open_tab to the remaining tab"
        );
        s.delete_host(hid);
        assert!(!s.main.tabs.iter().any(|t| t.host_id == Some(hid)));
    }

    #[test]
    fn disconnect_active_tab_sends_disconnect_without_closing_tab() {
        let mut s = fresh_state("disconnect-tab");
        let id = s.open_offline_tab("d", "test", b"");
        let (handle, mut cmd_rx, _sftp_rx) = crate::transport::test_session_handle();
        s.main
            .tabs
            .iter_mut()
            .find(|t| t.id == id)
            .unwrap()
            .term
            .session = Some(handle);
        s.main.active_tab = Some(id);
        s.disconnect_active_tab();
        assert!(
            matches!(
                cmd_rx.try_recv(),
                Ok(crate::transport::TransportCommand::Disconnect)
            ),
            "disconnect command should be sent to the active session"
        );
        assert!(s.main.tabs.iter().any(|t| t.id == id));
    }

    #[test]
    fn split_pane_zmodem_events_route_to_the_right_session_and_receive_config() {
        let mut s = fresh_state("split-zmodem");
        let id = s.open_offline_tab("split", "test", b"");
        let (left_handle, mut left_cmd_rx, _sftp_l) = crate::transport::test_session_handle();
        let (right_handle, mut right_cmd_rx, _sftp_r) = crate::transport::test_session_handle();
        let tab = s.main.tabs.iter_mut().find(|t| t.id == id).unwrap();
        tab.term.session = Some(left_handle);
        let mut right = offline_term(b"right\r\n");
        right.session = Some(right_handle);
        tab.term_right = Some(right);
        tab.split = true;
        s.main.active_tab = Some(id);

        let mut tx = Tx::default();
        s.pump(0.0, &mut tx);
        let right_got_config = std::iter::from_fn(|| right_cmd_rx.try_recv().ok())
            .any(|cmd| matches!(cmd, crate::transport::TransportCommand::ZmodemConfig { .. }));
        assert!(
            right_got_config,
            "split right pane must receive ZmodemConfig"
        );

        assert!(s.apply_zm_event_for(
            id,
            true,
            ZmTransportEvent::Detected {
                kind: ZmInitKind::ZrqInit
            }
        ));
        assert!(s.main.tabs[0].zm_pane_right);
        s.zmodem_cancel();
        let right_cancel = std::iter::from_fn(|| right_cmd_rx.try_recv().ok())
            .any(|cmd| matches!(cmd, crate::transport::TransportCommand::ZmodemCancel));
        let left_cancel = std::iter::from_fn(|| left_cmd_rx.try_recv().ok())
            .any(|cmd| matches!(cmd, crate::transport::TransportCommand::ZmodemCancel));
        assert!(
            right_cancel,
            "cancel must go to the pane that owns the session"
        );
        assert!(!left_cancel);
    }

    #[test]
    fn folder_cycles_from_live_state_delete_without_hanging() {
        let mut s = fresh_state("folder-cycle-live");
        s.main.folders.push(FolderEntry {
            id: 2001,
            name: "a".into(),
            parent_id: Some(2002),
            expanded: true,
        });
        s.main.folders.push(FolderEntry {
            id: 2002,
            name: "b".into(),
            parent_id: Some(2001),
            expanded: true,
        });
        s.delete_folder(2001);
        assert!(!s.main.folders.iter().any(|f| f.id == 2001 || f.id == 2002));
    }

    #[test]
    fn remembered_secrets_use_vault_and_never_workspace_plaintext() {
        let mut s = fresh_state("vault-persist");
        s.open_new_connection();
        {
            let f = s.new_conn.as_mut().unwrap();
            f.name = TextEdit::new("vaulted-host");
            f.host = TextEdit::new("192.0.2.11");
            f.username = TextEdit::new("ops");
            f.password = TextEdit::new("vault-secret");
            f.save_to_keychain = true;
        }
        assert!(s.save_new_connection(false));
        let workspace = std::fs::read_to_string(crate::store::workspace_path()).unwrap();
        assert!(
            !workspace.contains("vault-secret"),
            "workspace.conf must never contain plaintext secrets"
        );
        let reloaded = AppState::new();
        let h = reloaded
            .main
            .hosts
            .iter()
            .find(|h| h.name == "vaulted-host")
            .unwrap();
        assert_eq!(h.password, "vault-secret");
    }

    #[test]
    fn multiline_paste_requires_confirmation_and_uses_bracketed_paste() {
        let mut s = fresh_state("paste-confirm");
        let id = s.open_offline_tab("paste", "test", b"");
        let (handle, mut cmd_rx, _sftp_rx) = crate::transport::test_session_handle();
        {
            let tab = s.main.tabs.iter_mut().find(|t| t.id == id).unwrap();
            tab.term.session = Some(handle);
            tab.term.feed(b"\x1b[?2004h");
        }
        s.paste_text_into_tab(id, "one\ntwo");
        assert!(matches!(
            s.confirm.as_ref().map(|c| &c.action),
            Some(ConfirmAction::PasteText { .. })
        ));
        assert!(
            cmd_rx.try_recv().is_err(),
            "must not paste before confirmation"
        );
        assert!(s.accept_confirm());
        let payload = match cmd_rx.try_recv().unwrap() {
            crate::transport::TransportCommand::Input(bytes) => bytes,
            other => panic!("expected input, got {other:?}"),
        };
        assert_eq!(payload, b"\x1b[200~one\ntwo\x1b[201~");

        // Single-line paste bypasses confirmation and has no bracketed wrappers when mode off.
        s.main
            .tabs
            .iter_mut()
            .find(|t| t.id == id)
            .unwrap()
            .term
            .feed(b"\x1b[?2004l");
        s.paste_text_into_tab(id, "plain");
        assert!(s.confirm.is_none());
        let payload = match cmd_rx.try_recv().unwrap() {
            crate::transport::TransportCommand::Input(bytes) => bytes,
            other => panic!("expected input, got {other:?}"),
        };
        assert_eq!(payload, b"plain");
    }

    #[test]
    fn unknown_host_key_ask_policy_confirm_records_known_hosts() {
        let mut s = fresh_state("trust-host-key");
        let id = s.open_offline_tab("trust", "test", b"");
        s.confirm = Some(ConfirmDialog {
            title: "确认未知主机密钥".into(),
            message: "m".into(),
            confirm_label: "信任并重连".into(),
            action: ConfirmAction::TrustHostKey {
                tab_id: id,
                host: "trust.example".into(),
                port: 2222,
                algorithm: "ssh-ed25519".into(),
                base64_key: "AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"
                    .into(),
            },
        });
        assert!(s.accept_confirm());
        let path = crate::store::config_dir().join("known_hosts");
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("[trust.example]:2222 ssh-ed25519 "));
        // Default host policy for hosts without auto-accept or strict is Ask.
        let host = HostEntry {
            accept_unknown_host: false,
            strict_host_key: false,
            ..HostEntry::default()
        };
        assert_eq!(host.to_target(80, 24).host_key_policy, HostKeyPolicy::Ask);
        let strict = HostEntry {
            strict_host_key: true,
            ..HostEntry::default()
        };
        assert_eq!(
            strict.to_target(80, 24).host_key_policy,
            HostKeyPolicy::Strict
        );
    }

    #[test]
    fn sftp_move_chmod_and_upload_overwrite_flag() {
        let mut s = fresh_state("sftp-move-chmod");
        let (id, mut sftp_rx) = sftp_test_tab(&mut s, "move");
        s.sftp_move_in(id, "a.txt", "sub/b.txt");
        match sftp_rx.try_recv().unwrap() {
            SftpCommand::Rename { from, to } => {
                assert_eq!(from, "/remote/a.txt");
                assert_eq!(to, "/remote/sub/b.txt");
            }
            other => panic!("expected Rename, got {other:?}"),
        }
        s.sftp_move_in(id, "a.txt", "/abs/../target.txt");
        match sftp_rx.try_recv().unwrap() {
            SftpCommand::Rename { to, .. } => assert_eq!(to, "/target.txt"),
            other => panic!("expected Rename, got {other:?}"),
        }
        s.sftp_chmod_in(id, "a.txt", 0o640);
        match sftp_rx.try_recv().unwrap() {
            SftpCommand::Chmod { path, mode } => {
                assert_eq!(path, "/remote/a.txt");
                assert_eq!(mode, 0o640);
            }
            other => panic!("expected Chmod, got {other:?}"),
        }

        let dir = std::env::temp_dir().join(format!("zzzterm-sftp-up-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("up.txt");
        std::fs::write(&local, b"hi").unwrap();
        s.sftp_upload_local(local.clone());
        match sftp_rx.try_recv().unwrap() {
            SftpCommand::Upload {
                remote, overwrite, ..
            } => {
                assert_eq!(remote, "/remote/up.txt");
                assert!(!overwrite);
            }
            other => panic!("expected Upload, got {other:?}"),
        }
        s.main.tabs[0].sftp.files.push(FileEntry {
            kind: FileKind::File,
            name: "up.txt".into(),
            meta: "2 B".into(),
        });
        s.settings.overwrite_policy = OverwritePolicy::Overwrite;
        s.sftp_upload_local(local);
        match sftp_rx.try_recv().unwrap() {
            SftpCommand::Upload { overwrite, .. } => assert!(overwrite),
            other => panic!("expected confirmed-overwrite Upload, got {other:?}"),
        }

        // Recursive local directory upload enqueues files under the remote directory tree.
        s.settings.overwrite_policy = OverwritePolicy::Ask;
        s.main.transfers.clear();
        let tree = dir.join("tree");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::write(tree.join("a.txt"), b"a").unwrap();
        std::fs::write(tree.join("sub").join("b.txt"), b"b").unwrap();
        let before = s.main.transfers.len();
        s.sftp_upload_local(tree);
        let mut uploads = Vec::new();
        while let Ok(cmd) = sftp_rx.try_recv() {
            match cmd {
                SftpCommand::Upload {
                    local,
                    remote,
                    overwrite,
                    ..
                } => {
                    assert!(!overwrite);
                    uploads.push((
                        local.file_name().unwrap().to_string_lossy().into_owned(),
                        remote,
                    ));
                }
                SftpCommand::Mkdir { .. } => {}
                _ => {}
            }
        }
        uploads.sort();
        assert_eq!(
            uploads,
            vec![
                ("a.txt".to_string(), "/remote/tree/a.txt".to_string()),
                ("b.txt".to_string(), "/remote/tree/sub/b.txt".to_string())
            ]
        );
        assert_eq!(s.main.transfers.len(), before + 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
