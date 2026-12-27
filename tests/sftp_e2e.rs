//! Phase 2 / ui.md §5 step 5 end-to-end SFTP verification against the local OpenSSH server:
//! independent `sftp` subsystem channel on the same russh session, real `russh-sftp` listing,
//! navigation, upload, download, per-item cancellation, and non-blocking terminal shell.

mod common;

use std::time::Duration;

use zzzterm::model::{ConnectionStatus, TransferStatus, sftp_breadcrumbs};

use common::{
    SshdEnv, fixture_root, press, pump_frames, snap, sparse_file, type_text, wait_until,
    write_pattern_file,
};

#[test]
fn phase2_real_sftp_browse_upload_download_cancel() {
    let env = SshdEnv::load();
    env.require_reachable();

    // Prepare remote and local test fixtures (container bind-mounts the suite root).
    let base = fixture_root("sftp");
    let remote_root = base.join("remote_root");
    std::fs::create_dir_all(remote_root.join("docs")).unwrap();
    std::fs::write(remote_root.join("docs/guide.txt"), b"sftp guide body").unwrap();
    std::fs::write(remote_root.join("alpha.txt"), b"alpha-content-123").unwrap();
    let upload_local = base.join("upload_me.txt");
    write_pattern_file(&upload_local, 256 * 1024);
    let local_dl_dir = common::reset_dir(common::out_dir().join("sftp-downloads"));

    let mut rt = env.runtime("sftp-e2e");
    rt.update(|s, _| {
        env.configure_host_entry(s, 3);
        s.main.sftp.download_dir = local_dl_dir.to_string_lossy().into_owned();
        s.connect_host(3);
        s.main.sftp.open = true;
    });

    wait_until(
        &mut rt,
        Duration::from_secs(15),
        "SSH connected + SFTP home listing",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.conn == ConnectionStatus::Connected
                    && t.sftp.ready
                    && !t.sftp.loading
                    && !t.sftp.files.is_empty()
            })
        },
    );

    let remote_root = remote_root.to_string_lossy().into_owned();
    // Navigate directly to fixture remote_root, then click into `docs/` via its file row.
    rt.update(|s, _| s.sftp_go_to(remote_root.clone()));
    wait_until(&mut rt, Duration::from_secs(5), "cwd == remote_root", |s| {
        s.active_tab()
            .is_some_and(|t| t.sftp.cwd == remote_root && !t.sftp.loading)
    });
    let docs_idx = file_index(&rt, "docs");
    rt.click(&format!("file-item-{docs_idx}"));
    rt.frame(1.0 / 60.0);
    let docs_cwd = format!("{remote_root}/docs");
    wait_until(
        &mut rt,
        Duration::from_secs(5),
        "entered docs/ by clicking row",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.sftp.cwd == docs_cwd && t.sftp.files.iter().any(|f| f.name == "guide.txt")
            })
        },
    );

    // Go back via `..` up row.
    rt.click("sftp-file-up");
    rt.frame(1.0 / 60.0);
    wait_until(
        &mut rt,
        Duration::from_secs(5),
        "returned to remote_root via ..",
        |s| {
            s.active_tab()
                .is_some_and(|t| t.sftp.cwd == remote_root && !t.sftp.loading)
        },
    );

    // Breadcrumb click to `/tmp` then back via method, checking crumb keys exist.
    let crumbs = sftp_breadcrumbs(&remote_root);
    let tmp_crumb_idx = crumbs.iter().position(|(l, _)| l == "tmp").unwrap();
    rt.click(&format!("sftp-crumb-{tmp_crumb_idx}"));
    rt.frame(1.0 / 60.0);
    wait_until(&mut rt, Duration::from_secs(5), "breadcrumb to /tmp", |s| {
        s.active_tab()
            .is_some_and(|t| t.sftp.cwd == "/tmp" && !t.sftp.loading)
    });
    rt.update(|s, _| s.sftp_go_to(remote_root.clone()));
    wait_until(
        &mut rt,
        Duration::from_secs(5),
        "back to remote_root",
        |s| {
            s.active_tab()
                .is_some_and(|t| t.sftp.cwd == remote_root && !t.sftp.loading)
        },
    );

    // Upload via real UI input + toolbar 上传 button.
    let upload_local = upload_local.to_string_lossy().into_owned();
    rt.click("sftp-upload-path");
    rt.frame(1.0 / 60.0);
    type_text(&mut rt, &upload_local);
    rt.click("sftp-upload");
    wait_until(
        &mut rt,
        Duration::from_secs(20),
        "upload transfer status Done",
        |s| {
            s.main.transfers.iter().any(|t| {
                t.is_upload && t.name == "upload_me.txt" && t.status == TransferStatus::Done
            })
        },
    );
    assert_eq!(
        std::fs::read(format!("{remote_root}/upload_me.txt")).unwrap(),
        std::fs::read(&upload_local).unwrap(),
        "uploaded remote file must byte-match local file"
    );
    // Refresh via toolbar button and verify uploaded file is listed remotely.
    rt.click("sftp-refresh");
    wait_until(
        &mut rt,
        Duration::from_secs(5),
        "uploaded file visible after 刷新",
        |s| {
            s.active_tab().is_some_and(|t| {
                !t.sftp.loading && t.sftp.files.iter().any(|f| f.name == "upload_me.txt")
            })
        },
    );

    // Select `alpha.txt` by clicking its row, then toolbar 下载 button.
    let alpha_idx = file_index(&rt, "alpha.txt");
    rt.click(&format!("file-item-{alpha_idx}"));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.active_tab().unwrap().sftp.selected,
        vec![alpha_idx]
    );
    rt.update(|s, _| s.main.sftp.download_dir = local_dl_dir.to_string_lossy().into_owned());
    rt.click("sftp-download");
    wait_until(
        &mut rt,
        Duration::from_secs(15),
        "download transfer status Done",
        |s| {
            s.main
                .transfers
                .iter()
                .any(|t| !t.is_upload && t.name == "alpha.txt" && t.status == TransferStatus::Done)
        },
    );
    assert_eq!(
        std::fs::read(local_dl_dir.join("alpha.txt")).unwrap(),
        b"alpha-content-123"
    );

    // Per-item cancellation: start a large sparse-file upload and click its × button while
    // it is still Running. Retry with a larger file if loopback finishes before the click.
    let big_path = base.join("big_upload.bin");
    let items_before = rt.state.main.transfers.len();
    let mut big_size = 512 * 1024 * 1024u64;
    let big_id = loop {
        sparse_file(&big_path, big_size);
        rt.update(|s, _| s.sftp_upload_local(big_path.clone()));
        assert_eq!(rt.state.main.transfers.len(), items_before + 1);
        let id = rt.state.main.transfers.last().unwrap().id;
        rt.frame(1.0 / 60.0);
        if rt
            .state
            .main
            .transfers
            .iter()
            .any(|t| t.id == id && t.status == TransferStatus::Running)
            && rt.find(&format!("transfer-cancel-{id}")).is_some()
        {
            break id;
        }
        rt.update(|s, _| s.cancel_transfer(id));
        big_size *= 4;
        assert!(
            big_size <= 32 * 1024 * 1024 * 1024,
            "could not catch an in-flight SFTP upload to test cancellation"
        );
    };

    // Cancel big upload through its UI × button right away, before it can finish.
    rt.click(&format!("transfer-cancel-{big_id}"));
    rt.frame(1.0 / 60.0);

    // While cancellation is in flight, verify terminal shell still responds (independent read loops).
    rt.click("terminal-surface");
    rt.frame(1.0 / 60.0);
    type_text(&mut rt, "echo during_sftp");
    press(&mut rt, rune::Key::Enter);

    wait_until(
        &mut rt,
        Duration::from_secs(15),
        "big upload Cancelled via single-item cancel button",
        |s| {
            s.main
                .transfers
                .iter()
                .any(|t| t.id == big_id && t.status == TransferStatus::Cancelled)
        },
    );
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "terminal shell responded during SFTP transfer",
        |s| {
            s.active_tab()
                .is_some_and(|t| t.term.text_lines.iter().any(|l| l.trim() == "during_sftp"))
        },
    );

    // Clean up big local fixture so tests do not leave large sparse files behind.
    let _ = std::fs::remove_file(&big_path);

    rt.update(|s, _| {
        s.main.sftp.upload_edit.text.clear();
        s.terminal_focused = true;
    });
    pump_frames(&mut rt, 6);

    snap(&mut rt, "phase2_sftp_panel");

    for key in [
        "sftp-panel",
        "sftp-breadcrumb",
        "sftp-toolbar",
        "transfer-queue",
        "terminal-grid",
    ] {
        assert!(common::has_element(&rt, key), "missing element {key}");
    }
    assert!(
        rt.state
            .main
            .transfers
            .iter()
            .any(|t| t.status == TransferStatus::Done),
        "completed transfer remains in queue after single-item cancel"
    );
    assert!(
        rt.state.main.transfers.len() >= 3,
        "queue must not be cleared by cancelling one item: {:?}",
        rt.state.main.transfers.len()
    );
    assert!(
        !std::path::Path::new(&format!("{remote_root}/big_upload.bin")).exists(),
        "cancelled partial remote upload should be removed"
    );
}

fn file_index(rt: &rune::Runtime<zzzterm::model::AppState>, name: &str) -> usize {
    rt.state
        .active_tab()
        .unwrap()
        .sftp
        .files
        .iter()
        .position(|f| f.name == name)
        .unwrap_or_else(|| panic!("entry {name} not found in SFTP listing"))
}
