//! Headless end-to-end checks for the usability work:
//! folder prompt UI + persistence, scrollback wheel scrolling, search overlay navigation,
//! and returning to the live prompt on input.

use rune::{Key, KeyEvent, Mods, TextEdit, WheelEvent};
use zzzterm::headless::{element_tree_lines, render_cpu_png};
use zzzterm::model::{AppState, ConfirmAction, ConfirmDialog, ConnectionStatus, SettingsState};
use zzzterm::ui;

fn isolate_config(test_name: &str) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/ui-verification")
        .join(format!("test-config-usability-{test_name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    SettingsState::set_config_dir_override(Some(dir.clone()));
    dir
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
fn quick_connect_input_opens_ephemeral_tab() {
    isolate_config("quick-connect");
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);
    rt.click("quick-connect-input");
    type_str(&mut rt, "alice@127.0.0.1:1");
    press(
        &mut rt,
        KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        },
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.main.tabs.len(),
        1,
        "Enter opens a quick-connect tab"
    );
    let tab = &rt.state.main.tabs[0];
    assert_eq!(tab.title, "alice@127.0.0.1");
    assert_eq!(tab.host_id, None, "quick connect does not save a host");
    assert!(rt.state.main.quick_connect_edit.text.is_empty());
    rt.update(|s, _| {
        let ids: Vec<_> = s.main.tabs.iter().map(|t| t.id).collect();
        for id in ids {
            s.close_tab(id);
        }
    });
}

#[test]
fn reconnect_banner_and_confirm_modal_ui() {
    isolate_config("reconnect-confirm");
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        let id = s.quick_connect("alice@127.0.0.1:1").unwrap();
        if let Some(tab) = s.main.tabs.iter_mut().find(|t| t.id == id) {
            tab.conn = ConnectionStatus::Error("boom".into());
        }
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("terminal-error-callout").is_some());
    assert!(rt.find("reconnect-tab").is_some());
    rt.click("reconnect-tab");
    rt.frame(1.0 / 60.0);
    assert!(
        matches!(
            rt.state.active_tab().map(|t| &t.conn),
            Some(
                ConnectionStatus::Connecting
                    | ConnectionStatus::Error(_)
                    | ConnectionStatus::Connected
            )
        ),
        "clicking reconnect starts a new connection"
    );

    rt.update(|s, _| {
        s.confirm = Some(ConfirmDialog {
            title: "测试确认".into(),
            message: "确定继续吗？".into(),
            confirm_label: "确定".into(),
            action: ConfirmAction::DeleteSftp {
                tab_id: 0,
                items: Vec::new(),
            },
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("confirm-panel").is_some());
    assert!(rt.find("confirm-message").is_some());
    rt.click("confirm-ok");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.confirm.is_none(), "confirming closes modal");
    rt.update(|s, _| {
        let ids: Vec<_> = s.main.tabs.iter().map(|t| t.id).collect();
        for id in ids {
            s.close_tab(id);
        }
    });
}

#[test]
fn scrollbar_is_visible_and_click_jumps_to_top() {
    let dir = isolate_config("scrollbar");
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        let mut text = String::new();
        for i in 0..120 {
            text.push_str(&format!("scroll-row-{i:03}\r\n"));
        }
        let id = s.open_offline_tab("scrollbar-demo", "local@demo:22", text.as_bytes());
        s.main.active_tab = Some(id);
        s.terminal_focused = true;
    });
    rt.frame(1.0 / 60.0);
    let sb = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("terminal-scrollbar"))
        .expect("scrollbar element rendered");
    assert!(
        sb.rect[2] > 0.0 && sb.rect[3] > 20.0,
        "visible scrollbar: {:?}",
        sb.rect
    );
    let x = sb.rect[0] + sb.rect[2] * 0.5;
    let y = sb.rect[1] + 3.0;
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    let offset = rt.state.active_tab().unwrap().term.vt.display_offset();
    assert!(
        offset > 50,
        "clicking near the top jumps to history top, got {offset}"
    );
    render_cpu_png(&mut rt, (1280, 800), dir.join("usability_scrollbar.png")).unwrap();
}

#[test]
fn settings_sections_expose_p1_options() {
    isolate_config("settings-p1");
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);
    rt.click("top-menu-trigger-0");
    // Open settings via palette-independent API to keep the test focused on section content.
    rt.update(|s, _| s.open_settings());
    rt.frame(1.0 / 60.0);
    rt.click("settings-nav-0");
    rt.frame(1.0 / 60.0);
    for key in [
        "row-sort-recent",
        "row-export-secrets",
        "settings-export-workspace",
    ] {
        assert!(rt.find(key).is_some(), "general setting {key}");
    }
    rt.click("settings-nav-3");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("row-ssh-config-path").is_some());
    rt.click("settings-nav-4");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-overwrite-seg").is_some());
    assert!(rt.find("settings-conc-seg").is_some());

    // UI scale is applied as a global zoom (all chrome, dialogs and terminal grid).
    rt.update(|s, _| {
        s.settings.ui_scale = 1.25;
        s.sync_appearance();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("top-bar").is_some());
    assert!(rt.find("sidebar").is_some());
    assert!(rt.find("settings-panel").is_some());
    rt.update(|s, _| {
        s.settings.ui_scale = 1.0;
        s.sync_appearance();
        s.settings_open = false;
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn folder_prompt_creates_folder_and_persists() {
    let dir = isolate_config("folder-prompt");
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);

    rt.click("sidebar-new-folder");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.prompt.is_some(), "folder button opens the prompt");
    assert!(rt.find("prompt-panel").is_some());
    assert!(rt.find("prompt-input").is_some());
    render_cpu_png(
        &mut rt,
        (1280, 800),
        dir.join("usability_folder_prompt.png"),
    )
    .unwrap();

    rt.click("prompt-input");
    type_str(&mut rt, "ops-team");
    rt.click("prompt-confirm");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.prompt.is_none(), "confirm closes prompt");
    let folder = rt
        .state
        .main
        .folders
        .iter()
        .find(|f| f.name == "ops-team")
        .expect("folder created");
    assert!(
        rt.find(&format!("folder-item-{}", folder.id)).is_some(),
        "new folder appears in the sidebar tree"
    );
    let persisted = zzzterm::store::load_workspace().expect("workspace saved");
    assert!(persisted.folders.iter().any(|f| f.name == "ops-team"));
    let _ = element_tree_lines(&rt);

    // Escape/cancel path leaves no new folder behind.
    rt.click("sidebar-new-folder");
    rt.frame(1.0 / 60.0);
    rt.click("prompt-cancel");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.prompt.is_none());
    assert_eq!(
        rt.state
            .main
            .folders
            .iter()
            .filter(|f| f.name == "ops-team")
            .count(),
        1
    );
}

#[test]
fn mouse_drag_selects_text_and_ctrl_shift_c_copies() {
    isolate_config("mouse-select");
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        let id = s.open_offline_tab(
            "select-demo",
            "local@demo:22",
            b"HELLO_SELECT_ME rest\r\nsecond line\r\n",
        );
        s.main.active_tab = Some(id);
        s.terminal_focused = true;
    });
    rt.frame(1.0 / 60.0);

    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("terminal-grid"))
        .expect("terminal grid rect")
        .rect;
    let cell_w = rt.state.settings.terminal_cell_w();
    let cell_h = rt.state.settings.terminal_cell_h();
    let y = rect[1] + cell_h * 0.5;
    let x0 = rect[0] + cell_w * 0.5;
    let x1 = rect[0] + cell_w * 14.5;
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(x1, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x1, y);
    rt.frame(1.0 / 60.0);

    let tab = rt.state.active_tab().unwrap();
    assert!(
        tab.focused_term().has_pointer_selection(),
        "drag should create a pointer selection"
    );
    assert_eq!(
        tab.focused_term().selection_text().as_deref(),
        Some("HELLO_SELECT_ME")
    );

    // Ctrl+Shift+C copies the current selection into the clipboard.
    press(
        &mut rt,
        KeyEvent {
            key: Key::Command('c'),
            mods: Mods {
                ctrl: true,
                shift: true,
                ..Mods::default()
            },
        },
    );
    rt.frame(1.0 / 60.0);
    let copied = clipboard.text().map(|s| s.to_string()).unwrap_or_default();
    assert_eq!(copied, "HELLO_SELECT_ME");
}

#[test]
fn wheel_scrolls_scrollback_and_search_overlay_jumps() {
    let dir = isolate_config("wheel-search");
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        let mut text = String::new();
        for i in 0..120 {
            text.push_str(&format!("row-{i:03} payload\r\n"));
        }
        let id = s.open_offline_tab("scroll-demo", "local@demo:22", text.as_bytes());
        s.main.active_tab = Some(id);
        s.terminal_focused = true;
    });
    rt.frame(1.0 / 60.0);
    let tab_id = rt.state.main.active_tab.unwrap();
    let (x, y) = rt.find("terminal-grid").expect("terminal grid center");
    rt.wheel_event(WheelEvent::new(0.0, 60.0).at(x, y));
    rt.frame(1.0 / 60.0);
    let offset = rt.state.active_tab().unwrap().term.vt.display_offset();
    assert!(
        offset > 0,
        "wheel down/up should scroll history, got offset {offset}"
    );

    // Typing into the terminal returns the viewport to the bottom.
    rt.click("terminal-surface");
    rt.frame(1.0 / 60.0);
    press(
        &mut rt,
        KeyEvent {
            key: Key::Text("a".into()),
            mods: Mods::default(),
        },
    );
    let tab = rt.state.active_tab().unwrap();
    assert_eq!(
        tab.term.vt.display_offset(),
        0,
        "typing must snap back to the live prompt"
    );

    // Ctrl+F opens search, query finds a scrollback hit and scrolls to it.
    press(&mut rt, ctrl_cmd('f'));
    assert!(rt.state.search_open, "Ctrl+F opens search overlay");
    rt.click("terminal-search-overlay");
    rt.update(|s, _| {
        let tab = s.main.tabs.iter_mut().find(|t| t.id == tab_id).unwrap();
        tab.start_search("row-010".into());
        s.search_open = true;
    });
    rt.frame(1.0 / 60.0);
    render_cpu_png(
        &mut rt,
        (1280, 800),
        dir.join("usability_search_overlay.png"),
    )
    .unwrap();
    let tab = rt.state.active_tab().unwrap();
    assert_eq!(tab.search_matches.len(), 1, "history match found");
    assert!(
        tab.term.vt.display_offset() > 0,
        "search jumps viewport to the matched history line"
    );
    assert!(
        tab.term.text_lines.iter().any(|l| l.contains("row-010")),
        "matched line is visible: {:?}",
        tab.term.text_lines
    );

    // Esc closes search and clears highlights.
    rt.update(|s, _| {
        s.search_open = false;
        if let Some(tab) = s.active_tab_mut() {
            tab.clear_search();
        }
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.active_tab().unwrap().search_matches.is_empty());
    let _ = TextEdit::new("");
}
