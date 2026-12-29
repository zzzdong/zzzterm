#![allow(dead_code)]
//! Shared harness for headless UI and real-sshd e2e tests.
//!
//! Every test binary includes this module via `mod common;`. It centralizes:
//! - isolated config + known_hosts state (transport threads read `ZZZTERM_KNOWN_HOSTS`
//!   from the process environment, so a thread-local config override alone is not enough);
//! - `ZZZTERM_TEST_SSH_*` configuration shared by all real-sshd suites;
//! - runtime driving (keyboard, frames, polling with rich failure diagnostics);
//! - fixture helpers for SFTP/ZMODEM files.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{Duration, Instant};

use rune::{Key, KeyEvent, Mods};
use zzzterm::headless::{element_tree_lines, render_cpu_png};
use zzzterm::model::{
    AppState, AuthMethod, ConnectionStatus, FolderEntry, HostEntry, HostStatus, SettingsState,
};
use zzzterm::ui;

/// Directory for rendered PNGs and element-tree snapshots.
pub fn out_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/ui-verification");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Isolates config/workspace state for a test and prevents ambient `known_hosts`
/// entries from rejecting the ephemeral test sshd key on transport threads.
pub fn isolate_config(name: &str) -> PathBuf {
    static KNOWN_HOSTS_ONCE: Once = Once::new();
    KNOWN_HOSTS_ONCE.call_once(|| {
        if std::env::var_os("ZZZTERM_KNOWN_HOSTS").is_none() {
            let path = out_dir().join(format!("known_hosts-{}", std::process::id()));
            let _ = std::fs::remove_file(&path);
            // SAFETY: called once at test start before any transport threads exist.
            unsafe { std::env::set_var("ZZZTERM_KNOWN_HOSTS", path) };
        }
    });

    let dir = out_dir().join(format!("test-config-{name}"));
    reset_dir(&dir);
    SettingsState::set_config_dir_override(Some(dir.clone()));
    dir
}

/// Resolves the real `sshd` used by e2e tests from `ZZZTERM_TEST_SSH_*`.
#[derive(Clone, Debug)]
pub struct SshdEnv {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub key: PathBuf,
    pub encrypted_key: PathBuf,
    pub key_passphrase: String,
    pub remote_binaries: bool,
}

impl SshdEnv {
    pub fn load() -> Self {
        let host = std::env::var("ZZZTERM_TEST_SSH_HOST").unwrap_or_else(|_| "127.0.0.1".into());
        let port: u16 = std::env::var("ZZZTERM_TEST_SSH_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(12222);
        let user = std::env::var("ZZZTERM_TEST_SSH_USER")
            .unwrap_or_else(|_| std::env::var("USER").unwrap_or_else(|_| "root".into()));
        let password =
            std::env::var("ZZZTERM_TEST_SSH_PASSWORD").unwrap_or_else(|_| "zzzterm-test-pw".into());
        let key = std::env::var("ZZZTERM_TEST_SSH_KEY")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/tmp/zzzterm-sshd/client_key"));
        let encrypted_key = std::env::var("ZZZTERM_TEST_SSH_ENCRYPTED_KEY")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/tmp/zzzterm-sshd/encrypted_key"));
        let key_passphrase =
            std::env::var("ZZZTERM_TEST_KEY_PASSPHRASE").unwrap_or_else(|_| "keypass123".into());
        let remote_binaries = std::env::var("ZZZTERM_TEST_SSH_DOCKER").as_deref() == Ok("1")
            || std::env::var_os("ZZZTERM_TEST_REMOTE_BINARIES").is_some();
        Self {
            host,
            port,
            user,
            password,
            key,
            encrypted_key,
            key_passphrase,
            remote_binaries,
        }
    }

    /// Panics with an actionable message when the test sshd is not running.
    pub fn require_reachable(&self) {
        assert!(
            self.key.exists(),
            "test SSH key {} missing; run via scripts/with-test-sshd.sh",
            self.key.display()
        );
        assert!(
            std::net::TcpStream::connect((self.host.as_str(), self.port)).is_ok(),
            "test sshd not reachable at {}:{}; run via scripts/with-test-sshd.sh",
            self.host,
            self.port
        );
    }

    /// Applies this environment to a host entry (without connecting yet).
    pub fn configure_host_entry(&self, s: &mut AppState, host_id: u64) {
        let h = s.main.hosts.iter_mut().find(|h| h.id == host_id).unwrap();
        h.host = self.host.clone();
        h.port = self.port;
        h.username = self.user.clone();
        h.auth = AuthMethod::PrivateKey;
        h.key_path = self.key.to_string_lossy().into_owned();
        h.key_passphrase.clear();
        h.password.clear();
        h.accept_unknown_host = true;
    }

    /// Applies this environment to a host entry and initiates the connection.
    pub fn connect_host(&self, rt: &mut rune::Runtime<AppState>, host_id: u64) {
        rt.update(|s, _| {
            self.configure_host_entry(s, host_id);
            s.connect_host(host_id);
            s.terminal_focused = true;
        });
        rt.frame(1.0 / 60.0);
    }

    /// Builds a headless runtime with an isolated config directory and test host fixtures.
    pub fn runtime(&self, config_name: &str) -> rune::Runtime<AppState> {
        isolate_config(config_name);
        headless_with_fixtures()
    }

    /// Resolves a remote binary across distros (Debian `sz`/`rz`, Arch `lrzsz-sz`/`lrzsz-rz`)
    /// without requiring the container's binaries to exist on the host.
    pub fn remote_binary(&self, env_key: &str, candidates: &[&str]) -> String {
        if let Ok(path) = std::env::var(env_key)
            && !path.is_empty()
        {
            return path;
        }
        if self.remote_binaries {
            return candidates[0].to_string();
        }
        candidates
            .iter()
            .find(|p| Path::new(p).exists())
            .copied()
            .unwrap_or(candidates[0])
            .to_string()
    }
}

/// Removes `path` if present and recreates it as an empty directory.
pub fn reset_dir(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref().to_path_buf();
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// Per-process fixture root under a directory that `with-test-sshd.sh` bind-mounts
/// into the sshd container, so parallel test binaries never collide.
pub fn fixture_root(suite: &str) -> PathBuf {
    reset_dir(format!("/tmp/zzzterm-{suite}-e2e/{}", std::process::id()))
}

/// Writes a deterministic `0x5a` pattern of `bytes` bytes.
pub fn write_pattern_file(path: impl AsRef<Path>, bytes: usize) {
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

/// Writes a deterministic binary payload containing ZDLE (0x18) / control bytes to stress escaping.
pub fn write_prng_file(path: impl AsRef<Path>, len: usize) {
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

/// Creates a sparse file of `len` bytes (for transfer cancellation tests).
pub fn sparse_file(path: impl AsRef<Path>, len: u64) {
    let f = std::fs::File::create(path).unwrap();
    f.set_len(len).unwrap();
}

// ---------------------------------------------------------------------------
// Test workspace fixtures (production startup begins with an empty workspace)
// ---------------------------------------------------------------------------

fn fixture_host(
    id: u64,
    name: &str,
    host: &str,
    port: u16,
    username: &str,
    auth: AuthMethod,
) -> HostEntry {
    HostEntry {
        id,
        name: name.into(),
        host: host.into(),
        port,
        username: username.into(),
        auth,
        password: String::new(),
        key_path: String::new(),
        key_passphrase: String::new(),
        favorite: false,
        recent: false,
        status: HostStatus::Disconnected,
        open_tab: None,
        folder_id: None,
        jump: None,
        keepalive: true,
        accept_unknown_host: true,
        strict_host_key: false,
        startup_command: String::new(),
        last_used: 0,
        proxy: None,
        port_forwards: Vec::new(),
        persist_secrets: true,
    }
}

pub fn seed_fixtures(rt: &mut rune::Runtime<AppState>) {
    rt.update(|s, _| {
        s.main.hosts = vec![
            fixture_host(
                1,
                "prod-web-01",
                "10.0.12.21",
                22,
                "deploy",
                AuthMethod::PrivateKey,
            ),
            fixture_host(2, "gpu-box", "192.168.1.80", 22, "user", AuthMethod::Agent),
            fixture_host(
                3,
                "local-sshd (test)",
                "127.0.0.1",
                12222,
                "user",
                AuthMethod::PrivateKey,
            ),
            fixture_host(
                4,
                "staging-db",
                "172.16.4.9",
                22,
                "root",
                AuthMethod::Password,
            ),
        ];
        s.main.hosts[0].favorite = true;
        s.main.hosts[1].favorite = true;
        s.main.hosts[2].recent = true;
        s.main.hosts[3].recent = true;
        s.main.folders = vec![
            FolderEntry {
                id: 1000,
                name: "生产环境".into(),
                parent_id: None,
                expanded: true,
            },
            FolderEntry {
                id: 1001,
                name: "开发环境".into(),
                parent_id: None,
                expanded: true,
            },
        ];
        s.next_host_id = 100;
        s.main.next_folder_id = 1002;
    });
    rt.frame(1.0 / 60.0);
}

pub fn headless_with_fixtures() -> rune::Runtime<AppState> {
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);
    seed_fixtures(&mut rt);
    rt
}

// ---------------------------------------------------------------------------
// Runtime driving
// ---------------------------------------------------------------------------

pub fn press_event(rt: &mut rune::Runtime<AppState>, ev: KeyEvent) {
    rt.key(ev);
    rt.frame(1.0 / 60.0);
}

pub fn press_mod(rt: &mut rune::Runtime<AppState>, key: Key, mods: Mods) {
    press_event(rt, KeyEvent { key, mods });
}

pub fn press(rt: &mut rune::Runtime<AppState>, key: Key) {
    press_mod(rt, key, Mods::default());
}

pub fn ctrl_cmd(c: char) -> KeyEvent {
    KeyEvent {
        key: Key::Command(c),
        mods: Mods {
            cmd: true,
            ctrl: cfg!(not(target_os = "macos")),
            ..Mods::default()
        },
    }
}

pub fn type_text(rt: &mut rune::Runtime<AppState>, text: &str) {
    for ch in text.chars() {
        press(rt, Key::Text(ch.to_string()));
    }
}

#[allow(unused_imports)]
pub use type_text as type_str;

pub fn type_line(rt: &mut rune::Runtime<AppState>, text: &str) {
    type_text(rt, text);
    press(rt, Key::Enter);
}

/// Clicks the terminal surface and types `text` (without pressing Enter).
pub fn type_in_terminal(rt: &mut rune::Runtime<AppState>, text: &str) {
    rt.click("terminal-surface");
    rt.frame(1.0 / 60.0);
    type_text(rt, text);
}

/// Clicks the terminal surface and types `text` followed by Enter.
pub fn type_line_in_terminal(rt: &mut rune::Runtime<AppState>, text: &str) {
    type_in_terminal(rt, text);
    press(rt, Key::Enter);
}

/// Sends raw bytes directly to the active tab's PTY (bypasses keyboard translation).
pub fn send_shell_cmd(rt: &mut rune::Runtime<AppState>, cmd: &str) {
    rt.update(|s, _| {
        s.active_tab()
            .unwrap()
            .term
            .send_input(format!("{cmd}\n").into_bytes());
    });
}

/// Advances one polling tick (~30ms) so async transport/PTY work can progress.
pub fn frame_tick(rt: &mut rune::Runtime<AppState>) {
    rt.frame(0.03);
    std::thread::sleep(Duration::from_millis(12));
}

pub fn pump_frames(rt: &mut rune::Runtime<AppState>, n: usize) {
    for _ in 0..n {
        frame_tick(rt);
    }
}

pub fn pump_for(rt: &mut rune::Runtime<AppState>, dur: Duration) {
    let start = Instant::now();
    while start.elapsed() < dur {
        frame_tick(rt);
    }
}

pub fn screen_text(rt: &rune::Runtime<AppState>) -> String {
    rt.state
        .active_tab()
        .map(|t| t.term.text_lines.join("\n"))
        .unwrap_or_default()
}

pub fn has_element(rt: &rune::Runtime<AppState>, key: &str) -> bool {
    rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
}

pub fn rect_of<S: 'static>(rt: &rune::Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("element with key {key} not found"))
        .rect
}

/// Saves a CPU-rendered PNG and the element-tree snapshot under `target/ui-verification/`.
pub fn snap<S: 'static>(rt: &mut rune::Runtime<S>, name: &str) {
    let dir = out_dir();
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    render_cpu_png(rt, (1280, 800), dir.join(format!("{name}.png"))).unwrap();
    let lines = element_tree_lines(rt);
    std::fs::write(dir.join(format!("{name}.txt")), lines.join("\n")).unwrap();
}

/// Renders a PNG and element-tree snapshot at a custom viewport size.
pub fn snap_size<S: 'static>(rt: &mut rune::Runtime<S>, name: &str, size: (u32, u32)) {
    let dir = out_dir();
    render_cpu_png(rt, size, dir.join(format!("{name}.png"))).unwrap();
    let lines = element_tree_lines(rt);
    std::fs::write(dir.join(format!("{name}.txt")), lines.join("\n")).unwrap();
}

fn diagnostics(rt: &rune::Runtime<AppState>) -> String {
    let tabs: Vec<_> = rt
        .state
        .main
        .tabs
        .iter()
        .map(|t| {
            (
                t.id,
                &t.title,
                &t.conn,
                &t.sftp.cwd,
                &t.sftp.error,
                &t.zmodem,
                &t.zmodem_notice,
            )
        })
        .collect();
    let transfers: Vec<_> = rt
        .state
        .main
        .transfers
        .iter()
        .map(|t| (&t.id, &t.name, &t.status, t.progress))
        .collect();
    format!(
        "tabs={tabs:?}\ntransfers={transfers:?}\ntoasts={:?}\nscreen:\n{}",
        rt.state.toasts,
        screen_text(rt)
    )
}

/// Polls the runtime until `cond` holds or `timeout` expires, printing state on failure.
pub fn wait_until(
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
    panic!("timeout waiting for {label}\n{}", diagnostics(rt));
}

/// Waits until the active tab is connected and shows an interactive shell prompt.
pub fn wait_connected(rt: &mut rune::Runtime<AppState>, timeout: Duration) {
    wait_until(rt, timeout, "SSH connected + shell prompt", |s| {
        s.active_tab().is_some_and(|t| {
            t.conn == ConnectionStatus::Connected
                && t.term.text_lines.iter().any(|l| {
                    let t = l.trim_end();
                    t.ends_with('$') || t.ends_with('#') || t.ends_with('%')
                })
        })
    });
}

/// Probes the PTY with a newline and waits for a fresh prompt line, guaranteeing
/// the remote interactive shell is reading commands.
pub fn wait_shell_ready(rt: &mut rune::Runtime<AppState>, tab_id: u64, timeout: Duration) {
    let prompt_count = |s: &AppState| {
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
    };
    wait_until(rt, timeout, "tab Connected for prompt probe", |s| {
        s.main
            .tabs
            .iter()
            .any(|t| t.id == tab_id && t.conn == ConnectionStatus::Connected)
    });
    std::thread::sleep(Duration::from_millis(150));
    let before = prompt_count(&rt.state);
    rt.update(|s, _| {
        if let Some(t) = s.main.tabs.iter().find(|t| t.id == tab_id) {
            t.term.send_input(b"\r".to_vec());
        }
    });
    wait_until(rt, timeout, "fresh shell prompt after probe", |s| {
        prompt_count(s) > before
    });
}

pub fn right_click_at(rt: &mut rune::Runtime<AppState>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
}

pub fn right_click_key(rt: &mut rune::Runtime<AppState>, key: &str) {
    let rect = rect_of(rt, key);
    let x = rect[0] + 20.0_f32.min(rect[2] * 0.25);
    let y = rect[1] + rect[3] * 0.5;
    right_click_at(rt, x, y);
}

pub fn assert_ctx_menu_open(rt: &rune::Runtime<AppState>, expected_item_key: &str) {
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
