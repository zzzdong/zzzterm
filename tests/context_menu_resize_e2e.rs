//! End-to-end tests for:
//! 1. Tab header right-click menu: "复制标签页" (fresh independent SSH connection) vs
//!    "复制会话" (extra shell channel on the SAME SSH session). Verifies shared vs
//!    independent connection identity, isolated shell env, and cloned tab surviving closing
//!    the original tab.
//! 2. Terminal right-click menu: 全选 (with highlight), 复制 (into clipboard), 粘贴 (from clipboard
//!    into shell), plus keyboard shortcut Ctrl+Shift+V.
//! 3. Adaptive terminal sizing: changing the window viewport and toggling sidebar/SFTP panels
//!    resizes the VT grid and sends `window-change` to the remote PTY (`stty size` / `tput cols`).

mod common;

use std::time::Duration;

use rune::{Key, Mods};
use zzzterm::model::ConnectionStatus;

use common::{
    SshdEnv, assert_ctx_menu_open, press_event, press_mod, pump_frames, right_click_key, snap,
    snap_size, type_line_in_terminal, wait_shell_ready, wait_until,
};

fn setup_sshd_host(rt: &mut rune::Runtime<zzzterm::model::AppState>, env: &SshdEnv) {
    env.connect_host(rt, 3);
    let id = rt.state.main.active_tab.unwrap();
    wait_shell_ready(rt, id, Duration::from_secs(10));
}

#[test]
fn tab_context_menu_duplicate_and_new_channel_clone() {
    let env = SshdEnv::load();
    env.require_reachable();
    let mut rt = env.runtime("tab-ctx");

    setup_sshd_host(&mut rt, &env);

    let orig_id = rt.state.main.active_tab.unwrap();

    // ---- Right-click tab header -> menu opens with both actions ----
    right_click_key(&mut rt, &format!("tab-{orig_id}"));
    assert_ctx_menu_open(&rt, "ctx-menu-item-tab-clone-channel");
    assert_ctx_menu_open(&rt, "ctx-menu-item-tab-duplicate");
    snap(&mut rt, "phase6_tab_context_menu");

    // ---- Clone via new SSH channel on the SAME russh connection ----
    rt.click("ctx-menu-item-tab-clone-channel");
    assert!(
        rt.state.open_menu.as_ref().is_none_or(|m| !m.is_open()),
        "menu closes after pick"
    );
    assert_eq!(rt.state.main.tabs.len(), 2, "clone creates a second tab");
    let clone_id = rt.state.main.active_tab.unwrap();
    assert_ne!(clone_id, orig_id);

    wait_shell_ready(&mut rt, clone_id, Duration::from_secs(10));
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
    wait_shell_ready(&mut rt, clone_id, Duration::from_secs(10));
    type_line_in_terminal(&mut rt, "export CH_MARK=clone_only");
    wait_until(&mut rt, Duration::from_secs(8), "clone env set", |s| {
        s.active_tab().is_some_and(|t| {
            t.term
                .text_lines
                .iter()
                .any(|l| l.contains("export CH_MARK=clone_only"))
        })
    });
    rt.update(|s, _| s.select_tab(orig_id));
    wait_shell_ready(&mut rt, orig_id, Duration::from_secs(10));
    type_line_in_terminal(&mut rt, "export CH_MARK=orig_only");
    type_line_in_terminal(&mut rt, "echo CHECK_$CH_MARK");
    wait_until(&mut rt, Duration::from_secs(8), "orig shell env", |s| {
        s.active_tab().is_some_and(|t| {
            t.term
                .text_lines
                .iter()
                .any(|l| l.trim() == "CHECK_orig_only")
        })
    });
    rt.update(|s, _| s.select_tab(clone_id));
    type_line_in_terminal(&mut rt, "echo CHECK_$CH_MARK");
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
    type_line_in_terminal(&mut rt, "echo SURVIVED_ORIG_CLOSE");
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
    wait_shell_ready(&mut rt, dup_id, Duration::from_secs(10));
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
    let env = SshdEnv::load();
    env.require_reachable();
    let mut rt = env.runtime("term-ctx");
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(1.0 / 60.0);
    setup_sshd_host(&mut rt, &env);

    // ---- 3) Adaptive size: initial viewport measured from window layout ----
    let (init_cols, init_lines) = {
        let t = rt.state.active_tab().unwrap();
        assert_eq!(t.term.vt.cols(), t.cols);
        assert_eq!(t.term.vt.lines(), t.lines);
        (t.cols, t.lines)
    };

    // Resize the window smaller and verify VT + PTY follow.
    rt.set_viewport((960.0, 640.0), 1.0);
    pump_frames(&mut rt, 3);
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
    type_line_in_terminal(&mut rt, "stty size");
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
    pump_frames(&mut rt, 3);
    let (wide_cols, wide_lines) = (
        rt.state.active_tab().unwrap().cols,
        rt.state.active_tab().unwrap().lines,
    );
    assert!(wide_cols > small_cols && wide_lines > small_lines);
    rt.update(|s, _| s.main.sidebar_open = !s.main.sidebar_open);
    pump_frames(&mut rt, 3);
    let toggled_cols = rt.state.active_tab().unwrap().cols;
    assert_ne!(
        toggled_cols, wide_cols,
        "sidebar toggle changes terminal width"
    );
    rt.update(|s, _| s.main.sidebar_open = !s.main.sidebar_open);
    pump_frames(&mut rt, 3);
    // Allow async PTY window-change round-trips and readline redisplay to settle before typing.
    std::thread::sleep(Duration::from_millis(300));
    pump_frames(&mut rt, 5);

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
    pump_frames(&mut rt, 5);
    type_line_in_terminal(&mut rt, "echo MARK_ALPHA_123");
    type_line_in_terminal(&mut rt, "echo MARK_BETA_456");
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

    snap_size(&mut rt, "phase6_terminal_context_menu", (1440, 900));

    // Click 全选 -> highlights rows, then right-click -> 复制 copies into clipboard.
    rt.click("ctx-menu-item-term-select-all");
    assert!(
        rt.state.active_tab().unwrap().sel_all,
        "全选 marks selection active"
    );
    snap_size(&mut rt, "phase6_terminal_select_all", (1440, 900));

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
            s.active_tab().is_some_and(|t| {
                t.term
                    .text_lines
                    .iter()
                    .any(|l| l.contains("echo PASTED_FROM_MENU_OK"))
            })
        },
    );
    press_event(
        &mut rt,
        rune::KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        },
    );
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
    press_event(
        &mut rt,
        rune::KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        },
    );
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
