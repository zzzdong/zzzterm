//! Interactive SSH login end-to-end verification against real OpenSSH:
//! - Profile password left empty -> server password prompt rendered inside `El::grid` terminal,
//!   password typed via Rune keyboard events is NOT echoed, wrong attempt re-prompts, right
//!   password authenticates and opens shell + SFTP.
//! - Encrypted private key without stored passphrase -> inline passphrase prompt -> wrong attempt
//!   retries -> correct passphrase authenticates without echoing the passphrase.
//! - Non-interactive `spawn_connection_test` with bad password fails fast (never hangs on prompt).

mod common;

use std::time::Duration;

use zzzterm::model::{ConnectionStatus, HostEntry, HostStatus};
use zzzterm::transport::{SshAuth, SshTarget, spawn_connection_test};

use common::{
    SshdEnv, has_element, pump_frames, screen_text, snap, snap_size, type_line_in_terminal,
    wait_until,
};

#[test]
fn interactive_password_and_encrypted_key_login_against_real_sshd() {
    let env = SshdEnv::load();
    env.require_reachable();
    assert!(
        env.encrypted_key.exists(),
        "encrypted test key {} missing",
        env.encrypted_key.display()
    );

    // Non-interactive connection test must fail fast on bad password even if `interactive` is set.
    {
        let target = SshTarget {
            host: env.host.clone(),
            port: env.port,
            username: env.user.clone(),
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
            agent_forwarding: false,
            known_hosts_path: None,
            host_key_result: std::sync::Arc::new(std::sync::Mutex::new(None)),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_connection_test(target, tx, std::sync::Arc::new(std::sync::Mutex::new(None)));
        match rx.recv_timeout(Duration::from_secs(8)) {
            Ok(Err(_)) => {}
            other => panic!("expected non-interactive connection test to fail fast, got {other:?}"),
        }
    }

    let mut rt = env.runtime("interactive-e2e");

    // ---- Case 1: interactive password prompt (profile password left blank) ----
    rt.update(|s, _| {
        env.configure_host_entry(s, 3);
        let h = s.main.hosts.iter_mut().find(|h| h.id == 3).unwrap();
        h.auth = zzzterm::model::AuthMethod::Password;
        h.password.clear();
        h.key_path.clear();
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
    snap_size(&mut rt, "phase4_interactive_password_prompt", (1280, 800));

    // Wrong password attempt: must not be echoed on screen, and must re-prompt.
    type_line_in_terminal(&mut rt, "wrong-password-xyz");
    pump_frames(&mut rt, 4);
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
    type_line_in_terminal(&mut rt, &env.password);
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
        !screen_text(&rt).contains(&env.password),
        "correct password must never echo"
    );

    type_line_in_terminal(&mut rt, "echo after_interactive_pw");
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

    snap(&mut rt, "phase4_interactive_password");
    for key in ["terminal-grid", "status-connection", "status-zmodem"] {
        assert!(has_element(&rt, key), "missing element {key}");
    }

    // ---- Case 2: encrypted private key with blank passphrase -> interactive passphrase prompt ----
    let extra_id = 910u64;
    rt.update(|s, _| {
        s.main.hosts.push(HostEntry {
            id: extra_id,
            name: "encrypted-key-host".into(),
            host: env.host.clone(),
            port: env.port,
            username: env.user.clone(),
            auth: zzzterm::model::AuthMethod::PrivateKey,
            password: String::new(),
            key_path: env.encrypted_key.to_string_lossy().into_owned(),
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
            strict_host_key: false,
            startup_command: String::new(),
            last_used: 0,
            persist_secrets: true,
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

    type_line_in_terminal(&mut rt, "bad-passphrase-xyz");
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

    type_line_in_terminal(&mut rt, &env.key_passphrase);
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
        !screen_text(&rt).contains(&env.key_passphrase),
        "key passphrase must never echo on screen"
    );

    type_line_in_terminal(&mut rt, "echo after_key_passphrase");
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

    snap(&mut rt, "phase4_interactive_keypass");
    assert!(has_element(&rt, "terminal-grid"));
}
