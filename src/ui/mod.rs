//! UI layer (Rune + anomaly-rune-ui) implementing `docs/ui.md`.
//!
//! Root state is `AppState` (`MainState` + `SettingsState` + temporary `NewConnectionForm`).
//! The UI thread never `.await`s SSH; it drains transport channels in `poll` and receives
//! `Waker` callbacks from background Tokio threads to schedule repaints.

pub mod confirm;
pub mod keys;
pub mod new_conn;
pub mod prompt;
pub mod settings;
pub mod shell;

pub use keys::key_to_bytes;

use anomaly_rune_ui::{Button, CommandPalette, Paint, PaletteItem, ToastOverlay};
use rune::{
    App, AppSpec, Cx, El, Key, KeyEvent, PopupMenuRequest, Runtime, TextEdit, Tx, WindowOptions,
    col, row, text,
};
use rune_kit::{TextInput};
use rune_theme_opencode::icons;

use crate::model::{AppState, Section};
use crate::theme::{self, ThemeMode};

pub const WINDOW_SIZE: (f32, f32) = (1280.0, 800.0);

pub fn palette_items(s: &AppState) -> Vec<PaletteItem> {
    let mut items: Vec<PaletteItem> = s
        .main
        .hosts
        .iter()
        .map(|h| {
            PaletteItem::new(format!("host:{}", h.id), h.name.clone(), "跳转主机")
                .icon(&icons::SERVER)
                .subtitle(format!("{}@{}:{}", h.username, h.host, h.port))
        })
        .collect();
    items.extend([
        PaletteItem::new("cmd:new-connection", "新建连接", "操作")
            .icon(&icons::PLUS)
            .keys(&[shell::PRIMARY_LABEL, "T"]),
        PaletteItem::new("cmd:settings", "打开设置", "操作")
            .icon(&icons::SETTINGS_GEAR)
            .keys(&[shell::PRIMARY_LABEL, ","]),
        PaletteItem::new("cmd:theme-light", "主题：浅色", "外观").icon(&icons::APPEARANCE),
        PaletteItem::new("cmd:theme-dark", "主题：深色", "外观").icon(&icons::APPEARANCE),
        PaletteItem::new("cmd:theme-system", "主题：跟随系统", "外观").icon(&icons::APPEARANCE),
        PaletteItem::new("cmd:density-compact", "密度：紧凑", "外观"),
        PaletteItem::new("cmd:density-standard", "密度：标准", "外观"),
        PaletteItem::new("cmd:density-workspace", "密度：宽松", "外观"),
        PaletteItem::new("cmd:toggle-sidebar", "切换侧栏显示", "视图")
            .keys(&[shell::PRIMARY_LABEL, "B"]),
        PaletteItem::new("cmd:toggle-sftp", "切换 SFTP 面板", "视图"),
        PaletteItem::new("cmd:local-shell", "新建本地终端", "操作")
            .icon(&icons::TERMINAL),
        PaletteItem::new("cmd:split", "切换当前标签分屏", "视图")
            .icon(&icons::SPLIT),
        PaletteItem::new("cmd:split-focus", "切换分屏焦点", "视图"),
        PaletteItem::new("cmd:search", "在当前终端中查找", "操作")
            .keys(&[shell::PRIMARY_LABEL, "F"]),
        PaletteItem::new("cmd:new-folder", "新建文件夹", "主机")
            .icon(&icons::FOLDER),
        PaletteItem::new("cmd:import-ssh-config", "从 SSH 配置导入主机", "主机")
            .icon(&icons::SERVER),
        PaletteItem::new("cmd:export-workspace", "导出工作区 JSON", "主机")
            .icon(&icons::DOWNLOAD),
        PaletteItem::new("cmd:reconnect", "重连当前标签页", "连接")
            .icon(&icons::TERMINAL),
        PaletteItem::new("cmd:close-tab", "关闭当前标签页", "操作")
            .keys(&[shell::PRIMARY_LABEL, "W"]),
    ]);
    items
}

fn palette_run(s: &mut AppState, id: &str, tx: &mut Tx) {
    s.palette.close();
    if let Some(hid) = id.strip_prefix("host:").and_then(|v| v.parse::<u64>().ok()) {
        s.open_host(hid);
    } else {
        match id {
            "cmd:new-connection" => s.open_new_connection(),
            "cmd:settings" => s.open_settings(),
            "cmd:theme-light" => s.settings.theme = ThemeMode::Light,
            "cmd:theme-dark" => s.settings.theme = ThemeMode::Dark,
            "cmd:theme-system" => s.settings.theme = ThemeMode::System,
            "cmd:density-compact" => s.settings.density = theme::density_from_index(0),
            "cmd:density-standard" => s.settings.density = theme::density_from_index(1),
            "cmd:density-workspace" => s.settings.density = theme::density_from_index(2),
            "cmd:local-shell" => {
                if let Err(e) = s.open_local_shell_tab() {
                    s.toasts.push(
                        anomaly_rune_ui::Toast::danger("本地终端启动失败").description(e),
                        tx,
                    );
                }
            }
            "cmd:split" => s.split_active_tab(),
            "cmd:split-focus" => {
                s.toggle_split_focus();
            }
            "cmd:search" => {
                s.clear_active_search();
                s.search_open = true;
                s.search_edit = TextEdit::new("");
            }
            "cmd:new-folder" => s.open_new_folder(None),
            "cmd:import-ssh-config" => match s.import_ssh_config() {
                Ok(0) => {
                    s.toasts.push(
                        anomaly_rune_ui::Toast::warning("没有新主机可导入")
                            .description("~/.ssh/config 中的主机已全部存在于列表中"),
                        tx,
                    );
                }
                Ok(n) => {
                    s.toasts.push(
                        anomaly_rune_ui::Toast::success(format!("已导入 {n} 台主机"))
                            .description("来源：~/.ssh/config"),
                        tx,
                    );
                }
                Err(e) => {
                    s.toasts.push(
                        anomaly_rune_ui::Toast::danger("导入 SSH 配置失败").description(e),
                        tx,
                    );
                }
            },
            "cmd:export-workspace" => match s.export_workspace_file() {
                Ok(path) => {
                    s.toasts.push(
                        anomaly_rune_ui::Toast::success("工作区已导出").description(format!(
                            "{}（{}）",
                            path.display(),
                            if s.settings.export_include_secrets {
                                "包含敏感信息"
                            } else {
                                "已脱敏"
                            }
                        )),
                        tx,
                    );
                }
                Err(e) => {
                    s.toasts.push(
                        anomaly_rune_ui::Toast::danger("导出工作区失败").description(e),
                        tx,
                    );
                }
            },
            "cmd:reconnect" => {
                if let Some(tab_id) = s.main.active_tab
                    && s.reconnect_tab(tab_id)
                {
                    s.toasts.push(
                        anomaly_rune_ui::Toast::warning("正在重新连接")
                            .description("将建立新的 SSH 会话，原滚动历史不会保留"),
                        tx,
                    );
                }
            }
            "cmd:close-tab" => s.close_active_tab(),
            "cmd:toggle-sidebar" => s.main.sidebar_open = !s.main.sidebar_open,
            "cmd:toggle-sftp" => s.main.sftp.open = !s.main.sftp.open,
            _ => {}
        }
        s.sync_appearance();
    }
    tx.instant();
}

/// Global application chords (⌘/Ctrl + K, T, W, `,`, B, `\`, 1..9). Runs from window-level
/// `AppSpec::on_key` (where unconsumed Ctrl/⌘ chords land, even over text fields) and is also
/// checked first inside the terminal's own `El::on_key` so chords win over PTY control bytes.
fn popup_menu_is_open(s: &AppState) -> bool {
    s.open_menu.as_ref().is_some_and(|m| m.is_open())
}

fn key_ch(ev: &KeyEvent) -> Option<char> {
    match &ev.key {
        Key::Command(c) => Some(*c),
        Key::Text(t) => t.chars().next(),
        _ => None,
    }
}

fn handle_shortcut(s: &mut AppState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if popup_menu_is_open(s) || s.prompt.is_some() || s.confirm.is_some() {
        return false;
    }
    let is_shortcut = ev.is_command('k')
        || ev.is_command('t')
        || ev.is_command('w')
        || ev.is_command(',')
        || ev.is_command('b')
        || ev.is_command('\\')
        || matches!(ev.key, Key::Command(c) if ('1'..='9').contains(&c));
    if !is_shortcut {
        return false;
    }
    // Never hijack Ctrl+Shift+C/V or Alt-modified chords for app shortcuts.
    if ev.mods.alt {
        return false;
    }

    if ev.is_command('k') {
        if s.palette.is_open() {
            s.palette.close();
        } else if s.new_conn.is_none() && !s.settings_open {
            s.palette.open();
            for m in &mut s.menus {
                m.close();
            }
        }
        tx.instant();
        return true;
    }
    if s.new_conn.is_some() || s.settings_open || s.palette.is_open() {
        return false;
    }
    if ev.is_command('t') {
        s.open_new_connection();
        tx.instant();
        return true;
    }
    if ev.is_command('w') {
        s.close_active_tab();
        tx.instant();
        return true;
    }
    if ev.is_command(',') {
        s.open_settings();
        tx.instant();
        return true;
    }
    if ev.is_command('b') || ev.is_command('\\') {
        s.main.sidebar_open = !s.main.sidebar_open;
        tx.instant();
        return true;
    }
    if let Key::Command(c) = ev.key
        && ev.mods.cmd
        && ('1'..='9').contains(&c)
    {
        let idx = (c as usize) - ('1' as usize);
        if let Some(tab) = s.main.tabs.get(idx) {
            s.main.active_tab = Some(tab.id);
            s.terminal_focused = true;
            tx.instant();
            return true;
        }
    }
    false
}

pub fn terminal_key_handler(s: &mut AppState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if popup_menu_is_open(s) {
        return false;
    }
    if handle_shortcut(s, ev, tx) {
        return true;
    }
    if s.new_conn.is_some()
        || s.settings_open
        || s.palette.is_open()
        || s.prompt.is_some()
        || s.confirm.is_some()
    {
        return false;
    }
    // Terminal clipboard / select-all shortcuts: Ctrl+Shift+A/C/V (and Cmd+C/V on macOS).
    let ch = key_ch(ev).map(|c| c.to_ascii_lowercase());
    let clip_combo = (ev.mods.ctrl && ev.mods.shift && !ev.mods.alt)
        || (cfg!(target_os = "macos") && ev.mods.cmd && !ev.mods.ctrl && !ev.mods.shift);
    if clip_combo {
        match ch {
            Some('a') if ev.mods.ctrl && ev.mods.shift => {
                if let Some(id) = s.main.active_tab {
                    s.select_all_tab(id);
                    tx.instant();
                    return true;
                }
            }
            Some('c') => {
                if let Some(id) = s.main.active_tab {
                    s.copy_tab_selection(id, tx);
                    tx.instant();
                    return true;
                }
            }
            Some('v') => {
                if let Some(id) = s.main.active_tab {
                    s.paste_clipboard_into_tab(id, tx);
                    tx.instant();
                    return true;
                }
            }
            _ => {}
        }
    }
    // Ctrl+Shift+Left/Right switches split-pane focus.
    if (ev.mods.ctrl && ev.mods.shift && !ev.mods.alt)
        && matches!(ev.key, Key::Left | Key::Right)
        && s.toggle_split_focus()
    {
        tx.instant();
        return true;
    }
    // Ctrl+F: open terminal search.
    let is_ctrl_f = (ev.mods.ctrl && !ev.mods.shift && !ev.mods.alt && !cfg!(target_os = "macos"))
        || (cfg!(target_os = "macos")
            && ev.mods.cmd
            && !ev.mods.ctrl
            && !ev.mods.shift
            && !ev.mods.alt);
    if is_ctrl_f
        && key_ch(ev).is_some_and(|ch| ch.eq_ignore_ascii_case(&'f'))
        && s.main.active_tab.is_some()
    {
        s.clear_active_search();
        s.search_open = true;
        s.search_edit = TextEdit::new("");
        tx.instant();
        return true;
    }
    // Close search overlay on Esc.
    if s.search_open && matches!(ev.key, Key::Escape) {
        s.search_open = false;
        s.clear_active_search();
        tx.instant();
        return true;
    }
    let Some(tab) = s.active_tab() else {
        return false;
    };
    let app_cursor = tab.focused_term().app_cursor;
    if let Some(bytes) = key_to_bytes(ev, app_cursor) {
        s.send_active_input(bytes);
        tx.instant();
        return true;
    }
    false
}

fn app_on_key(s: &mut AppState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.prompt.is_some() || s.confirm.is_some() {
        return false;
    }
    if handle_shortcut(s, ev, tx) {
        return true;
    }
    if s.terminal_focused
        && (tx.focused().is_none() || tx.focused().is_some_and(|k| k.starts_with("terminal-")))
    {
        return terminal_key_handler(s, ev, tx);
    }
    false
}

fn setup(s: &mut AppState, waker: rune::Waker) {
    if let Ok(mut slot) = s.waker_slot.lock() {
        *slot = Some(waker.clone());
    }
    for tab in &s.main.tabs {
        tab.term.attach_waker(&waker);
    }
}

fn poll(s: &mut AppState, now: f64, tx: &mut Tx) -> bool {
    s.pump(now, tx)
}

pub fn view(s: &AppState, cx: &mut Cx<AppState>) -> El {
    // Global page-style zoom scales every control (title bar, sidebar, dialogs, terminal).
    cx.zoom(s.settings.ui_scale.max(0.1));
    cx.keyboard_focus_only();
    let dark = s
        .main
        .theme
        .dark_override()
        .unwrap_or_else(|| cx.system_dark());
    let p = Paint::from_cx(cx, Some(dark), s.main.density);
    let pal = theme::Palette::resolve(s.main.theme, s.settings.color_scheme, cx.system_dark());
    let mut layer = Vec::new();

    let terminal_area = col()
        .key("terminal-area")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .items_stretch()
        .child(shell::tab_bar(s, p, pal))
        .child(shell::terminal_body(s, p, pal));

    let mut workspace = row()
        .key("workspace")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .items_stretch();
    if s.main.sidebar_open {
        workspace = workspace.child(shell::sidebar(s, p, pal));
    }
    workspace = workspace.child(terminal_area);
    if s.main.sftp.open {
        workspace = workspace.child(shell::sftp_panel(s, p, pal));
    }

    let mut base = col()
        .key("main-window")
        .w_full()
        .h_full()
        .fill(pal.bg)
        .child(shell::top_bar(s, p, pal, &mut layer))
        .child(workspace);
    if s.settings.show_status_bar {
        base = base.child(shell::status_bar(s, p, pal));
    }

    new_conn::mount(s, p, pal, &mut layer);
    settings::mount(s, p, pal, &mut layer);
    prompt::mount(s, p, pal, &mut layer);
    confirm::mount(s, p, pal, &mut layer);

    if let Some(req) = s.open_menu.as_ref().filter(|r| r.is_open()) {
        rune_kit::Menu::from_popup_menu(
            "ctx-menu",
            req,
            |s: &mut AppState, picked: Option<&str>, tx: &mut Tx| {
                s.open_menu = None;
                tx.resolve_popup_menu(picked);
            },
        )
        .build_overlay(p.k, &mut layer);
    }

    if s.palette.is_open() {
        CommandPalette::new(
            &s.palette,
            palette_items(s),
            |s: &mut AppState| &mut s.palette,
            palette_run,
        )
        .placeholder("搜索主机或执行命令…")
        .mount(p, &mut layer);
    }
    ToastOverlay::new(&s.toasts, |s: &mut AppState| &mut s.toasts).mount(p, cx, &mut layer);

    // Terminal search overlay (Ctrl+F / Esc to close).
    if s.search_open
        && let Some(tab) = s.active_tab()
    {
        let match_count = tab.search_matches.len();
        let current = tab.search_current;
        let search_overlay = col()
            .key("terminal-search-overlay")
            .pin(None, Some(46.0), Some(20.0), None)
            .w(380.0)
            .min_w(0.0)
            .px(12.0)
            .py(8.0)
            .fill(pal.bg_panel)
            .border(1.0, pal.border)
            .radius(6.0)
            .gap(8.0)
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        text("查找")
                            .font(p.meta())
                            .color(pal.text_muted)
                            .w(24.0),
                    )
                    .child(
                        TextInput::new(&s.search_edit)
                            .placeholder("输入查找内容…")
                            .width(None)
                            .on_edit(|s: &mut AppState| {
                                let q = s.search_edit.text.clone();
                                s.search_active(q);
                                &mut s.search_edit
                            })
                            .on_key_preview(|s: &mut AppState, ev: &KeyEvent, tx: &mut Tx| {
                                match ev.key {
                                    Key::Enter => {
                                        s.search_step(!ev.mods.shift);
                                        tx.instant();
                                        true
                                    }
                                    Key::Escape => {
                                        s.search_open = false;
                                        s.clear_active_search();
                                        tx.instant();
                                        true
                                    }
                                    _ => false,
                                }
                            })
                            .build(p.k),
                    )
                    .child(
                        text(format!(
                            "{}/{}",
                            if match_count > 0 { current + 1 } else { 0 },
                            match_count
                        ))
                        .font(p.meta())
                        .color(pal.text_muted)
                        .w(40.0),
                    ),
            )
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(
                        Button::new("↑ 上一个")
                            .key("search-prev")
                            .on_press(|s: &mut AppState, tx: &mut Tx| {
                                s.search_step(false);
                                tx.instant();
                            })
                            .build(p),
                    )
                    .child(
                        Button::new("下一个 ↓")
                            .key("search-next")
                            .on_press(|s: &mut AppState, tx: &mut Tx| {
                                s.search_step(true);
                                tx.instant();
                            })
                            .build(p),
                    )
                    .child(
                        Button::new("关闭 (Esc)")
                            .key("search-close")
                            .on_press(|s: &mut AppState, tx: &mut Tx| {
                                s.search_open = false;
                                s.clear_active_search();
                                tx.instant();
                            })
                            .build(p),
                    ),
        );
        layer.push(search_overlay);
    }

    rune_kit::root(base, layer)
}

fn scene_terminal(s: &mut AppState) {
    let id = s.open_offline_tab(
        "local-sshd",
        "alex@127.0.0.1:12222",
        "\x1b[1;32malex@localhost\x1b[0m:\x1b[1;34m~\x1b[0m$ echo hello\r\necho hello\r\nhello\r\n\x1b[32m✓ SSH 连接正常 · wide char 中文测试\x1b[0m\r\n\x1b[1;32malex@localhost\x1b[0m:\x1b[1;34m~\x1b[0m$ ".as_bytes(),
    );
    if let Some(tab) = s.main.tabs.iter_mut().find(|t| t.id == id) {
        tab.conn = crate::model::ConnectionStatus::Connected;
        tab.username_host = "alex@127.0.0.1".into();
    }
    s.main.sftp.open = true;
    if let Some(tab) = s.active_tab_mut() {
        tab.sftp.cwd = "/home/alex/logs".into();
        tab.sftp.files = vec![
            crate::model::FileEntry {
                kind: crate::model::FileKind::Dir,
                name: "logs".into(),
                meta: "目录".into(),
            },
            crate::model::FileEntry {
                kind: crate::model::FileKind::File,
                name: "app.log".into(),
                meta: "4.2 MB".into(),
            },
        ];
    }
}

fn scene_new_connection(s: &mut AppState) {
    s.open_new_connection();
}

fn scene_new_connection_errors(s: &mut AppState) {
    s.open_new_connection();
    if let Some(f) = &mut s.new_conn {
        f.auth = crate::model::AuthMethod::PrivateKey;
        f.validate();
    }
}

fn scene_settings(s: &mut AppState) {
    s.open_settings();
}

fn scene_settings_terminal(s: &mut AppState) {
    s.open_settings();
    s.settings.active_section = Section::Terminal;
}

pub fn spec() -> AppSpec<AppState> {
    AppSpec {
        fonts: rune_theme_opencode::FONTS,
        families: ("Inter", "IBM Plex Mono"),
        min_size: Some((960.0, 600.0)),
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(app_on_key),
        scenes: &[
            ("main", |_: &mut AppState| {}),
            ("terminal", scene_terminal),
            ("new-connection", scene_new_connection),
            ("new-connection-errors", scene_new_connection_errors),
            ("settings", scene_settings),
            ("settings-terminal", scene_settings_terminal),
        ],
        ..AppSpec::new("zzzterm", WINDOW_SIZE, AppState::new, view)
    }
}

fn on_popup_menu(s: &mut AppState, req: PopupMenuRequest, _tx: &mut Tx) {
    s.open_menu = Some(req);
}

fn app_with_menus() -> App<AppState> {
    App::new(spec())
        .in_window_popup_menus(true)
        .on_popup_menu(on_popup_menu)
}

pub fn build_headless_runtime(size: (f32, f32)) -> Runtime<AppState> {
    let mut rt = app_with_menus().headless_runtime(size, rune::Env::new(true, 1.0));
    // Bind an in-memory clipboard so headless copy/paste flows through Rune's real clipboard queue.
    rt.use_clipboard(&rune::clipboard::memory());
    rt
}

pub fn run() {
    app_with_menus()
        .window_options(
            WindowOptions::default()
                .resizable(true)
                .min_size((960.0, 600.0)),
        )
        .run();
}
