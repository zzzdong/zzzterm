//! Phase 1 / ui.md §5 step 4 end-to-end verification against a real local `sshd`:
//! russh transport -> alacritty_terminal -> El::grid -> keyboard back to shell.
//!
//! Requires `/tmp/zzzterm-sshd` (sshd on 127.0.0.1:12222, user `alex`, key `client_key`).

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

fn press(rt: &mut rune::Runtime<AppState>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn type_line(rt: &mut rune::Runtime<AppState>, line: &str) {
    for ch in line.chars() {
        press(rt, Key::Text(ch.to_string()));
    }
    press(rt, Key::Enter);
}

fn pump_for(rt: &mut rune::Runtime<AppState>, dur: Duration) {
    let start = Instant::now();
    while start.elapsed() < dur {
        rt.frame(0.05);
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_until(
    rt: &mut rune::Runtime<AppState>,
    timeout: Duration,
    label: &str,
    cond: impl Fn(&AppState) -> bool,
) {
    let start = Instant::now();
    while start.elapsed() < timeout {
        rt.frame(0.05);
        if cond(&rt.state) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let lines = rt
        .state
        .active_tab()
        .map(|t| t.term.text_lines.join("\n"))
        .unwrap_or_default();
    panic!("timeout waiting for {label}; terminal screen so far:\n{lines}");
}

#[test]
fn phase1_real_ssh_echo_hello_end_to_end() {
    let host = std::env::var("ZZZTERM_TEST_SSH_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port: u16 = std::env::var("ZZZTERM_TEST_SSH_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12222);
    let user = std::env::var("ZZZTERM_TEST_SSH_USER")
        .unwrap_or_else(|_| std::env::var("USER").unwrap_or_else(|_| "alex".into()));
    let key = std::env::var("ZZZTERM_TEST_SSH_KEY")
        .unwrap_or_else(|_| "/tmp/zzzterm-sshd/client_key".into());

    if !std::path::Path::new(&key).exists()
        || std::net::TcpStream::connect((host.as_str(), port)).is_err()
    {
        panic!(
            "test sshd not reachable at {host}:{port}; run tests via scripts/with-test-sshd.sh (or start a container sshd and set ZZZTERM_TEST_SSH_*)"
        );
    }

    let cfg_dir = out_dir().join("test-config-ssh-e2e");
    let _ = std::fs::remove_dir_all(&cfg_dir);
    SettingsState::set_config_dir_override(Some(cfg_dir));
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);

    // Connect via seeded host id=3, pointed at the configured test server.
    rt.update(|s, _| {
        let h = s.main.hosts.iter_mut().find(|h| h.id == 3).unwrap();
        h.host = host.clone();
        h.port = port;
        h.username = user.clone();
        h.key_path = key.clone();
        s.connect_host(3);
    });
    rt.frame(1.0 / 60.0);

    wait_until(
        &mut rt,
        Duration::from_secs(15),
        "SSH Connected + initial shell prompt",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.conn == ConnectionStatus::Connected
                    && t.term.text_lines.iter().any(|l| {
                        let t = l.trim_end();
                        t.ends_with('$') || t.ends_with('#') || t.ends_with('%')
                    })
            })
        },
    );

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

    type_line(&mut rt, "echo hello");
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
    type_line(&mut rt, "printf '\\033[1;32mSGR_GREEN_OK\\033[0m\\n'");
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

    let dir = out_dir();
    render_cpu_png(&mut rt, (1280, 800), dir.join("step4_ssh_echo_hello.png")).unwrap();
    let lines = element_tree_lines(&rt);
    std::fs::write(dir.join("step4_ssh_echo_hello.txt"), lines.join("\n")).unwrap();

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
    assert!(
        lines
            .iter()
            .any(|l| l.contains("已连接") || l.contains("110")),
        "status bar/tree lines: {lines:?}"
    );

    // Close tab -> sends SSH disconnect, removes tab and restores EmptyState.
    rt.update(|s, _| s.close_active_tab());
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.main.active_tab.is_none());
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("no-tabs-empty"))
    );
}
