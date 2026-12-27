//! Phase 1 / ui.md §5 step 4 end-to-end verification against a real local `sshd`:
//! russh transport -> alacritty_terminal -> El::grid -> keyboard back to shell.

mod common;

use std::time::Duration;

use zzzterm::model::ConnectionStatus;

use common::{
    SshdEnv, has_element, out_dir, pump_for, snap, type_line_in_terminal, wait_connected,
    wait_until,
};

#[test]
fn phase1_real_ssh_echo_hello_end_to_end() {
    let env = SshdEnv::load();
    env.require_reachable();

    let mut rt = env.runtime("ssh-e2e");
    env.connect_host(&mut rt, 3);
    wait_connected(&mut rt, Duration::from_secs(15));

    rt.click("terminal-surface");
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.terminal_focused,
        "terminal-surface click should mark terminal_focused (focused elements = {:?})",
        rt.elements()
            .iter()
            .filter(|e| e.focused)
            .map(|e| e.key.clone())
            .collect::<Vec<_>>()
    );

    type_line_in_terminal(&mut rt, "echo hello");
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "standalone `hello` output line",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term.text_lines.iter().any(|l| l.trim() == "hello")
                    && t.term.text_lines.iter().any(|l| l.contains("echo hello"))
            })
        },
    );

    // Second round-trip with SGR color + shell expansion through the real PTY stream.
    type_line_in_terminal(&mut rt, "printf '\\033[1;32mSGR_GREEN_OK\\033[0m\\n'");
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "SGR_GREEN_OK output from colored printf",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term.text_lines.iter().any(|l| l.contains("SGR_GREEN_OK"))
                    && t.term.text_lines.iter().any(|l| l.trim() == "SGR_GREEN_OK")
            })
        },
    );
    pump_for(&mut rt, Duration::from_millis(300));

    // Open SFTP panel on the same session; real subsystem populates home directory.
    rt.update(|s, _| {
        s.main.sftp.open = true;
    });
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "SFTP panel real directory listing on active tab",
        |s| {
            s.active_tab()
                .is_some_and(|t| t.sftp.ready && !t.sftp.files.is_empty())
        },
    );

    assert_eq!(
        rt.state.active_tab().unwrap().conn,
        ConnectionStatus::Connected
    );
    assert!(rt.state.active_tab().unwrap().term.received_bytes > 0);

    snap(&mut rt, "step4_ssh_echo_hello");

    let grid = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("terminal-grid"))
        .expect("terminal-grid (El::grid) must be present in element tree");
    assert!(
        grid.rect[2] > 400.0 && grid.rect[3] > 300.0,
        "grid rect too small: {:?}",
        grid.rect
    );

    // Status bar shows connected state and terminal dimensions (110×30 default).
    let lines = std::fs::read_to_string(out_dir().join("step4_ssh_echo_hello.txt")).unwrap();
    assert!(
        lines.contains("已连接") || lines.contains("110"),
        "status bar/tree lines: {lines:?}"
    );

    // Close tab -> sends SSH disconnect, removes tab and restores EmptyState.
    rt.update(|s, _| s.close_active_tab());
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.main.active_tab.is_none());
    assert!(has_element(&rt, "no-tabs-empty"));
}
