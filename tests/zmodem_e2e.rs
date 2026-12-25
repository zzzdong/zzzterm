//! Phase 3 end-to-end ZMODEM verification against real OpenSSH PTY + GNU lrzsz 0.13.1
//! (`/usr/bin/lrzsz-sz` and `/usr/bin/lrzsz-rz`):
//! - Non-blocking `ZRQINIT` sniff on shell output -> `zmodem2` Receiver downloads file.
//! - Non-blocking `ZRINIT` sniff -> UI Offering card -> user types local path & clicks 发送.
//! - Separate ZMODEM progress UI (`zmodem-panel`, `zmodem-progress-bar`) + status bar label.
//! - UI-level mutual exclusion in both directions between SFTP and ZMODEM on the same tab.
//! - Shell channel stays alive: keyboard input after sessions executes normally.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use rune::{Key, KeyEvent, Mods};
use zzzterm::headless::{element_tree_lines, render_cpu_png};
use zzzterm::model::{AppState, ConnectionStatus, SettingsState, TransferStatus, ZmodemState};
use zzzterm::ui;

const BASE_DIR: &str = "/tmp/zzzterm-zm-e2e";
const SZ_BIN: &str = "/usr/bin/lrzsz-sz";
const RZ_BIN: &str = "/usr/bin/lrzsz-rz";

fn out_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/ui-verification");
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
    let tab = rt.state.active_tab();
    let transfers_dbg: Vec<_> = rt
        .state
        .main
        .transfers
        .iter()
        .map(|t| (t.id, t.name.clone(), t.status.clone(), t.progress))
        .collect();
    panic!(
        "timeout waiting for {label}\nzm={:?} detail={:?} notice={:?} sftp_err={:?}\ntransfers={transfers_dbg:?}\nscreen:\n{}",
        tab.map(|t| &t.zmodem),
        tab.map(|t| &t.zmodem_detail),
        tab.and_then(|t| t.zmodem_notice.clone()),
        tab.and_then(|t| t.sftp.error.clone()),
        tab.map(|t| t.term.text_lines.join("\n"))
            .unwrap_or_default()
    );
}

fn has_element(rt: &rune::Runtime<AppState>, key: &str) -> bool {
    rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
}

/// Deterministic binary payload with plenty of ZDLE (0x18) / control bytes to stress escaping.
fn write_prng_file(path: &std::path::Path, len: usize) {
    use std::io::Write;
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut buf = vec![0u8; 64 * 1024];
    let mut f = std::fs::File::create(path).unwrap();
    let mut left = len;
    while left > 0 {
        for b in buf.iter_mut() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *b = (state & 0xff) as u8;
        }
        buf[0] = 0x18;
        buf[1] = 0x11;
        buf[2] = 0x13;
        buf[3] = 0x0d;
        let n = left.min(buf.len());
        f.write_all(&buf[..n]).unwrap();
        left -= n;
    }
    f.flush().unwrap();
}

fn send_shell_cmd(rt: &mut rune::Runtime<AppState>, cmd: &str) {
    rt.update(|s, _| {
        s.active_tab()
            .unwrap()
            .term
            .send_input(format!("{cmd}\n").into_bytes());
    });
}

fn type_in_terminal(rt: &mut rune::Runtime<AppState>, cmd: &str) {
    rt.click("terminal-surface");
    rt.frame(1.0 / 60.0);
    for ch in cmd.chars() {
        press(rt, Key::Text(ch.to_string()));
    }
    press(rt, Key::Enter);
}

#[test]
fn phase3_real_lrzsz_zrqinit_zrinit_and_mutual_exclusion() {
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
        panic!("test sshd not reachable; run via scripts/with-test-sshd.sh");
    }
    if !std::path::Path::new(SZ_BIN).exists() || !std::path::Path::new(RZ_BIN).exists() {
        panic!("lrzsz-sz / lrzsz-rz must exist at /usr/bin/lrzsz-sz and /usr/bin/lrzsz-rz");
    }

    let _ = std::fs::remove_dir_all(BASE_DIR);
    std::fs::create_dir_all(format!("{BASE_DIR}/remote")).unwrap();
    std::fs::create_dir_all(format!("{BASE_DIR}/rz_inbox")).unwrap();
    let remote_src = format!("{BASE_DIR}/remote/zm_sample.bin");
    // 6 MB so progress UI can be observed mid-transfer over loopback.
    write_prng_file(std::path::Path::new(&remote_src), 6 * 1024 * 1024);

    let upload_local_path = PathBuf::from(format!("{BASE_DIR}/upload_via_zm.bin"));
    write_prng_file(&upload_local_path, 3 * 1024 * 1024);

    let local_dl_dir = out_dir().join("zm-downloads");
    let _ = std::fs::remove_dir_all(&local_dl_dir);
    std::fs::create_dir_all(&local_dl_dir).unwrap();

    let cfg_dir = out_dir().join("test-config-zm-e2e");
    let _ = std::fs::remove_dir_all(&cfg_dir);
    SettingsState::set_config_dir_override(Some(cfg_dir));

    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);
    let dl_dir_str = local_dl_dir.to_string_lossy().to_string();
    rt.update(|s, _| {
        let h = s.main.hosts.iter_mut().find(|h| h.id == 3).unwrap();
        h.host = host;
        h.port = port;
        h.username = user;
        h.key_path = key;
        s.main.sftp.download_dir = dl_dir_str;
        s.connect_host(3);
        s.main.sftp.open = true;
    });

    wait_until(
        &mut rt,
        Duration::from_secs(15),
        "SSH connected + shell prompt",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.conn == ConnectionStatus::Connected
                    && t.term
                        .text_lines
                        .iter()
                        .any(|l| l.contains('$') || l.contains('#'))
            })
        },
    );

    // ------------------------------------------------------------------
    // 1) Reverse direction mutual exclusion precondition check + ZRQINIT download.
    // ------------------------------------------------------------------
    send_shell_cmd(
        &mut rt,
        &format!("stty -icanon -echo -opost -ixon -icrnl; {SZ_BIN} {remote_src}; stty sane"),
    );

    // While ZMODEM is busy, SFTP upload/download must be rejected by mutual exclusion.
    let transfers_before = rt.state.main.transfers.len();
    let mut saw_busy_and_tested_sftp = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(30) {
        frame_tick(&mut rt);
        let busy = rt.state.active_tab().is_some_and(|t| t.zmodem.is_busy());
        if busy && !saw_busy_and_tested_sftp {
            rt.update(|s, _| {
                s.sftp_upload_local(PathBuf::from(format!("{BASE_DIR}/upload_via_zm.bin")));
                s.sftp_download_named(
                    "zm_sample.bin",
                    PathBuf::from("/tmp/should_not_exist_zm_dl"),
                );
            });
            assert_eq!(
                rt.state.main.transfers.len(),
                transfers_before,
                "SFTP transfer must be rejected while ZMODEM is busy on the same tab"
            );
            assert!(
                rt.state
                    .active_tab()
                    .unwrap()
                    .sftp
                    .error
                    .as_deref()
                    .unwrap_or("")
                    .contains("ZMODEM"),
                "SFTP rejection must explain ZMODEM mutual exclusion"
            );
            saw_busy_and_tested_sftp = true;
        }
        if has_element(&rt, "zmodem-progress-bar")
            && matches!(
                rt.state.active_tab().map(|t| &t.zmodem),
                Some(ZmodemState::Transferring { .. })
            )
        {
            render_cpu_png(
                &mut rt,
                (1280, 800),
                out_dir().join("phase3_zmodem_transfer.png"),
            )
            .unwrap();
            std::fs::write(
                out_dir().join("phase3_zmodem_transfer.txt"),
                element_tree_lines(&rt).join("\n"),
            )
            .unwrap();
        }
        let done = rt.state.active_tab().is_some_and(|t| {
            t.zmodem_notice
                .as_deref()
                .is_some_and(|n| n.contains("传输完成"))
        });
        if done {
            break;
        }
    }

    let received = local_dl_dir.join("zm_sample.bin");
    assert!(
        received.exists(),
        "expected sz download file at {} (state={:?})",
        received.display(),
        rt.state.active_tab().map(|t| &t.zmodem)
    );
    assert_eq!(
        std::fs::read(&received).unwrap(),
        std::fs::read(&remote_src).unwrap(),
        "received ZMODEM file must byte-match remote source"
    );
    assert!(
        saw_busy_and_tested_sftp,
        "test must observe ZMODEM busy state to verify SFTP exclusion"
    );
    assert!(
        rt.state
            .main
            .transfers
            .iter()
            .all(|t| t.status != TransferStatus::Running),
        "no SFTP transfer may be Running after rejected ZM-busy attempts"
    );
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "shell prompt restored after sz",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term
                    .text_lines
                    .iter()
                    .any(|l| l.trim_end().ends_with('$') || l.trim_end().ends_with('#'))
            })
        },
    );

    // Status bar ZMODEM label and completion notice visible, dismissible via UI button.
    assert!(
        has_element(&rt, "status-zmodem"),
        "status bar ZMODEM label present"
    );
    assert!(
        has_element(&rt, "zmodem-notice"),
        "completion notice banner present"
    );
    rt.click("zmodem-dismiss");
    rt.frame(1.0 / 60.0);
    assert!(
        !has_element(&rt, "zmodem-panel"),
        "dismiss removes idle ZMODEM card"
    );

    // Shell still responds via keyboard after ZMODEM session ended.
    type_in_terminal(&mut rt, "echo after_zmodem_dl");
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "echo after_zmodem_dl output",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term
                    .text_lines
                    .iter()
                    .any(|l| l.trim() == "after_zmodem_dl")
            })
        },
    );

    // ------------------------------------------------------------------
    // 2) Remote `rz` sends ZRINIT -> sniffer detects -> UI Offering -> upload via UI input.
    // ------------------------------------------------------------------
    send_shell_cmd(
        &mut rt,
        &format!(
            "cd {BASE_DIR}/rz_inbox && stty -icanon -echo -opost -ixon -icrnl; {RZ_BIN} -y; stty sane"
        ),
    );

    wait_until(
        &mut rt,
        Duration::from_secs(15),
        "ZrInit sniffed -> ZmodemState::Offering + upload input in element tree",
        |s| {
            s.active_tab()
                .is_some_and(|t| matches!(t.zmodem, ZmodemState::Offering))
        },
    );
    for _ in 0..4 {
        frame_tick(&mut rt);
    }
    assert!(
        has_element(&rt, "zmodem-upload-path"),
        "ZM upload path input present in Offering"
    );
    assert!(
        has_element(&rt, "zmodem-panel"),
        "independent ZMODEM card shown during Offering"
    );

    // While ZM is in Offering (busy), starting ZM manual send with SFTP busy must also fail (checked later).
    // Now type local path through the real ZMODEM card TextInput and click 发送文件.
    rt.click("zmodem-upload-path");
    rt.frame(1.0 / 60.0);
    type_str(&mut rt, upload_local_path.to_str().unwrap());
    assert_eq!(
        rt.state.main.sftp.zmodem_upload_edit.text,
        upload_local_path.to_str().unwrap()
    );
    rt.click("zmodem-send-btn");
    rt.frame(1.0 / 60.0);

    wait_until(
        &mut rt,
        Duration::from_secs(30),
        "upload completed to remote rz inbox",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.zmodem_notice
                    .as_deref()
                    .is_some_and(|n| n.contains("传输完成"))
            }) && std::path::Path::new(&format!("{BASE_DIR}/rz_inbox/upload_via_zm.bin")).exists()
        },
    );
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "uploaded bytes fully flushed on remote",
        |_s| {
            std::fs::metadata(format!("{BASE_DIR}/rz_inbox/upload_via_zm.bin"))
                .map(|m| m.len() == 3 * 1024 * 1024)
                .unwrap_or(false)
        },
    );
    assert_eq!(
        std::fs::read(format!("{BASE_DIR}/rz_inbox/upload_via_zm.bin")).unwrap(),
        std::fs::read(&upload_local_path).unwrap(),
        "uploaded file via remote rz must byte-match local file"
    );

    type_in_terminal(&mut rt, "echo after_zmodem_ul");
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "echo after_zmodem_ul output",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.term
                    .text_lines
                    .iter()
                    .any(|l| l.trim() == "after_zmodem_ul")
            })
        },
    );

    // ------------------------------------------------------------------
    // 3) Forward direction mutual exclusion: SFTP Running blocks ZMODEM on same tab.
    // ------------------------------------------------------------------
    let big_local = format!("{BASE_DIR}/sftp_big_sparse.bin");
    let bf = std::fs::File::create(&big_local).unwrap();
    bf.set_len(128 * 1024 * 1024).unwrap();
    drop(bf);

    let mut zm_started_during_sftp = true;
    let mut saw_sftp_running_sync = false;
    rt.update(|s, _| {
        if let Some(t) = s.active_tab_mut() {
            t.sftp.cwd = BASE_DIR.to_string();
        }
        s.sftp_upload_local(PathBuf::from(big_local.clone()));
        saw_sftp_running_sync = s
            .main
            .transfers
            .iter()
            .any(|t| t.name == "sftp_big_sparse.bin" && t.status == TransferStatus::Running);
        // Check in the same tick so the SFTP item is guaranteed to still be Running.
        zm_started_during_sftp =
            s.zmodem_send_file(PathBuf::from(upload_local_path.to_str().unwrap()));
    });
    assert!(
        saw_sftp_running_sync,
        "sftp_upload_local must push a Running TransferState immediately"
    );
    assert!(
        !zm_started_during_sftp,
        "zmodem_send_file must refuse to start while SFTP is Running"
    );
    assert!(
        rt.state
            .active_tab()
            .unwrap()
            .zmodem_notice
            .as_deref()
            .unwrap_or("")
            .contains("互斥"),
        "rejected ZM start must record mutual-exclusion notice"
    );

    // Cancel while possibly still running; either Cancelled (if still in-flight) or Done (already
    // finished on fast loopback) is acceptable, but it must not remain Running afterwards.
    let big_id = rt
        .state
        .main
        .transfers
        .iter()
        .find(|t| t.name == "sftp_big_sparse.bin")
        .unwrap()
        .id;
    rt.update(|s, _| s.cancel_transfer(big_id));
    wait_until(
        &mut rt,
        Duration::from_secs(15),
        "SFTP upload no longer Running",
        |s| !s.sftp_running_on_tab(s.main.active_tab.unwrap()),
    );
    let _ = std::fs::remove_file(&big_local);
    let _ = std::fs::remove_file(format!("{BASE_DIR}/sftp_big_sparse.bin"));

    // Final rendered state: terminal clean and interactive, both markers on screen.
    rt.update(|s, _| {
        if let Some(t) = s.active_tab_mut() {
            t.zmodem_notice = None;
        }
        s.terminal_focused = true;
    });
    type_in_terminal(&mut rt, "echo phase3_ready");
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "echo phase3_ready output",
        |s| {
            s.active_tab()
                .is_some_and(|t| t.term.text_lines.iter().any(|l| l.trim() == "phase3_ready"))
        },
    );
    for _ in 0..8 {
        frame_tick(&mut rt);
    }

    render_cpu_png(&mut rt, (1280, 800), out_dir().join("phase3_zmodem.png")).unwrap();
    std::fs::write(
        out_dir().join("phase3_zmodem.txt"),
        element_tree_lines(&rt).join("\n"),
    )
    .unwrap();
    assert!(
        has_element(&rt, "terminal-grid"),
        "terminal grid present at end"
    );
    assert!(
        has_element(&rt, "status-zmodem"),
        "status bar ZMODEM item present at end"
    );
}
