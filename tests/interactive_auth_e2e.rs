//! Interactive SSH login end-to-end verification against real OpenSSH:
//! - Profile password left empty -> server password prompt rendered inside `El::grid` terminal,
//!   password typed via Rune keyboard events is NOT echoed, wrong attempt re-prompts, right
//!   password authenticates and opens shell + SFTP.
//! - Encrypted private key without stored passphrase -> inline passphrase prompt -> wrong attempt
//!   retries -> correct passphrase authenticates without echoing the passphrase.
//! - Non-interactive `spawn_connection_test` with bad password fails fast (never hangs on prompt).

use std::time::{Duration, Instant};

use rune::{Key, KeyEvent, Mods};
use zzzterm::headless::{element_tree_lines, render_cpu_png};
use zzzterm::model::{
    AppState, AuthMethod, ConnectionStatus, HostEntry, HostStatus, SettingsState,
};
use zzzterm::transport::{SshAuth, SshTarget, spawn_connection_test};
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

fn type_str(rt: &mut rune::Runtime<AppState>, text: &str) {
    for ch in text.chars() {
        press(rt, Key::Text(ch.to_string()));
    }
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
    panic!("timeout waiting for {label}\nscreen:\n{}", screen_text(rt));
}

fn type_into_terminal(rt: &mut rune::Runtime<AppState>, text: &str) {
    rt.click("terminal-surface");
    rt.frame(1.0 / 60.0);
    type_str(rt, text);
}

fn type_line_into_terminal(rt: &mut rune::Runtime<AppState>, text: &str) {
    type_into_terminal(rt, text);
    press(rt, Key::Enter);
}

#[test]
fn interactive_password_and_encrypted_key_login_against_real_sshd() {
    let host = std::env::var("ZZZTERM_TEST_SSH_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port: u16 = std::env::var("ZZZTERM_TEST_SSH_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12222);
    let user = std::env::var("ZZZTERM_TEST_SSH_USER")
        .unwrap_or_else(|_| std::env::var("USER").unwrap_or_else(|_| "alex".into()));
    let password =
        std::env::var("ZZZTERM_TEST_SSH_PASSWORD").unwrap_or_else(|_| "zzzterm-test-pw".into());
    let key_pass =
        std::env::var("ZZZTERM_TEST_KEY_PASSPHRASE").unwrap_or_else(|_| "keypass123".into());
    let encrypted_key = "/tmp/zzzterm-sshd/encrypted_key";

    if std::net::TcpStream::connect((host.as_str(), port)).is_err() {
        panic!("test sshd not reachable; run via scripts/with-test-sshd.sh");
    }
    assert!(
        std::path::Path::new(encrypted_key).exists(),
        "encrypted test key missing"
    );

    // Non-interactive connection test must fail fast on bad password even if `interactive` is set.
    {
        let target = SshTarget {
            host: host.clone(),
            port,
            username: user.clone(),
            auth: SshAuth::Password("definitely-wrong-pw".into()),
            cols: 80,
            rows: 24,
            keepalive_secs: Some(30),
            interactive: true,
            jump: None,
            host_key_policy: zzzterm::known_hosts::HostKeyPolicy::default(),
            proxy: None,
            port_forwards: Vec::new(),
            startup_command: None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_connection_test(target, tx, std::sync::Arc::new(std::sync::Mutex::new(None)));
        match rx.recv_timeout(Duration::from_secs(8)) {
            Ok(Err(_)) => {}
            other => panic!("expected non-interactive connection test to fail fast, got {other:?}"),
        }
    }

    let cfg_dir = out_dir().join("test-config-interactive-e2e");
    let _ = std::fs::remove_dir_all(&cfg_dir);
    SettingsState::set_config_dir_override(Some(cfg_dir));

    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);

    // ---- Case 1: interactive password prompt (profile password left blank) ----
    rt.update(|s, _| {
        let h = s.main.hosts.iter_mut().find(|h| h.id == 3).unwrap();
        h.host = host.clone();
        h.port = port;
        h.username = user.clone();
        h.auth = AuthMethod::Password;
        h.password = String::new();
        s.connect_host(3);
        s.terminal_focused = true;
    });

    wait_until(
        &mut rt,
        Duration::from_secs(15),
        "terminal password prompt rendered",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.conn == ConnectionStatus::Connecting
                    && t.term.text_lines.iter().any(|l| l.contains("'s password:"))
            })
        },
    );
    let dir = out_dir();
    render_cpu_png(
        &mut rt,
        (1280, 800),
        dir.join("phase4_interactive_password_prompt.png"),
    )
    .unwrap();

    // Wrong password attempt: must not be echoed on screen, and must re-prompt.
    type_line_into_terminal(&mut rt, "wrong-password-xyz");
    for _ in 0..4 {
        frame_tick(&mut rt);
    }
    assert!(
        !screen_text(&rt).contains("wrong-password-xyz"),
        "typed password must not echo in terminal screen:\n{}",
        screen_text(&rt)
    );
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "wrong password rejected and re-prompted",
        |s| {
            s.active_tab().is_some_and(|t| {
                let screen = t.term.text_lines.join("\n");
                screen.contains("Permission denied, please try again.")
                    && screen.matches("'s password:").count() >= 2
            })
        },
    );

    // Correct password typed via keyboard.
    type_line_into_terminal(&mut rt, &password);
    wait_until(
        &mut rt,
        Duration::from_secs(15),
        "interactive password auth Connected",
        |s| {
            s.active_tab()
                .is_some_and(|t| t.conn == ConnectionStatus::Connected)
        },
    );
    assert!(
        !screen_text(&rt).contains(&password),
        "correct password must never echo"
    );

    type_line_into_terminal(&mut rt, "echo after_interactive_pw");
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "shell output after interactive password login",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term
                    .text_lines
                    .iter()
                    .any(|l| l.trim() == "after_interactive_pw")
            })
        },
    );
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "SFTP ready on interactively-authenticated session",
        |s| s.active_tab().is_some_and(|t| t.sftp.ready),
    );

    render_cpu_png(
        &mut rt,
        (1280, 800),
        dir.join("phase4_interactive_password.png"),
    )
    .unwrap();
    std::fs::write(
        dir.join("phase4_interactive_password.txt"),
        element_tree_lines(&rt).join("\n"),
    )
    .unwrap();
    for key in ["terminal-grid", "status-connection", "status-zmodem"] {
        assert!(
            rt.elements().iter().any(|e| e.key.as_deref() == Some(key)),
            "missing element {key}"
        );
    }

    // ---- Case 2: encrypted private key with blank passphrase -> interactive passphrase prompt ----
    let extra_id = 910u64;
    rt.update(|s, _| {
        s.main.hosts.push(HostEntry {
            id: extra_id,
            name: "encrypted-key-host".into(),
            host: host.clone(),
            port,
            username: user.clone(),
            auth: AuthMethod::PrivateKey,
            password: String::new(),
            key_path: encrypted_key.to_string(),
            key_passphrase: String::new(),
            favorite: false,
            recent: false,
            status: HostStatus::Disconnected,
            open_tab: None,
            folder_id: None,
            jump: None,
            proxy: None,
            port_forwards: Vec::new(),
            keepalive: true,
            accept_unknown_host: true,
            startup_command: String::new(),
            last_used: 0,
        });
        s.connect_host(extra_id);
        s.terminal_focused = true;
    });

    wait_until(
        &mut rt,
        Duration::from_secs(15),
        "passphrase prompt for encrypted key",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term
                    .text_lines
                    .iter()
                    .any(|l| l.contains("Enter passphrase for key"))
            })
        },
    );

    type_line_into_terminal(&mut rt, "bad-passphrase-xyz");
    wait_until(
        &mut rt,
        Duration::from_secs(5),
        "wrong passphrase triggers retry",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term
                    .text_lines
                    .join("\n")
                    .contains("Passphrase incorrect")
            })
        },
    );
    assert!(
        !screen_text(&rt).contains("bad-passphrase-xyz"),
        "wrong passphrase must not echo"
    );

    type_line_into_terminal(&mut rt, &key_pass);
    wait_until(
        &mut rt,
        Duration::from_secs(15),
        "encrypted key passphrase auth Connected",
        |s| {
            s.active_tab()
                .is_some_and(|t| t.conn == ConnectionStatus::Connected)
        },
    );
    assert!(
        !screen_text(&rt).contains(&key_pass),
        "key passphrase must never echo on screen"
    );

    type_line_into_terminal(&mut rt, "echo after_key_passphrase");
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "shell output after encrypted key login",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term
                    .text_lines
                    .iter()
                    .any(|l| l.trim() == "after_key_passphrase")
            })
        },
    );

    render_cpu_png(
        &mut rt,
        (1280, 800),
        dir.join("phase4_interactive_keypass.png"),
    )
    .unwrap();
    std::fs::write(
        dir.join("phase4_interactive_keypass.txt"),
        element_tree_lines(&rt).join("\n"),
    )
    .unwrap();
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("terminal-grid"))
    );
}
