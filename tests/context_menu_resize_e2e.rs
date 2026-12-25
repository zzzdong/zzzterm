//! End-to-end tests for:
//! 1. Tab header right-click menu: "复制标签页" (fresh independent SSH connection) vs
//!    "复制会话" (extra shell channel on the SAME SSH session). Verifies shared vs
//!    independent connection identity, isolated shell env, and cloned tab surviving closing
//!    the original tab.
//! 2. Terminal right-click menu: 全选 (with highlight), 复制 (into clipboard), 粘贴 (from clipboard
//!    into shell), plus keyboard shortcut Ctrl+Shift+V.
//! 3. Adaptive terminal sizing: changing the window viewport and toggling sidebar/SFTP panels
//!    resizes the VT grid and sends `window-change` to the remote PTY (`stty size` / `tput cols`).

use std::time::{Duration, Instant};

use rune::{Key, KeyEvent, Mods};
use zzzterm::headless::{element_tree_lines, render_cpu_png};
use zzzterm::model::{AppState, ConnectionStatus, SettingsState};
use zzzterm::ui;

fn out_dir() -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/ui-verification");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn press_mod(rt: &mut rune::Runtime<AppState>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

fn press(rt: &mut rune::Runtime<AppState>, key: Key) {
    press_mod(rt, key, Mods::default());
}

fn type_line(rt: &mut rune::Runtime<AppState>, text: &str) {
    rt.click("terminal-surface");
    rt.frame(1.0 / 60.0);
    for ch in text.chars() {
        press(rt, Key::Text(ch.to_string()));
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(30));
    press(rt, Key::Enter);
    std::thread::sleep(Duration::from_millis(80));
}

fn screen_contains_prompt_input(s: &AppState, needle: &str) -> bool {
    s.active_tab()
        .is_some_and(|t| t.term.text_lines.iter().any(|l| l.contains(needle)))
}

fn frame_tick(rt: &mut rune::Runtime<AppState>) {
    rt.frame(0.03);
    std::thread::sleep(Duration::from_millis(12));
}

fn screen_text(rt: &rune::Runtime<AppState>) -> String {
    rt.state
        .active_tab()
        .map(|t| t.term.text_lines.join("\n"))
        .unwrap_or_default()
}

fn wait_until(
    rt: &mut rune::Runtime<AppState>,
    timeout: Duration,
    label: &str,
    cond: impl Fn(&AppState) -> bool,
) {
    let start = Instant::now();
    while start.elapsed() < timeout {
        frame_tick(rt);
        if cond(&rt.state) {
            return;
        }
    }
    panic!(
        "timeout waiting for {label}\nactive screen:\n{}\ntabs: {:?}",
        screen_text(rt),
        rt.state
            .main
            .tabs
            .iter()
            .map(|t| (t.id, &t.title, &t.conn))
            .collect::<Vec<_>>()
    );
}

fn right_click_at(rt: &mut rune::Runtime<AppState>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
}

fn right_click_key(rt: &mut rune::Runtime<AppState>, key: &str) {
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("element {key} not found for right click"))
        .rect;
    let x = rect[0] + 20.0_f32.min(rect[2] * 0.25);
    let y = rect[1] + rect[3] * 0.5;
    right_click_at(rt, x, y);
}

fn assert_ctx_menu_open(rt: &rune::Runtime<AppState>, expected_item_key: &str) {
    assert!(
        rt.state.open_menu.as_ref().is_some_and(|m| m.is_open()),
        "context menu should be open in AppState"
    );
    let keys: Vec<String> = rt
        .elements()
        .iter()
        .filter_map(|e| e.key.clone())
        .filter(|k| k.contains("ctx-menu"))
        .collect();
    assert!(
        keys.iter().any(|k| k == expected_item_key),
        "expected menu item {expected_item_key}; ctx-menu element keys: {keys:?}"
    );
}

fn prompt_line_count(s: &AppState, tab_id: u64) -> usize {
    s.main
        .tabs
        .iter()
        .find(|t| t.id == tab_id)
        .map(|t| {
            t.term
                .text_lines
                .iter()
                .filter(|l| {
                    let t = l.trim_end();
                    t.ends_with('#') || t.ends_with('$')
                })
                .count()
        })
        .unwrap_or(0)
}

/// Probes the PTY with a newline and waits for a fresh prompt line, guaranteeing the remote
/// interactive shell has finished startup/redraw and is reading commands.
fn wait_shell_ready(rt: &mut rune::Runtime<AppState>, tab_id: u64) {
    wait_until(
        rt,
        Duration::from_secs(10),
        "tab Connected for prompt probe",
        |s| {
            s.main
                .tabs
                .iter()
                .any(|t| t.id == tab_id && t.conn == ConnectionStatus::Connected)
        },
    );
    std::thread::sleep(Duration::from_millis(150));
    let before = prompt_line_count(&rt.state, tab_id);
    rt.update(|s, _| {
        if let Some(t) = s.main.tabs.iter().find(|t| t.id == tab_id) {
            t.term.send_input(b"\r".to_vec());
        }
    });
    wait_until(
        rt,
        Duration::from_secs(8),
        "fresh shell prompt after probe",
        |s| prompt_line_count(s, tab_id) > before,
    );
}

fn setup_sshd_host(rt: &mut rune::Runtime<AppState>) {
    rt.update(|s, _| {
        let h = s.main.hosts.iter_mut().find(|h| h.id == 3).unwrap();
        h.host = "127.0.0.1".into();
        h.port = 12222;
        h.auth = zzzterm::model::AuthMethod::PrivateKey;
        h.key_path = "/tmp/zzzterm-sshd/client_key".into();
        h.key_passphrase.clear();
        h.password.clear();
        s.connect_host(3);
        s.terminal_focused = true;
    });
    let id = rt.state.main.active_tab.unwrap();
    wait_shell_ready(rt, id);
}

#[test]
fn tab_context_menu_duplicate_and_new_channel_clone() {
    let cfg_dir = out_dir().join("test-config-tab-ctx");
    let _ = std::fs::remove_dir_all(&cfg_dir);
    SettingsState::set_config_dir_override(Some(cfg_dir));
    assert!(
        std::path::Path::new("/tmp/zzzterm-sshd/client_key").exists(),
        "test sshd key missing"
    );

    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);
    setup_sshd_host(&mut rt);

    let orig_id = rt.state.main.active_tab.unwrap();

    // ---- Right-click tab header -> menu opens with both actions ----
    right_click_key(&mut rt, &format!("tab-{orig_id}"));
    assert_ctx_menu_open(&rt, "ctx-menu-item-tab-clone-channel");
    assert_ctx_menu_open(&rt, "ctx-menu-item-tab-duplicate");
    let dir = out_dir();
    render_cpu_png(
        &mut rt,
        (1280, 800),
        dir.join("phase6_tab_context_menu.png"),
    )
    .unwrap();
    std::fs::write(
        dir.join("phase6_tab_context_menu.txt"),
        element_tree_lines(&rt).join("\n"),
    )
    .unwrap();

    // ---- Clone via new SSH channel on the SAME russh connection ----
    rt.click("ctx-menu-item-tab-clone-channel");
    assert!(
        rt.state.open_menu.as_ref().is_none_or(|m| !m.is_open()),
        "menu closes after pick"
    );
    assert_eq!(rt.state.main.tabs.len(), 2, "clone creates a second tab");
    let clone_id = rt.state.main.active_tab.unwrap();
    assert_ne!(clone_id, orig_id);

    wait_shell_ready(&mut rt, clone_id);
    {
        let orig_session = rt
            .state
            .main
            .tabs
            .iter()
            .find(|t| t.id == orig_id)
            .unwrap()
            .term
            .session
            .as_ref()
            .unwrap();
        let clone_session = rt
            .state
            .main
            .tabs
            .iter()
            .find(|t| t.id == clone_id)
            .unwrap()
            .term
            .session
            .as_ref()
            .unwrap();
        assert!(
            orig_session.shares_connection_with(clone_session),
            "new-SSH-channel clone must reuse the existing SSH connection (no new TCP/auth)"
        );
    }

    // Distinct shells on the same connection: set different env vars in each tab.
    rt.update(|s, _| s.select_tab(clone_id));
    wait_shell_ready(&mut rt, clone_id);
    type_line(&mut rt, "export CH_MARK=clone_only");
    wait_until(&mut rt, Duration::from_secs(8), "clone env set", |s| {
        s.active_tab().is_some_and(|t| {
            t.term
                .text_lines
                .iter()
                .any(|l| l.contains("export CH_MARK=clone_only"))
        })
    });
    rt.update(|s, _| s.select_tab(orig_id));
    wait_shell_ready(&mut rt, orig_id);
    type_line(&mut rt, "export CH_MARK=orig_only");
    type_line(&mut rt, "echo CHECK_$CH_MARK");
    wait_until(&mut rt, Duration::from_secs(8), "orig shell env", |s| {
        s.active_tab().is_some_and(|t| {
            t.term
                .text_lines
                .iter()
                .any(|l| l.trim() == "CHECK_orig_only")
        })
    });
    rt.update(|s, _| s.select_tab(clone_id));
    type_line(&mut rt, "echo CHECK_$CH_MARK");
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "cloned shell env is independent from orig",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term
                    .text_lines
                    .iter()
                    .any(|l| l.trim() == "CHECK_clone_only")
            })
        },
    );

    // Close the ORIGINAL tab; the cloned channel tab must survive on the shared connection.
    right_click_key(&mut rt, &format!("tab-{orig_id}"));
    rt.click("ctx-menu-item-tab-close");
    assert_eq!(rt.state.main.tabs.len(), 1);
    assert!(rt.state.main.tabs.iter().all(|t| t.id != orig_id));
    rt.update(|s, _| s.select_tab(clone_id));
    type_line(&mut rt, "echo SURVIVED_ORIG_CLOSE");
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "cloned channel survives primary tab close",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.conn == ConnectionStatus::Connected
                    && t.term
                        .text_lines
                        .iter()
                        .any(|l| l.trim() == "SURVIVED_ORIG_CLOSE")
            })
        },
    );

    // ---- Duplicate tab via context menu -> fresh independent SSH connection ----
    right_click_key(&mut rt, &format!("tab-{clone_id}"));
    rt.click("ctx-menu-item-tab-duplicate");
    assert_eq!(rt.state.main.tabs.len(), 2);
    let dup_id = rt.state.main.active_tab.unwrap();
    wait_shell_ready(&mut rt, dup_id);
    {
        let clone_session = rt
            .state
            .main
            .tabs
            .iter()
            .find(|t| t.id == clone_id)
            .unwrap()
            .term
            .session
            .as_ref()
            .unwrap();
        let dup_session = rt
            .state
            .main
            .tabs
            .iter()
            .find(|t| t.id == dup_id)
            .unwrap()
            .term
            .session
            .as_ref()
            .unwrap();
        assert!(
            !clone_session.shares_connection_with(dup_session),
            "复制标签页 must open an independent SSH connection, not a channel on the existing one"
        );
    }

    // Close others from tab menu keeps only the right-clicked tab.
    right_click_key(&mut rt, &format!("tab-{dup_id}"));
    rt.click("ctx-menu-item-tab-close-others");
    assert_eq!(rt.state.main.tabs.len(), 1);
    assert_eq!(rt.state.main.active_tab, Some(dup_id));
}

#[test]
fn terminal_context_menu_select_all_copy_paste_and_adaptive_resize() {
    let cfg_dir = out_dir().join("test-config-term-ctx");
    let _ = std::fs::remove_dir_all(&cfg_dir);
    SettingsState::set_config_dir_override(Some(cfg_dir));

    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(1.0 / 60.0);
    setup_sshd_host(&mut rt);

    // ---- 3) Adaptive size: initial viewport measured from window layout ----
    let (init_cols, init_lines) = {
        let t = rt.state.active_tab().unwrap();
        assert_eq!(t.term.vt.cols(), t.cols);
        assert_eq!(t.term.vt.lines(), t.lines);
        (t.cols, t.lines)
    };

    // Resize the window smaller and verify VT + PTY follow.
    rt.set_viewport((960.0, 640.0), 1.0);
    for _ in 0..3 {
        rt.frame(0.03);
    }
    let (small_cols, small_lines) = {
        let t = rt.state.active_tab().unwrap();
        assert_eq!(t.term.vt.cols(), t.cols, "VT cols follow viewport");
        assert_eq!(t.term.vt.lines(), t.lines, "VT lines follow viewport");
        (t.cols, t.lines)
    };
    assert!(
        small_cols < init_cols && small_lines < init_lines,
        "smaller window shrinks grid: init {init_cols}x{init_lines}, now {small_cols}x{small_lines}"
    );

    // Verify remote PTY received window-change: `stty size` prints "rows cols".
    type_line(&mut rt, "stty size");
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "remote PTY size matches resized grid",
        |s| {
            s.active_tab().is_some_and(|t| {
                let expected = format!("{small_lines} {small_cols}");
                t.term.text_lines.iter().any(|l| l.trim() == expected)
            })
        },
    );

    // Resize larger and toggle sidebar (layout change without window resize also adapts).
    rt.set_viewport((1440.0, 900.0), 1.0);
    for _ in 0..3 {
        rt.frame(0.03);
    }
    let (wide_cols, wide_lines) = (
        rt.state.active_tab().unwrap().cols,
        rt.state.active_tab().unwrap().lines,
    );
    assert!(wide_cols > small_cols && wide_lines > small_lines);
    rt.update(|s, _| s.main.sidebar_open = !s.main.sidebar_open);
    for _ in 0..3 {
        rt.frame(0.03);
    }
    let toggled_cols = rt.state.active_tab().unwrap().cols;
    assert_ne!(
        toggled_cols, wide_cols,
        "sidebar toggle changes terminal width"
    );
    rt.update(|s, _| s.main.sidebar_open = !s.main.sidebar_open);
    for _ in 0..3 {
        rt.frame(0.03);
    }
    // Allow async PTY window-change round-trips and readline redisplay to settle before typing.
    std::thread::sleep(Duration::from_millis(300));
    for _ in 0..5 {
        frame_tick(&mut rt);
    }

    // Print unique markers to select & copy.
    press_mod(
        &mut rt,
        Key::Command('C'),
        Mods {
            ctrl: true,
            ..Mods::default()
        },
    );
    std::thread::sleep(Duration::from_millis(150));
    for _ in 0..5 {
        frame_tick(&mut rt);
    }
    type_line(&mut rt, "echo MARK_ALPHA_123");
    type_line(&mut rt, "echo MARK_BETA_456");
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "marker output lines",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term
                    .text_lines
                    .iter()
                    .any(|l| l.trim() == "MARK_ALPHA_123")
                    && t.term
                        .text_lines
                        .iter()
                        .any(|l| l.trim() == "MARK_BETA_456")
            })
        },
    );

    // ---- 2) Right-click terminal -> menu has 全选 / 复制 / 粘贴; 复制 disabled before selection ----
    right_click_key(&mut rt, "terminal-surface");
    assert_ctx_menu_open(&rt, "ctx-menu-item-term-select-all");
    assert_ctx_menu_open(&rt, "ctx-menu-item-term-copy");
    assert_ctx_menu_open(&rt, "ctx-menu-item-term-paste");
    let copy_disabled = rt
        .state
        .open_menu
        .as_ref()
        .and_then(|m| m.menu().entries().get(1).cloned())
        .and_then(|e| match e {
            rune::PopupEntry::Item(it) => Some(!it.is_enabled()),
            _ => None,
        })
        .unwrap_or(false);
    assert!(
        copy_disabled,
        "复制 should be disabled until 全选 is performed"
    );

    let dir = out_dir();
    render_cpu_png(
        &mut rt,
        (1440, 900),
        dir.join("phase6_terminal_context_menu.png"),
    )
    .unwrap();
    std::fs::write(
        dir.join("phase6_terminal_context_menu.txt"),
        element_tree_lines(&rt).join("\n"),
    )
    .unwrap();

    // Click 全选 -> highlights rows, then right-click -> 复制 copies into clipboard.
    rt.click("ctx-menu-item-term-select-all");
    assert!(
        rt.state.active_tab().unwrap().sel_all,
        "全选 marks selection active"
    );
    render_cpu_png(
        &mut rt,
        (1440, 900),
        dir.join("phase6_terminal_select_all.png"),
    )
    .unwrap();

    right_click_key(&mut rt, "terminal-surface");
    rt.click("ctx-menu-item-term-copy");
    let copied = clipboard.text().map(|z| z.to_string()).unwrap_or_default();
    assert!(
        copied.contains("MARK_ALPHA_123") && copied.contains("MARK_BETA_456"),
        "clipboard must contain selected terminal lines, got: {copied:?}"
    );
    assert!(
        !rt.state.open_menu.as_ref().is_some_and(|m| m.is_open()),
        "menu closed after 复制"
    );

    // Clear selection via right-click menu item 取消选择.
    right_click_key(&mut rt, "terminal-surface");
    rt.click("ctx-menu-item-term-clear-selection");
    assert!(!rt.state.active_tab().unwrap().sel_all);

    // Paste via context menu from a fresh clipboard string.
    clipboard.set_text("echo PASTED_FROM_MENU_OK");
    right_click_key(&mut rt, "terminal-surface");
    rt.click("ctx-menu-item-term-paste");
    // Terminal paste types the text (does not auto-press Enter); assert it landed unmodified then run it.
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "pasted command text typed into shell",
        |s| {
            s.active_tab()
                .is_some_and(|_| screen_contains_prompt_input(s, "echo PASTED_FROM_MENU_OK"))
        },
    );
    press(&mut rt, Key::Enter);
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "pasted command executed by shell",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term
                    .text_lines
                    .iter()
                    .any(|l| l.trim() == "PASTED_FROM_MENU_OK")
            })
        },
    );

    // Also test Ctrl+Shift+V keyboard paste path.
    clipboard.set_text("echo PASTED_CTRL_SHIFT_V_OK");
    press_mod(
        &mut rt,
        Key::Command('V'),
        Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        },
    );
    std::thread::sleep(Duration::from_millis(150));
    press(&mut rt, Key::Enter);
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "Ctrl+Shift+V paste executed",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term
                    .text_lines
                    .iter()
                    .any(|l| l.trim() == "PASTED_CTRL_SHIFT_V_OK")
            })
        },
    );
}
