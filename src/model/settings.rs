//! Application settings, sections and persistence.

use anomaly_rune_ui::{ConfirmState, DensityProfile, PickerState};
use rune::TextEdit;

use crate::theme::{self, ThemeMode};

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

/// What to do when an SFTP transfer would overwrite an existing file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverwritePolicy {
    #[default]
    Ask,
    Overwrite,
    Skip,
}

impl OverwritePolicy {
    pub const ALL: [OverwritePolicy; 3] = [Self::Ask, Self::Overwrite, Self::Skip];

    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "每次询问",
            Self::Overwrite => "直接覆盖",
            Self::Skip => "跳过已存在",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Ask => 0,
            Self::Overwrite => 1,
            Self::Skip => 2,
        }
    }

    pub fn from_index(i: usize) -> Self {
        Self::ALL.get(i).copied().unwrap_or(Self::Ask)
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
    pub sort_by_recent: bool,
    pub export_include_secrets: bool,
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
    /// Optional custom OpenSSH config path; empty = `~/.ssh/config`.
    pub ssh_config_path: String,
    pub ssh_config_path_edit: TextEdit,
    // Transfer
    pub zmodem_enabled: bool,
    pub sftp_concurrency: u32,
    pub overwrite_policy: OverwritePolicy,
    /// Default local download directory for SFTP/ZMODEM.
    pub download_dir: String,
    // Local shell
    pub local_shell_command: String,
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
            sort_by_recent: false,
            export_include_secrets: false,
            cursor_blink: false,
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
            ssh_config_path: String::new(),
            ssh_config_path_edit: TextEdit::new(""),
            zmodem_enabled: true,
            sftp_concurrency: 3,
            overwrite_policy: OverwritePolicy::Ask,
            download_dir: crate::store::default_download_dir()
                .to_string_lossy()
                .into_owned(),
            local_shell_command: String::new(),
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
                self.sort_by_recent = def.sort_by_recent;
                self.export_include_secrets = def.export_include_secrets;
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
                self.local_shell_command = def.local_shell_command.clone();
            }
            Section::Ssh => {
                self.keepalive = def.keepalive;
                self.agent_forwarding = def.agent_forwarding;
                self.strict_host_key = def.strict_host_key;
                self.ssh_config_path = def.ssh_config_path.clone();
                self.ssh_config_path_edit = def.ssh_config_path_edit.clone();
            }
            Section::Transfer => {
                self.zmodem_enabled = def.zmodem_enabled;
                self.sftp_concurrency = def.sftp_concurrency;
                self.overwrite_policy = def.overwrite_policy;
                self.download_dir = def.download_dir.clone();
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

    /// Effective terminal font size in points (window zoom is applied by the UI view).
    pub fn terminal_font_size(&self) -> f32 {
        self.font_size
    }

    /// Effective terminal cell width used by both `El::grid` and layout measurement.
    pub fn terminal_cell_w(&self) -> f32 {
        theme::terminal_font_metrics(&self.font_family, self.font_size).cell_w
    }

    /// Effective terminal cell height used by both `El::grid` and layout measurement.
    pub fn terminal_cell_h(&self) -> f32 {
        theme::CELL_H * (self.font_size / theme::FONT_SIZE)
    }

    /// Resolved OpenSSH config path: custom setting when non-empty, otherwise `~/.ssh/config`.
    pub fn resolved_ssh_config_path(&self) -> Option<std::path::PathBuf> {
        let custom = self.ssh_config_path.trim();
        if custom.is_empty() {
            crate::ssh_config::default_config_path()
        } else {
            Some(crate::ssh_config::expand_config_path(custom))
        }
    }

    /// Canonical persisted representation (also used for change detection by `pump`).
    pub fn serialized(&self) -> String {
        format!(
            "theme={}\ndensity={}\nui_scale={}\nshow_status_bar={}\nfrosted_sidebar={}\nsidebar_width={}\n\
             restore_session={}\ncheck_updates={}\nsort_by_recent={}\nexport_include_secrets={}\n\
             cursor_blink={}\ncursor_shape_idx={}\nfont_size={}\nscrollback_lines={}\n\
             font_family={}\ncolor_scheme={}\nencoding={}\n\
             keepalive={}\nagent_forwarding={}\nstrict_host_key={}\nssh_config_path={}\n\
             zmodem_enabled={}\nsftp_concurrency={}\noverwrite_policy={}\n\
             download_dir={}\nlocal_shell_command={}\n",
            self.theme.index(),
            theme::density_index(self.density),
            self.ui_scale,
            self.show_status_bar as u8,
            self.frosted_sidebar as u8,
            self.sidebar_width,
            self.restore_session as u8,
            self.check_updates as u8,
            self.sort_by_recent as u8,
            self.export_include_secrets as u8,
            self.cursor_blink as u8,
            self.cursor_shape_idx,
            self.font_size,
            self.scrollback_lines,
            crate::store::escape_field(&self.font_family),
            self.color_scheme.index(),
            crate::store::escape_field(&self.encoding),
            self.keepalive as u8,
            self.agent_forwarding as u8,
            self.strict_host_key as u8,
            crate::store::escape_field(&self.ssh_config_path),
            self.zmodem_enabled as u8,
            self.sftp_concurrency,
            self.overwrite_policy.index(),
            crate::store::escape_field(&self.download_dir),
            crate::store::escape_field(&self.local_shell_command),
        )
    }

    pub fn persist(&self) -> Result<(), String> {
        let Some(path) = Self::save_path() else {
            return Err("HOME not set".into());
        };
        crate::store::write_private_file(&path, self.serialized().as_bytes(), false)
            .map_err(|e| format!("write {}: {e}", path.display()))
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
                    "sort_by_recent" => s.sort_by_recent = v == "1",
                    "export_include_secrets" => s.export_include_secrets = v == "1",
                    "cursor_blink" => s.cursor_blink = v == "1",
                    "cursor_shape_idx" => {
                        if let Ok(i) = v.parse::<usize>() {
                            s.cursor_shape_idx = i.min(2);
                        }
                    }
                    "font_size" => {
                        if let Ok(f) = v.parse::<f32>()
                            && f.is_finite()
                        {
                            s.font_size = f.clamp(1.0, 72.0);
                        }
                    }
                    "scrollback_lines" => {
                        if let Ok(n) = v.parse::<u32>() {
                            s.scrollback_lines = n.clamp(100, 100_000);
                        }
                    }
                    "font_family" => {
                        s.font_family = crate::store::unescape_field(v);
                    }
                    "color_scheme" => {
                        if let Ok(i) = v.parse::<usize>() {
                            s.color_scheme = ColorScheme::from_index(i);
                        }
                    }
                    "encoding" => {
                        s.encoding = crate::store::unescape_field(v);
                    }
                    "keepalive" => s.keepalive = v == "1",
                    "agent_forwarding" => s.agent_forwarding = v == "1",
                    "strict_host_key" => s.strict_host_key = v == "1",
                    "ssh_config_path" => {
                        s.ssh_config_path = crate::store::unescape_field(v);
                        s.ssh_config_path_edit = TextEdit::new(s.ssh_config_path.clone());
                    }
                    "zmodem_enabled" => s.zmodem_enabled = v == "1",
                    "sftp_concurrency" => {
                        if let Ok(n) = v.parse::<u32>() {
                            s.sftp_concurrency = n.clamp(1, 16);
                        }
                    }
                    "overwrite_policy" => {
                        if let Ok(i) = v.parse::<usize>() {
                            s.overwrite_policy = OverwritePolicy::from_index(i);
                        }
                    }
                    "download_dir" => {
                        let val = crate::store::unescape_field(v);
                        if !val.trim().is_empty() {
                            s.download_dir = val;
                        }
                    }
                    "local_shell_command" => {
                        s.local_shell_command = crate::store::unescape_field(v);
                    }
                    _ => {}
                }
            }
        }
        // Keep the edit buffers matching sanitized persisted values.
        s.font_size_edit = TextEdit::new(format!("{:.1}", s.font_size));
        s.scrollback_edit = TextEdit::new(s.scrollback_lines.to_string());
        s.font_family_edit = TextEdit::new(s.font_family.clone());
        s.encoding_edit = TextEdit::new(s.encoding.clone());
        s.ssh_config_path_edit = TextEdit::new(s.ssh_config_path.clone());
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_settings_escape_newlines_and_roundtrip() {
        let dir = std::env::temp_dir().join(format!("zzzterm-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        SettingsState::set_config_dir_override(Some(dir.clone()));
        let s = SettingsState {
            local_shell_command: "pwsh.exe\n-noProfile".into(),
            ssh_config_path: "/tmp/my\\config".into(),
            ..SettingsState::default()
        };
        s.persist().unwrap();
        let raw = std::fs::read_to_string(SettingsState::save_path().unwrap()).unwrap();
        assert_eq!(
            raw.lines()
                .filter(|l| l.starts_with("local_shell_command="))
                .count(),
            1
        );
        let loaded = SettingsState::load();
        assert_eq!(loaded.local_shell_command, s.local_shell_command);
        assert_eq!(loaded.ssh_config_path, s.ssh_config_path);
        SettingsState::set_config_dir_override(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_clamps_corrupt_numeric_settings_and_syncs_edit_buffers() {
        let dir = std::env::temp_dir().join(format!(
            "zzzterm-settings-bounds-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        SettingsState::set_config_dir_override(Some(dir.clone()));
        std::fs::write(
            crate::store::settings_path(),
            "font_size=9999\nscrollback_lines=999999999\ndownload_dir=/tmp/dl\n",
        )
        .unwrap();
        let loaded = SettingsState::load();
        assert_eq!(loaded.font_size, 72.0);
        assert_eq!(loaded.scrollback_lines, 100_000);
        assert_eq!(loaded.font_size_edit.text, "72.0");
        assert_eq!(loaded.scrollback_edit.text, "100000");
        assert_eq!(loaded.download_dir, "/tmp/dl");
        loaded.persist().unwrap();
        let reloaded = SettingsState::load();
        assert_eq!(reloaded.download_dir, "/tmp/dl");
        SettingsState::set_config_dir_override(None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
