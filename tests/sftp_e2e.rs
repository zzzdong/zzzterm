//! Phase 2 / ui.md §5 step 5 end-to-end SFTP verification against the local OpenSSH server:
//! independent `sftp` subsystem channel on the same russh session, real `russh-sftp` listing,
//! navigation, upload, download, per-item cancellation, and non-blocking terminal shell.

use std::time::{Duration, Instant};

use rune::{Key, KeyEvent, Mods};
use zzzterm::headless::{element_tree_lines, render_cpu_png};
use zzzterm::model::{AppState, ConnectionStatus, SettingsState, TransferStatus, sftp_breadcrumbs};
use zzzterm::ui;

const BASE_DIR: &str = "/tmp/zzzterm-sftp-e2e";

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
    std::thread::sleep(Duration::from_millis(15));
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
    let screen = rt
        .state
        .active_tab()
        .map(|t| t.term.text_lines.join("\n"))
        .unwrap_or_default();
    panic!(
        "timeout waiting for {label}\ncwd={:?} error={:?} transfers={:?}\nscreen:\n{screen}",
        rt.state.active_tab().map(|t| &t.sftp.cwd),
        rt.state.active_tab().and_then(|t| t.sftp.error.clone()),
        rt.state
            .main
            .transfers
            .iter()
            .map(|t| (&t.name, &t.status, t.progress))
            .collect::<Vec<_>>()
    );
}

fn file_index(rt: &rune::Runtime<AppState>, name: &str) -> usize {
    rt.state
        .active_tab()
        .unwrap()
        .sftp
        .files
        .iter()
        .position(|f| f.name == name)
        .unwrap_or_else(|| panic!("entry {name} not found in SFTP listing"))
}

fn write_pattern_file(path: &std::path::Path, bytes: usize) {
    use std::io::Write;
    let mut f = std::fs::File::create(path).unwrap();
    let block = vec![0x5au8; 1024 * 1024];
    let mut written = 0;
    while written < bytes {
        let n = (bytes - written).min(block.len());
        f.write_all(&block[..n]).unwrap();
        written += n;
    }
    f.flush().unwrap();
}

#[test]
fn phase2_real_sftp_browse_upload_download_cancel() {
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

    // Prepare remote and local test fixtures (remote runs on this host).
    let _ = std::fs::remove_dir_all(BASE_DIR);
    let remote_root = format!("{BASE_DIR}/remote_root");
    std::fs::create_dir_all(format!("{remote_root}/docs")).unwrap();
    std::fs::write(format!("{remote_root}/docs/guide.txt"), b"sftp guide body").unwrap();
    std::fs::write(format!("{remote_root}/alpha.txt"), b"alpha-content-123").unwrap();
    write_pattern_file(
        std::path::Path::new(&format!("{BASE_DIR}/upload_me.txt")),
        256 * 1024,
    );
    let local_dl_dir = out_dir().join("sftp-downloads");
    let _ = std::fs::remove_dir_all(&local_dl_dir);
    std::fs::create_dir_all(&local_dl_dir).unwrap();

    let cfg_dir = out_dir().join("test-config-sftp-e2e");
    let _ = std::fs::remove_dir_all(&cfg_dir);
    SettingsState::set_config_dir_override(Some(cfg_dir));
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);

    rt.update(|s, _| {
        let h = s.main.hosts.iter_mut().find(|h| h.id == 3).unwrap();
        h.host = host;
        h.port = port;
        h.username = user;
        h.key_path = key;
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
    let upload_local = format!("{BASE_DIR}/upload_me.txt");
    rt.click("sftp-upload-path");
    rt.frame(1.0 / 60.0);
    type_str(&mut rt, &upload_local);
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
    let uploaded_bytes = std::fs::read(format!("{remote_root}/upload_me.txt")).unwrap();
    assert_eq!(
        uploaded_bytes,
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
    let dl_dir_str = local_dl_dir.to_string_lossy().to_string();
    rt.update(|s, _| s.main.sftp.download_dir = dl_dir_str);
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

    // Per-item cancellation: start a 128MB sparse-file upload; verify previous items are kept
    // and only this one transitions to Cancelled via its own × button.
    let big_path = format!("{BASE_DIR}/big_upload.bin");
    let big_file = std::fs::File::create(&big_path).unwrap();
    big_file.set_len(128 * 1024 * 1024).unwrap();
    drop(big_file);
    let items_before = rt.state.main.transfers.len();
    rt.update(|s, _| s.sftp_upload_local(std::path::PathBuf::from(big_path.clone())));
    assert_eq!(rt.state.main.transfers.len(), items_before + 1);
    let big_id = rt
        .state
        .main
        .transfers
        .iter()
        .find(|t| t.name == "big_upload.bin")
        .unwrap()
        .id;

    // While big upload is active, verify terminal shell still responds (independent read loops).
    rt.click("terminal-surface");
    rt.frame(1.0 / 60.0);
    for ch in "echo during_sftp".chars() {
        press(&mut rt, Key::Text(ch.to_string()));
    }
    press(&mut rt, Key::Enter);

    // Cancel big upload through its UI × button as soon as it exists in element tree.
    for _ in 0..20 {
        frame_tick(&mut rt);
        if rt.find(&format!("transfer-cancel-{big_id}")).is_some() {
            break;
        }
    }
    rt.click(&format!("transfer-cancel-{big_id}"));
    rt.frame(1.0 / 60.0);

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

    // Clean up big local fixture so tests do not leave 256MB behind.
    let _ = std::fs::remove_file(&big_path);

    rt.update(|s, _| {
        s.main.sftp.upload_edit.text.clear();
        s.terminal_focused = true;
    });
    for _ in 0..6 {
        frame_tick(&mut rt);
    }

    let dir = out_dir();
    render_cpu_png(&mut rt, (1280, 800), dir.join("phase2_sftp_panel.png")).unwrap();
    let tree = element_tree_lines(&rt);
    std::fs::write(dir.join("phase2_sftp_panel.txt"), tree.join("\n")).unwrap();

    for key in [
        "sftp-panel",
        "sftp-breadcrumb",
        "sftp-toolbar",
        "transfer-queue",
        "terminal-grid",
    ] {
        assert!(
            rt.elements().iter().any(|e| e.key.as_deref() == Some(key)),
            "missing element {key}"
        );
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
