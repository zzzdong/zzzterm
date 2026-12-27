//! Phase 3 end-to-end ZMODEM verification against real OpenSSH PTY + lrzsz
//! (auto-detects `lrzsz-sz`/`lrzsz-rz` or `sz`/`rz`):
//! - Non-blocking `ZRQINIT` sniff on shell output -> `zmodem2` Receiver downloads file.
//! - Non-blocking `ZRINIT` sniff -> UI Offering card -> user types local path & clicks 发送.
//! - Separate ZMODEM progress UI (`zmodem-panel`, `zmodem-progress-bar`) + status bar label.
//! - UI-level mutual exclusion in both directions between SFTP and ZMODEM on the same tab.
//! - Shell channel stays alive: keyboard input after sessions executes normally.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use zzzterm::model::{ConnectionStatus, TransferStatus, ZmodemState};

use common::{
    SshdEnv, fixture_root, frame_tick, has_element, pump_frames, send_shell_cmd, snap, snap_size,
    type_line_in_terminal, type_text, wait_until, write_prng_file,
};

#[test]
fn phase3_real_lrzsz_zrqinit_zrinit_and_mutual_exclusion() {
    let env = SshdEnv::load();
    env.require_reachable();
    let sz_bin = env.remote_binary("ZZZTERM_TEST_SZ_BIN", &["/usr/bin/sz", "/usr/bin/lrzsz-sz"]);
    let rz_bin = env.remote_binary("ZZZTERM_TEST_RZ_BIN", &["/usr/bin/rz", "/usr/bin/lrzsz-rz"]);
    if !env.remote_binaries
        && (!PathBuf::from(&sz_bin).exists() || !PathBuf::from(&rz_bin).exists())
    {
        panic!(
            "lrzsz sz/rz not found (tried sz/lrzsz-sz and rz/lrzsz-rz); set ZZZTERM_TEST_SZ_BIN / ZZZTERM_TEST_RZ_BIN or install lrzsz"
        );
    }

    let base = fixture_root("zm");
    let remote_dir = common::reset_dir(base.join("remote"));
    let rz_inbox = common::reset_dir(base.join("rz_inbox"));
    let remote_src = remote_dir.join("zm_sample.bin");
    // 6 MB so progress UI can be observed mid-transfer over loopback.
    write_prng_file(&remote_src, 6 * 1024 * 1024);

    let upload_local_path = base.join("upload_via_zm.bin");
    write_prng_file(&upload_local_path, 3 * 1024 * 1024);

    let local_dl_dir = common::reset_dir(common::out_dir().join("zm-downloads"));

    let mut rt = env.runtime("zm-e2e");
    rt.update(|s, _| {
        env.configure_host_entry(s, 3);
        s.main.sftp.download_dir = local_dl_dir.to_string_lossy().into_owned();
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
        &format!(
            "stty -icanon -echo -opost -ixon -icrnl; {sz_bin} {}; stty sane",
            remote_src.display()
        ),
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
                s.sftp_upload_local(PathBuf::from(&upload_local_path));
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
            snap_size(&mut rt, "phase3_zmodem_transfer", (1280, 800));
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
    type_line_in_terminal(&mut rt, "echo after_zmodem_dl");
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
    let uploaded_remote = rz_inbox.join("upload_via_zm.bin");
    // In Docker the sshd runs as root while host tests run as an unprivileged user;
    // `rz` may create the received file with 0600, so make it readable from the remote side.
    send_shell_cmd(
        &mut rt,
        &format!(
            "cd {} && stty -icanon -echo -opost -ixon -icrnl; {rz_bin} -y; stty sane; chmod 644 {}",
            rz_inbox.display(),
            uploaded_remote.display()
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
    pump_frames(&mut rt, 4);
    assert!(
        has_element(&rt, "zmodem-upload-path"),
        "ZM upload path input present in Offering"
    );
    assert!(
        has_element(&rt, "zmodem-panel"),
        "independent ZMODEM card shown during Offering"
    );

    // Now type local path through the real ZMODEM card TextInput and click 发送文件.
    rt.click("zmodem-upload-path");
    rt.frame(1.0 / 60.0);
    type_text(&mut rt, upload_local_path.to_str().unwrap());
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
            }) && uploaded_remote.exists()
        },
    );
    // Wait until chmod completed and the full payload is readable by the host user.
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "uploaded bytes fully flushed and readable on remote",
        |_s| {
            std::fs::File::open(&uploaded_remote).is_ok()
                && std::fs::metadata(&uploaded_remote).is_ok_and(|m| m.len() == 3 * 1024 * 1024)
        },
    );
    assert_eq!(
        std::fs::read(&uploaded_remote).unwrap(),
        std::fs::read(&upload_local_path).unwrap(),
        "uploaded file via remote rz must byte-match local file"
    );

    type_line_in_terminal(&mut rt, "echo after_zmodem_ul");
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
    let big_local = base.join("sftp_big_sparse.bin");
    common::sparse_file(&big_local, 128 * 1024 * 1024);

    let mut zm_started_during_sftp = true;
    let mut saw_sftp_running_sync = false;
    rt.update(|s, _| {
        if let Some(t) = s.active_tab_mut() {
            t.sftp.cwd = base.to_string_lossy().into_owned();
        }
        s.sftp_upload_local(PathBuf::from(&big_local));
        saw_sftp_running_sync = s
            .main
            .transfers
            .iter()
            .any(|t| t.name == "sftp_big_sparse.bin" && t.status == TransferStatus::Running);
        // Check in the same tick so the SFTP item is guaranteed to still be Running.
        zm_started_during_sftp = s.zmodem_send_file(PathBuf::from(&upload_local_path));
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
    let _ = std::fs::remove_file(base.join("sftp_big_sparse.bin"));
    let _ = std::fs::remove_file(&upload_local_path);

    // Final rendered state: terminal clean and interactive, both markers on screen.
    rt.update(|s, _| {
        if let Some(t) = s.active_tab_mut() {
            t.zmodem_notice = None;
        }
        s.terminal_focused = true;
    });
    type_line_in_terminal(&mut rt, "echo phase3_ready");
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "echo phase3_ready output",
        |s| {
            s.active_tab()
                .is_some_and(|t| t.term.text_lines.iter().any(|l| l.trim() == "phase3_ready"))
        },
    );
    pump_frames(&mut rt, 8);

    snap(&mut rt, "phase3_zmodem");
    assert!(
        has_element(&rt, "terminal-grid"),
        "terminal grid present at end"
    );
    assert!(
        has_element(&rt, "status-zmodem"),
        "status bar ZMODEM item present at end"
    );
}
