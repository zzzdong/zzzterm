//! Headless verification of `docs/ui.md` §5 steps 1–3: MainWindow skeleton,
//! NewConnectionWindow, SettingsWindow. Renders CPU PNGs and element-tree snapshots
//! under `target/ui-verification/` and asserts structure, geometry and behavior.

use anomaly_rune_ui::{ConfirmState, DensityProfile};
use rune::{Key, KeyEvent, Mods, TextEdit};
use zzzterm::headless::{element_tree_lines, render_cpu_png};
use zzzterm::model::{AppState, AuthMethod, Section, SettingsState, TestStatus};
use zzzterm::theme::ThemeMode;
use zzzterm::ui;

fn out_dir() -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/ui-verification");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn isolate_config(test_name: &str) {
    let dir = out_dir().join(format!("test-config-{test_name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    SettingsState::set_config_dir_override(Some(dir));
}

fn snap<S: 'static>(rt: &mut rune::Runtime<S>, name: &str) {
    let dir = out_dir();
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    render_cpu_png(rt, (1280, 800), dir.join(format!("{name}.png"))).unwrap();
    let lines = element_tree_lines(rt);
    std::fs::write(dir.join(format!("{name}.txt")), lines.join("\n")).unwrap();
}

fn rect_of<S: 'static>(rt: &rune::Runtime<S>, key: &str) -> [f32; 4] {
    let e = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("element with key {key} not found"));
    e.rect
}

fn ctrl_cmd(c: char) -> KeyEvent {
    KeyEvent {
        key: Key::Command(c),
        mods: Mods {
            cmd: true,
            ctrl: cfg!(not(target_os = "macos")),
            ..Mods::default()
        },
    }
}

fn press(rt: &mut rune::Runtime<AppState>, ev: KeyEvent) {
    rt.key(ev);
    rt.frame(1.0 / 60.0);
}

fn type_str(rt: &mut rune::Runtime<AppState>, text: &str) {
    for ch in text.chars() {
        press(
            rt,
            KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Mods::default(),
            },
        );
    }
}

#[test]
fn step1_main_window_skeleton_headless() {
    isolate_config("step1");
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);

    for key in [
        "top-bar",
        "app-icon",
        "app-name",
        "menu-bar",
        "window-minimize",
        "window-maximize",
        "window-close",
        "sidebar",
        "sidebar-header",
        "sidebar-new-host",
        "host-filter-input",
        "folder-item-1000",
        "folder-item-1001",
        "tab-bar",
        "tab-new",
        "tab-toggle-sftp",
        "tab-toggle-split",
        "terminal-body",
        "no-tabs-empty",
        "status-bar",
        "status-connection",
        "status-user-host",
        "status-size",
        "status-encoding",
        "status-ssh-version",
        "status-zmodem",
        "status-sftp-count",
    ] {
        assert!(rt.find(key).is_some(), "missing expected element key {key}");
    }

    let top = rect_of(&rt, "top-bar");
    assert!((top[3] - 36.0).abs() < 1.5, "top-bar height: {top:?}");
    let tab = rect_of(&rt, "tab-bar");
    assert!((tab[3] - 34.0).abs() < 2.0, "tab-bar height: {tab:?}");
    let status = rect_of(&rt, "status-bar");
    assert!(
        (status[3] - 24.0).abs() < 2.0,
        "status-bar height: {status:?}"
    );
    let sidebar = rect_of(&rt, "sidebar");
    assert!(
        (sidebar[2] - 220.0).abs() < 1.5,
        "sidebar width: {sidebar:?}"
    );

    snap(&mut rt, "step1_main_window");

    // Filter behavior (`host.filter(q)`).
    rt.update(|s, _| {
        s.main.host_filter_edit = TextEdit::new("staging");
        s.main.host_filter = "staging".into();
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find("host-item-4").is_some(),
        "staging host should match filter"
    );
    assert!(
        rt.find("host-item-1").is_none(),
        "prod-web-01 should be filtered out"
    );

    // `Ctrl/⌘+B` toggles sidebar.
    rt.key(ctrl_cmd('b'));
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.main.sidebar_open);
    rt.key(ctrl_cmd('b'));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.main.sidebar_open);

    // Close button hover state change (close hover red styling path).
    rt.update(|s, _| s.close_hover = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.close_hover);
    rt.update(|s, _| s.close_hover = false);

    // Open an offline preview tab to verify El::grid + SFTP panel coexist in the shell.
    rt.update(|s, _| {
        s.main.host_filter_edit = TextEdit::new("");
        s.main.host_filter.clear();
        let id = s.open_offline_tab(
            "demo",
            "alex@demo:22",
            "hello grid\r\n中文宽字符测试 ✓\r\n$ ".as_bytes(),
        );
        if let Some(t) = s.main.tabs.iter_mut().find(|t| t.id == id) {
            t.conn = zzzterm::model::ConnectionStatus::Connected;
        }
        s.main.sftp.open = true;
    });
    snap(&mut rt, "step1_terminal_grid_with_sftp");
    assert!(rt.find("terminal-grid").is_some());
    assert!(rt.find("sftp-panel").is_some());
    assert!(rt.find("no-tabs-empty").is_none());

    // Closing last tab returns to EmptyState (`tab.close` rule).
    let id = rt.state.main.active_tab.unwrap();
    rt.update(|s, _| s.close_tab(id));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.main.active_tab.is_none());
    assert!(rt.find("no-tabs-empty").is_some());
}

#[test]
fn step2_new_connection_window_headless() {
    isolate_config("step2");
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);

    // Open with `Ctrl+T` shortcut.
    press(&mut rt, ctrl_cmd('t'));
    assert!(
        rt.state.new_conn.is_some(),
        "Ctrl+T should open NewConnectionWindow"
    );
    snap(&mut rt, "step2_new_connection");

    let panel = rect_of(&rt, "new-connection-panel");
    assert!(
        (panel[2] - 520.0).abs() < 2.0,
        "panel width expected ~520, got {panel:?}"
    );
    for key in [
        "test-connection",
        "save-only",
        "save-and-connect",
        "new-conn-cancel",
        "field-name",
        "field-host",
        "field-port",
        "field-username",
        "field-password",
        "auth-tabs",
        "advanced-toggle",
    ] {
        assert!(rt.find(key).is_some(), "missing {key}");
    }

    // Validation failure on empty required fields: save does not close modal or touch hosts.
    let host_count = rt.state.main.hosts.len();
    rt.click("save-only");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.new_conn.is_some());
    {
        let f = rt.state.new_conn.as_ref().unwrap();
        assert!(f.errors.host.is_some());
        assert!(f.errors.username.is_some());
        assert!(
            f.errors.password.is_none(),
            "empty password is allowed for interactive terminal login"
        );
        assert!(f.errors.port.is_none(), "default port 22 is valid");
    }
    assert_eq!(rt.state.main.hosts.len(), host_count);
    assert!(
        rt.find("field-wrap-host-error").is_some(),
        "field_error must render under host"
    );
    snap(&mut rt, "step2_new_connection_validation_errors");

    // Port and PrivateKey path rules + advanced toggle.
    rt.update(|s, _| {
        let f = s.new_conn.as_mut().unwrap();
        f.port = TextEdit::new("70000");
        f.auth = AuthMethod::PrivateKey;
        f.username = TextEdit::new("alex");
        f.key_path = TextEdit::new("/nonexistent/key");
        f.validate();
    });
    rt.frame(1.0 / 60.0);
    {
        let f = rt.state.new_conn.as_ref().unwrap();
        assert!(f.errors.port.is_some());
        assert!(f.errors.key_path.is_some());
        assert!(
            f.errors.password.is_none(),
            "password not required in PrivateKey mode"
        );
    }
    rt.click("advanced-toggle");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("field-proxy").is_some(), "advanced panel expands");
    snap(&mut rt, "step2_new_connection_advanced");

    // Dirty close uses ConfirmButton second-press confirmation.
    rt.click("new-conn-cancel");
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.new_conn.is_some(),
        "first cancel press on dirty form must not close"
    );
    assert!(rt.state.new_conn.as_ref().unwrap().confirm_close.is_armed());
    snap(&mut rt, "step2_new_connection_confirm_close");
    rt.click("new-conn-cancel");
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.new_conn.is_none(),
        "second cancel press confirms discard"
    );

    // `save.click()` writes into hosts without opening a connection/tab.
    rt.update(|s, _| s.open_new_connection());
    rt.frame(1.0 / 60.0);
    rt.click("field-host");
    type_str(&mut rt, "127.0.0.1");
    rt.click("field-username");
    type_str(&mut rt, "alice");
    rt.click("field-password");
    type_str(&mut rt, "s3cret");
    rt.frame(1.0 / 60.0);
    {
        let f = rt.state.new_conn.as_ref().unwrap();
        assert_eq!(
            f.host.text, "127.0.0.1",
            "typing into host TextInput via rt.key"
        );
        assert_eq!(f.password.text, "s3cret");
    }
    rt.click("save-only");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.new_conn.is_none());
    assert_eq!(rt.state.main.hosts.len(), host_count + 1);
    assert_eq!(rt.state.main.hosts[0].host, "127.0.0.1");
    assert_eq!(rt.state.main.hosts[0].username, "alice");
    assert!(
        rt.state.main.tabs.is_empty(),
        "save.click must not initiate connection"
    );

    // Auth segmented switching preserves typed values.
    rt.update(|s, _| s.open_new_connection());
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        s.new_conn.as_mut().unwrap().password = TextEdit::new("keepme");
    });
    rt.click("auth-tabs-1");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.new_conn.as_ref().unwrap().auth,
        AuthMethod::PrivateKey
    );
    assert_eq!(rt.state.new_conn.as_ref().unwrap().password.text, "keepme");
    rt.update(|s, _| s.new_conn = None);

    // `test.click` validation-failure path never spawns a network test (§2.3).
    rt.update(|s, _| {
        s.open_new_connection();
        s.test_new_connection();
    });
    assert_eq!(
        rt.state.new_conn.as_ref().unwrap().test_status,
        TestStatus::Idle
    );
    assert!(rt.state.new_conn.as_ref().unwrap().test_rx.is_none());
    rt.update(|s, _| s.new_conn = None);
    let _ = ConfirmState::Idle;
}

#[test]
fn step3_settings_window_headless() {
    isolate_config("step3");
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);

    press(&mut rt, ctrl_cmd(','));
    assert!(rt.state.settings_open, "Ctrl+, opens SettingsWindow");
    snap(&mut rt, "step3_settings");

    let panel = rect_of(&rt, "settings-panel");
    assert!(
        (panel[2] - 760.0).abs() < 2.0,
        "settings width ~760 got {panel:?}"
    );
    assert!(
        (panel[3] - 540.0).abs() < 2.0,
        "settings height ~540 got {panel:?}"
    );

    for i in 0..7 {
        assert!(rt.find(&format!("settings-nav-{i}")).is_some());
    }

    // Appearance changes take effect on MainState immediately while modal stays open.
    rt.click("settings-theme-seg-0");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.settings.theme, ThemeMode::Light);
    assert_eq!(rt.state.main.theme, ThemeMode::Light);
    assert!(rt.state.settings_open);
    snap(&mut rt, "step3_settings_light_theme_live");

    rt.click("settings-theme-seg-1");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.main.theme, ThemeMode::Dark);

    rt.click("settings-density-seg-0");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.main.density, DensityProfile::Vault);
    rt.click("settings-density-seg-2");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.main.density, DensityProfile::Workspace);

    // Sidebar width switch via Switch control role click (status bar instant toggle).
    rt.click_by_role_in("row-statusbar", "switch", "显示状态栏");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.settings.show_status_bar);
    assert!(
        rt.find("status-bar").is_none(),
        "status bar hidden immediately on main window"
    );
    rt.click_by_role_in("row-statusbar", "switch", "显示状态栏");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.settings.show_status_bar);

    // Reset with ConfirmButton (two clicks) restores Appearance section defaults.
    rt.click("settings-theme-seg-0"); // Light
    rt.frame(1.0 / 60.0);
    rt.click("settings-reset");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.settings.theme,
        ThemeMode::Light,
        "first reset press only arms"
    );
    rt.click("settings-reset");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.settings.theme,
        ThemeMode::Dark,
        "second reset press restores default Dark"
    );

    // Navigation swaps content for other sections.
    for (idx, key) in [
        (0, "row-restore-session"),
        (2, "row-cursor-style"),
        (3, "row-known-hosts"),
        (4, "row-zmodem-enabled"),
        (5, "shortcut-row-0"),
        (6, "about-version"),
    ] {
        rt.click(&format!("settings-nav-{idx}"));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.settings.active_section, Section::from_index(idx));
        assert!(rt.find(key).is_some(), "expected section content {key}");
    }
    rt.click("settings-nav-5");
    rt.frame(1.0 / 60.0);
    snap(&mut rt, "step3_settings_shortcuts");
    rt.click("settings-nav-1");
    rt.frame(1.0 / 60.0);

    // Done persists and closes.
    rt.click("settings-done");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.settings_open);
    assert!(
        zzzterm::model::SettingsState::save_path()
            .map(|p| p.exists())
            .unwrap_or(false)
    );
}

#[test]
fn sidebar_single_click_selects_double_click_connects() {
    isolate_config("sidebar-click-behavior");
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.update(|s, _| {
        // Keep the deterministic seed order for this click-behavior test.
        s.settings.sort_by_recent = false;
        // Point staging host at a closed loopback port so a real connect attempt fails fast
        // instead of timing out in the background.
        if let Some(h) = s.main.hosts.iter_mut().find(|h| h.id == 4) {
            h.host = "127.0.0.1".into();
            h.port = 1;
            h.auth = AuthMethod::Password;
            h.password = "x".into();
        }
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.main.selected_host, None);
    assert!(rt.state.main.tabs.is_empty());

    // Single click only selects and highlights the host; it must not open a tab.
    rt.click("host-item-1");
    assert_eq!(rt.state.main.selected_host, Some(1));
    assert!(
        rt.state.main.tabs.is_empty(),
        "single click on sidebar host must not open a tab"
    );

    rt.click("host-item-4");
    assert_eq!(rt.state.main.selected_host, Some(4));
    assert!(rt.state.main.tabs.is_empty());
    snap(&mut rt, "step6_sidebar_single_select");

    // Double click on the selected host establishes a connection (opens a new tab).
    let (x, y) = rt.find("host-item-4").expect("host-item-4 center");
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.main.selected_host, Some(4));
    assert_eq!(
        rt.state.main.tabs.len(),
        1,
        "double click opens exactly one tab"
    );
    assert_eq!(rt.state.main.tabs[0].title, "staging-db");
    assert_eq!(rt.state.main.active_tab, Some(rt.state.main.tabs[0].id));
    snap(&mut rt, "step6_sidebar_double_connect");

    // Double-clicking a second host opens a second connection tab.
    let (x, y) = rt.find("host-item-1").expect("host-item-1 center");
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.main.tabs.len(),
        2,
        "second host double click opens another tab"
    );
    assert_eq!(rt.state.main.tabs[1].title, "prod-web-01");
    assert_eq!(rt.state.main.selected_host, Some(1));

    rt.update(|s, _| {
        for id in s.main.tabs.iter().map(|t| t.id).collect::<Vec<_>>() {
            s.close_tab(id);
        }
    });
}
