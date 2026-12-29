//! Headless verification of `docs/ui.md` §5 steps 1–3: MainWindow skeleton,
//! NewConnectionWindow, SettingsWindow. Renders CPU PNGs and element-tree snapshots
//! under `target/ui-verification/` and asserts structure, geometry and behavior.

use anomaly_rune_ui::{ConfirmState, DensityProfile};
use rune::TextEdit;
use zzzterm::model::{AuthMethod, Section, TestStatus};
use zzzterm::theme::ThemeMode;

mod common;

use common::{
    ctrl_cmd, isolate_config, press_event as press, rect_of, send_shell_cmd, snap, type_str,
    wait_until,
};

#[test]
fn step1_main_window_skeleton_headless() {
    isolate_config("step1");
    let mut rt = common::headless_with_fixtures();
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
            "user@demo:22",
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
    let mut rt = common::headless_with_fixtures();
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
        f.username = TextEdit::new("user");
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
    let mut rt = common::headless_with_fixtures();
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
    let mut rt = common::headless_with_fixtures();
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

#[test]
fn terminal_cursor_blinks_when_idle() {
    isolate_config("cursor-blink");
    let mut rt = common::headless_with_fixtures();
    rt.update(|s, _| {
        s.settings.cursor_blink = true;
        s.open_offline_tab("blink", "user@127.0.0.1:22", b"$ ");
    });

    let caret_visible = |rt: &mut rune::Runtime<zzzterm::model::AppState>, dt: f64| {
        rt.frame_snapshot(dt)
            .snapshot
            .commands
            .iter()
            .any(|c| matches!(c, rune::PaintCommand::Caret { .. }))
    };

    // Half-period is 1 / (2 * 1.6) ≈ 0.3125s; 0.0 -> on, 0.32 -> off, 0.64 -> on.
    assert!(caret_visible(&mut rt, 0.0), "caret starts visible");
    assert!(
        !caret_visible(&mut rt, 0.32),
        "caret must hide on blink-off phase (poll must repaint when idle)"
    );
    assert!(
        caret_visible(&mut rt, 0.32),
        "caret must return on blink-on phase"
    );

    // Disabling blink keeps a solid caret regardless of phase.
    rt.update(|s, _| s.settings.cursor_blink = false);
    assert!(
        caret_visible(&mut rt, 0.32),
        "caret stays solid when blink is disabled"
    );
    // Default is a solid cursor (like PuTTY): no blink phase hides it.
    assert!(!zzzterm::model::SettingsState::default().cursor_blink);
}

#[test]
fn terminal_caret_aligns_with_measured_text_advance() {
    isolate_config("caret-align");
    let mut rt = common::headless_with_fixtures();
    rt.update(|s, _| {
        s.settings.cursor_blink = true;
        s.settings.font_size = 16.0;
        s.open_offline_tab("align", "user@127.0.0.1:22", b"user@host:~$ ");
    });
    let metrics = zzzterm::theme::terminal_font_metrics(
        &rt.state.settings.font_family,
        rt.state.settings.font_size,
    );
    assert!((metrics.advance + metrics.tracking - metrics.cell_w).abs() < 1e-3);
    assert!((metrics.cell_w - rt.state.settings.terminal_cell_w()).abs() < 1e-3);

    let frame = rt.frame_snapshot(0.0).snapshot;
    let caret_x = frame
        .commands
        .iter()
        .find_map(|c| match c {
            rune::PaintCommand::Caret { rect, .. } => Some(rect[0]),
            _ => None,
        })
        .expect("caret visible");
    let mut origin_x = None;
    let mut last_visible_end = None;
    for c in &frame.commands {
        if let rune::PaintCommand::Text(run) = c
            && run.key.as_deref() == Some("terminal-grid")
            && run.line_index == 0
        {
            origin_x = Some(run.baseline_origin[0]);
            for cl in &run.clusters {
                if !run.display[cl.bytes.clone()].trim().is_empty() {
                    last_visible_end = Some(run.baseline_origin[0] + cl.x + cl.advance);
                }
            }
        }
    }
    let origin_x = origin_x.expect("terminal grid row 0 text");
    let last_visible_end = last_visible_end.expect("visible prompt glyphs");
    // Prompt "user@host:~$ " occupies 13 columns; the caret sits at column 13.
    assert!(
        (caret_x - origin_x - 13.0 * metrics.cell_w).abs() < 0.5,
        "caret x={caret_x}, origin={origin_x}, cell_w={}",
        metrics.cell_w
    );
    // Only the single trailing prompt space separates the last glyph from the caret.
    assert!(
        (caret_x - last_visible_end - metrics.cell_w).abs() < 0.5,
        "caret x={caret_x}, last glyph end={last_visible_end}, cell_w={}",
        metrics.cell_w
    );
    snap(&mut rt, "terminal_caret_aligned");
}

#[test]
fn terminal_mixed_cjk_and_ascii() {
    isolate_config("caret-cjk");
    let mut rt = common::headless_with_fixtures();
    rt.update(|s, _| {
        s.settings.cursor_blink = false;
        s.settings.font_size = 16.0;
        s.open_offline_tab(
            "cjk",
            "user@127.0.0.1:22",
            "user@host:~$ 你好 world".as_bytes(),
        );
    });
    let (cursor_col, cell_w) = {
        let tab = rt.state.active_tab().unwrap();
        (tab.term.cursor.0, rt.state.settings.terminal_cell_w())
    };
    let frame = rt.frame_snapshot(0.0).snapshot;
    let caret_x = frame
        .commands
        .iter()
        .find_map(|c| match c {
            rune::PaintCommand::Caret { rect, .. } => Some(rect[0]),
            _ => None,
        })
        .expect("caret visible");
    let grid_x = frame.commands.iter().find_map(|c| match c {
        rune::PaintCommand::Text(run)
            if run.key.as_deref() == Some("terminal-grid") && run.line_index == 0 =>
        {
            Some(run.baseline_origin[0])
        }
        _ => None,
    });
    // "user@host:~$ " = 13 columns, "你好" = 4 columns, " world" = 6 -> cursor at col 23.
    assert_eq!(cursor_col, 23, "VT cursor column must count CJK cells as 2");
    assert!(
        (caret_x - grid_x.unwrap() - f32::from(cursor_col) * cell_w).abs() < 0.5,
        "caret x={caret_x}, cursor_col={cursor_col}, cell_w={cell_w}"
    );
    let grid_x = grid_x.unwrap();
    // Identify pinned cells by their glyphs rather than fallback font name:
    // Linux may resolve "Noto Sans CJK SC", Windows "Microsoft YaHei", etc.
    let cjk_cells: Vec<(f32, f32)> = frame
        .commands
        .iter()
        .filter_map(|c| match c {
            rune::PaintCommand::Text(run)
                if run.line_index == 0
                    && run.key.as_deref() == Some("terminal-grid")
                    && run.clusters.first().is_some_and(|cl| {
                        matches!(&run.display[cl.bytes.clone()], "你" | "好")
                    }) =>
            {
                Some((
                    run.baseline_origin[0] - grid_x,
                    run.clusters.first().map_or(0.0, |cl| cl.advance),
                ))
            }
            _ => None,
        })
        .collect();
    // Wide chars are pinned to columns 13 and 15 (2 cells each) so fallback font
    // advances can't shift the following ASCII columns or the caret.
    assert_eq!(cjk_cells.len(), 2, "both CJK glyphs are pinned cells");
    assert!((cjk_cells[0].0 - 13.0 * cell_w).abs() < 0.5);
    assert!((cjk_cells[1].0 - 15.0 * cell_w).abs() < 0.5);
    assert!(cjk_cells.iter().all(|(_, adv)| *adv <= 2.0 * cell_w + 0.5));
    snap(&mut rt, "terminal_mixed_cjk_ascii");
}

#[test]
fn local_shell_tab_shows_prompt_and_executes_command() {
    isolate_config("local-shell-tab");
    let mut rt = common::headless_with_fixtures();
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        s.open_local_shell_tab().expect("open local shell tab");
    });
    rt.frame(1.0 / 60.0);

    // The shell must emit real terminal content, not just a blinking cursor.
    wait_until(
        &mut rt,
        std::time::Duration::from_secs(10),
        "local shell prompt",
        |s| {
            s.active_tab()
                .is_some_and(|t| t.term.text_lines.iter().any(|l| !l.trim().is_empty()))
        },
    );
    send_shell_cmd(&mut rt, "echo zzzterm-headless-local-ok");
    wait_until(
        &mut rt,
        std::time::Duration::from_secs(10),
        "local shell command output",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term
                    .text_lines
                    .iter()
                    .any(|l| l.contains("zzzterm-headless-local-ok"))
            })
        },
    );
    snap(&mut rt, "local_shell_working");
}
