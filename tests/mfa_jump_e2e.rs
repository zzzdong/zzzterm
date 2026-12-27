//! End-to-end tests for MFA / 2FA interactive authentication and ProxyJump bastion support,
//! backed by in-memory `russh::server` instances on loopback (no external SSH host needed).
//!
//! Scenarios:
//! 1. Password partial_success -> KI 0-prompt banner round -> OTP prompt (no echo) -> wrong OTP
//!    retry inside the same KI session -> correct OTP -> Connected.
//! 2. JumpServer-style keyboard-interactive-only login: password rejected with remaining KI ->
//!    KI round 1 Password (wrong -> session failure -> outer loop restarts KI) -> correct password ->
//!    KI round 2 MFA code (echo=true, wrong -> inner retry) -> Connected -> asset menu in VT.
//! 3. ProxyJump bastion with interactive password login -> `direct-tcpip` tunnel -> target password
//!    partial_success -> target OTP second factor -> Connected -> shell input/output round-trip
//!    through the tunnel into `El::grid`.
//! 4. Unit-level `parse_jump_spec` + NewConnectionWindow advanced fields (`field-jump`).

use std::borrow::Cow;
use std::net::TcpListener as StdTcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rune::{Key, KeyEvent, Mods};
use russh::server::{Auth, ChannelOpenHandle, Config, Handler, Msg, Response, Server, Session};
use russh::{Channel, ChannelId, ChannelMsg, MethodKind, MethodSet};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use zzzterm::headless::{element_tree_lines, render_cpu_png};
use zzzterm::model::{
    AppState, AuthMethod, ConnectionStatus, HostStatus, JumpHostConfig, SettingsState,
    parse_jump_spec,
};
use zzzterm::ui;

const OTP_CODE: &str = "654321";
const ACCT_PW: &str = "acct-pw";

fn out_dir() -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/ui-verification");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn ms(kinds: &[MethodKind]) -> MethodSet {
    MethodSet::from(kinds)
}

fn partial_single(
    name: &'static str,
    instructions: &'static str,
    prompt: &'static str,
    echo: bool,
) -> Auth {
    Auth::Partial {
        name: Cow::Borrowed(name),
        instructions: Cow::Borrowed(instructions),
        prompts: Cow::Owned(vec![(Cow::Borrowed(prompt), echo)]),
    }
}

#[derive(Clone)]
enum Backend {
    PasswordThenOtp {
        password: &'static str,
        otp: &'static str,
    },
    JumpServerKi {
        ki_calls: Arc<Mutex<u32>>,
    },
    Bastion {
        password: &'static str,
        direct_tcpip_targets: Arc<Mutex<Vec<(String, u32)>>>,
    },
    TargetShell {
        password: &'static str,
        otp: &'static str,
        banner: &'static str,
        shell_input_log: Arc<Mutex<Vec<u8>>>,
    },
}

struct TestHandler {
    backend: Backend,
    ki_stage: u32,
    shell_buf: Vec<u8>,
}

impl Server for Backend {
    type Handler = TestHandler;
    fn new_client(&mut self, _peer_addr: Option<std::net::SocketAddr>) -> Self::Handler {
        TestHandler {
            backend: self.clone(),
            ki_stage: 0,
            shell_buf: Vec::new(),
        }
    }
}

#[allow(refining_impl_trait)]
impl Handler for TestHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, _user: &str, password: &str) -> Result<Auth, Self::Error> {
        match &self.backend {
            Backend::PasswordThenOtp {
                password: expected, ..
            }
            | Backend::TargetShell {
                password: expected, ..
            } => {
                if password == *expected {
                    Ok(Auth::Reject {
                        proceed_with_methods: Some(ms(&[MethodKind::KeyboardInteractive])),
                        partial_success: true,
                    })
                } else {
                    Ok(Auth::Reject {
                        proceed_with_methods: Some(ms(&[
                            MethodKind::Password,
                            MethodKind::KeyboardInteractive,
                        ])),
                        partial_success: false,
                    })
                }
            }
            Backend::Bastion {
                password: expected, ..
            } => {
                if password == *expected {
                    Ok(Auth::Accept)
                } else {
                    Ok(Auth::Reject {
                        proceed_with_methods: Some(ms(&[MethodKind::Password])),
                        partial_success: false,
                    })
                }
            }
            Backend::JumpServerKi { .. } => Ok(Auth::Reject {
                proceed_with_methods: Some(ms(&[MethodKind::KeyboardInteractive])),
                partial_success: false,
            }),
        }
    }

    fn auth_keyboard_interactive<'a>(
        &'a mut self,
        _user: &str,
        _submethods: &str,
        response: Option<Response<'a>>,
    ) -> impl Future<Output = Result<Auth, Self::Error>> + Send + 'a {
        let answers: Vec<String> = response
            .map(|r| {
                r.map(|b| String::from_utf8_lossy(&b).into_owned())
                    .collect()
            })
            .unwrap_or_default();
        async move {
            match &self.backend {
                Backend::PasswordThenOtp { otp, .. } | Backend::TargetShell { otp, .. } => {
                    if self.ki_stage == 0 {
                        self.ki_stage = 1;
                        // Banner round with zero prompts (must not block waiting for keyboard input).
                        return Ok(Auth::Partial {
                            name: Cow::Borrowed("Two-Factor Authentication"),
                            instructions: Cow::Borrowed(
                                "Enter the 6-digit code from your authenticator app.",
                            ),
                            prompts: Cow::Borrowed(&[]),
                        });
                    }
                    if self.ki_stage == 1 {
                        // This call is the client's response to the 0-prompt banner round.
                        self.ki_stage = 2;
                        return Ok(partial_single("", "", "Verification code: ", false));
                    }
                    if answers.first().is_some_and(|a| a == otp) {
                        self.ki_stage = 0;
                        Ok(Auth::Accept)
                    } else {
                        self.ki_stage = 2;
                        Ok(partial_single(
                            "",
                            "Invalid verification code, please try again.",
                            "Verification code: ",
                            false,
                        ))
                    }
                }
                Backend::JumpServerKi { ki_calls } => {
                    if self.ki_stage == 0 {
                        self.ki_stage = 1;
                        return Ok(partial_single("", "", "Password: ", false));
                    }
                    if self.ki_stage == 1 {
                        if answers.first().is_some_and(|a| a.as_str() == "js-pw") {
                            self.ki_stage = 2;
                            Ok(partial_single("", "", "MFA code: ", true))
                        } else {
                            // End this KI sub-session; client outer loop should start KI again.
                            *ki_calls.lock().unwrap() += 1;
                            self.ki_stage = 0;
                            Ok(Auth::Reject {
                                proceed_with_methods: Some(ms(&[MethodKind::KeyboardInteractive])),
                                partial_success: false,
                            })
                        }
                    } else {
                        if answers.first().is_some_and(|a| a.as_str() == "112233") {
                            self.ki_stage = 0;
                            Ok(Auth::Accept)
                        } else {
                            Ok(partial_single("", "Wrong MFA code", "MFA code: ", true))
                        }
                    }
                }
                Backend::Bastion { .. } => Ok(Auth::reject()),
            }
        }
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    fn channel_open_direct_tcpip(
        &mut self,
        mut channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + '_ {
        let host = host_to_connect.to_string();
        let record = match &self.backend {
            Backend::Bastion {
                direct_tcpip_targets,
                ..
            } => Some(Arc::clone(direct_tcpip_targets)),
            _ => None,
        };
        async move {
            if let Some(rec) = record {
                rec.lock().unwrap().push((host.clone(), port_to_connect));
            }
            let Ok(tcp) =
                tokio::net::TcpStream::connect((host.as_str(), port_to_connect as u16)).await
            else {
                reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                return Ok(());
            };
            tcp.set_nodelay(true).ok();
            reply.accept().await;
            tokio::spawn(async move {
                let (mut tr, mut tw) = tcp.into_split();
                let mut buf = vec![0u8; 32 * 1024];
                loop {
                    tokio::select! {
                        msg = channel.wait() => match msg {
                            Some(ChannelMsg::Data { data }) => {
                                if tw.write_all(&data).await.is_err() {
                                    break;
                                }
                            }
                            Some(ChannelMsg::Eof) | None => {
                                let _ = tw.shutdown().await;
                                break;
                            }
                            _ => {}
                        },
                        r = tr.read(&mut buf) => match r {
                            Ok(0) | Err(_) => {
                                let _ = channel.eof().await;
                                break;
                            }
                            Ok(n) => {
                                if channel.data_bytes(buf[..n].to_vec()).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
                let _ = channel.close().await;
            });
            Ok(())
        }
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _cw: u32,
        _rh: u32,
        _pw: u32,
        _ph: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let _ = session.channel_success(channel);
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let banner = match &self.backend {
            Backend::TargetShell { banner, .. } => Some(*banner),
            Backend::JumpServerKi { .. } => {
                Some("JUMPSERVER-ASSET-MENU\r\n1) web-01  2) db-02\r\nOpt> ")
            }
            _ => None,
        };
        let _ = session.channel_success(channel);
        if let Some(b) = banner {
            let _ = session.data(channel, b.as_bytes().to_vec());
        }
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        _name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let _ = session.channel_failure(channel);
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        match &self.backend {
            Backend::TargetShell {
                shell_input_log, ..
            } => {
                shell_input_log.lock().unwrap().extend_from_slice(data);
                self.shell_buf.extend_from_slice(data);
                while let Some(pos) = self
                    .shell_buf
                    .iter()
                    .position(|b| *b == b'\r' || *b == b'\n')
                {
                    let line: Vec<u8> = self.shell_buf.drain(..=pos).collect();
                    let line_str = String::from_utf8_lossy(&line).trim().to_string();
                    let _ = session.data(
                        channel,
                        format!("\r\nTARGET-GOT:{line_str}\r\n").into_bytes(),
                    );
                }
            }
            Backend::JumpServerKi { .. } => {
                let text = String::from_utf8_lossy(data);
                if text.trim() == "1" || text.trim() == "2" {
                    let _ = session.data(
                        channel,
                        format!("\r\nConnecting to selected asset {text}\r\n").into_bytes(),
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }
}

struct TestServers {
    otp_port: u16,
    js_port: u16,
    bastion_port: u16,
    target_port: u16,
    ki_restarts: Arc<Mutex<u32>>,
    direct_tcpip_targets: Arc<Mutex<Vec<(String, u32)>>>,
    target_input_log: Arc<Mutex<Vec<u8>>>,
}

fn spawn_test_servers() -> TestServers {
    // Two tests in this binary share the same per-process host key path; serialize generation
    // so concurrent `ssh-keygen` calls cannot race on the same file.
    static HOST_KEY_LOCK: Mutex<()> = Mutex::new(());
    let _guard = HOST_KEY_LOCK.lock().unwrap();
    let key_dir =
        std::env::temp_dir().join(format!("zzzterm-mfa-jump-test-{}", std::process::id()));
    std::fs::create_dir_all(&key_dir).unwrap();
    let key_path = key_dir.join("host_ed25519_key");
    if !key_path.exists() {
        let status = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", ""])
            .arg("-f")
            .arg(&key_path)
            .status()
            .expect("run ssh-keygen for ephemeral test host key");
        assert!(status.success(), "ssh-keygen failed");
    }
    let host_key = russh::keys::load_secret_key(&key_path, None).expect("load host key");
    drop(_guard);

    let bind = || {
        let l = StdTcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        l
    };
    let l1 = bind();
    let l2 = bind();
    let l3 = bind();
    let l4 = bind();
    let ports = [
        l1.local_addr().unwrap().port(),
        l2.local_addr().unwrap().port(),
        l3.local_addr().unwrap().port(),
        l4.local_addr().unwrap().port(),
    ];

    let ki_restarts = Arc::new(Mutex::new(0u32));
    let direct_tcpip_targets = Arc::new(Mutex::new(Vec::<(String, u32)>::new()));
    let target_input_log = Arc::new(Mutex::new(Vec::<u8>::new()));

    let backends = [
        Backend::PasswordThenOtp {
            password: ACCT_PW,
            otp: OTP_CODE,
        },
        Backend::JumpServerKi {
            ki_calls: Arc::clone(&ki_restarts),
        },
        Backend::Bastion {
            password: "jump-pw",
            direct_tcpip_targets: Arc::clone(&direct_tcpip_targets),
        },
        Backend::TargetShell {
            password: ACCT_PW,
            otp: OTP_CODE,
            banner: "BASTION_TARGET_SHELL_READY\r\n",
            shell_input_log: Arc::clone(&target_input_log),
        },
    ];

    std::thread::Builder::new()
        .name("mfa-jump-test-servers".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let mut tasks = Vec::new();
                for (l, backend) in [
                    (l1, backends[0].clone()),
                    (l2, backends[1].clone()),
                    (l3, backends[2].clone()),
                    (l4, backends[3].clone()),
                ] {
                    let listener = tokio::net::TcpListener::from_std(l).unwrap();
                    let key = host_key.clone();
                    let mut cfg: Config = Default::default();
                    cfg.methods = if matches!(backend, Backend::JumpServerKi { .. }) {
                        ms(&[MethodKind::KeyboardInteractive])
                    } else {
                        MethodSet::server_supported()
                    };
                    cfg.keys = vec![key];
                    cfg.auth_rejection_time = Duration::from_millis(10);
                    cfg.auth_rejection_time_initial = Some(Duration::from_millis(10));
                    cfg.max_auth_attempts = 64;
                    cfg.nodelay = true;
                    let cfg = Arc::new(cfg);
                    let mut srv = backend;
                    let handle = tokio::spawn(async move {
                        let running = srv.run_on_socket(cfg, &listener);
                        if let Err(e) = running.await {
                            eprintln!("test ssh server error: {e}");
                        }
                    });
                    tasks.push(handle);
                }
                futures_join_all(tasks).await;
            });
        })
        .unwrap();

    TestServers {
        otp_port: ports[0],
        js_port: ports[1],
        bastion_port: ports[2],
        target_port: ports[3],
        ki_restarts,
        direct_tcpip_targets,
        target_input_log,
    }
}

async fn futures_join_all(tasks: Vec<tokio::task::JoinHandle<()>>) {
    for t in tasks {
        let _ = t.await;
    }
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

fn type_line(rt: &mut rune::Runtime<AppState>, text: &str) {
    rt.click("terminal-surface");
    rt.frame(1.0 / 60.0);
    type_str(rt, text);
    press(rt, Key::Enter);
}

#[test]
fn mfa_otp_and_jumpserver_interactive_auth() {
    let servers = spawn_test_servers();
    let cfg_dir = out_dir().join("test-config-mfa-e2e");
    let _ = std::fs::remove_dir_all(&cfg_dir);
    SettingsState::set_config_dir_override(Some(cfg_dir));

    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);

    // ---- Case 1: password partial_success -> 0-prompt KI banner -> OTP -> wrong OTP retry -> success ----
    rt.update(|s, _| {
        let h = s.main.hosts.iter_mut().find(|h| h.id == 4).unwrap();
        h.host = "127.0.0.1".into();
        h.port = servers.otp_port;
        h.username = "alice".into();
        h.auth = AuthMethod::Password;
        h.password.clear(); // prompt for account password interactively
        h.jump = None;
        s.connect_host(4);
        s.terminal_focused = true;
    });

    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "account password prompt",
        |s| {
            s.active_tab()
                .is_some_and(|_| screen_of(s).contains("alice@127.0.0.1's password:"))
        },
    );
    type_line(&mut rt, ACCT_PW);

    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "OTP prompt after password partial success",
        |s| {
            s.active_tab().is_some_and(|_| {
                let sc = screen_of(s);
                sc.contains("partial success") && sc.contains("Verification code:")
            })
        },
    );
    let sc = screen_text(&rt);
    assert!(
        !sc.contains(ACCT_PW),
        "account password must never echo:\n{sc}"
    );

    // Wrong OTP -> inner KI retry round with "Invalid verification code".
    type_line(&mut rt, "000000");
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "OTP retry prompt after wrong OTP",
        |s| {
            s.active_tab().is_some_and(|_| {
                let sc = screen_of(s);
                sc.contains("Invalid verification code")
                    && sc.matches("Verification code:").count() >= 2
            })
        },
    );
    assert!(
        !screen_text(&rt).contains("000000"),
        "OTP must not echo when prompt echo=false"
    );

    type_line(&mut rt, OTP_CODE);
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "Connected after OTP second factor",
        |s| {
            s.active_tab()
                .is_some_and(|t| t.conn == ConnectionStatus::Connected)
        },
    );
    assert!(
        !screen_text(&rt).contains(OTP_CODE),
        "OTP must never echo on screen"
    );
    let otp_screen = screen_text(&rt);
    assert!(
        otp_screen.contains("Two-Factor Authentication"),
        "banner instructions should render:\n{otp_screen}"
    );

    // ---- Case 2: JumpServer-style KI-only (password prompt + MFA prompt) ----
    let js_id = 950u64;
    rt.update(|s, _| {
        let mut h = s.main.hosts.iter().find(|h| h.id == 4).unwrap().clone();
        h.id = js_id;
        h.name = "jumpserver-bastion".into();
        h.port = servers.js_port;
        h.username = "josh".into();
        // Users often fill a password for JumpServer; JumpServer authenticates via KI instead.
        h.auth = AuthMethod::Password;
        h.password = "js-pw".into();
        h.status = HostStatus::Disconnected;
        h.open_tab = None;
        s.main.hosts.push(h);
        s.connect_host(js_id);
        s.terminal_focused = true;
    });

    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "JumpServer KI Password prompt",
        |s| {
            s.active_tab().is_some_and(|t| {
                let lines = t.term.text_lines.clone();
                lines.iter().any(|l| l.contains("Password:"))
            })
        },
    );

    // First KI password attempt: enter wrong password to test KI sub-session failure + outer loop retry.
    type_line(&mut rt, "wrong-js-pw");
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "JumpServer KI re-prompt after rejected KI",
        |s| {
            s.active_tab().is_some_and(|_| {
                let sc = screen_of(s);
                sc.contains("Permission denied (keyboard-interactive).")
                    && sc.matches("Password:").count() >= 2
            })
        },
    );
    assert_eq!(
        *servers.ki_restarts.lock().unwrap(),
        1,
        "server saw a failed KI round"
    );

    type_line(&mut rt, "js-pw");
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "JumpServer MFA code prompt",
        |s| {
            s.active_tab()
                .is_some_and(|_| screen_of(s).contains("MFA code:"))
        },
    );
    // MFA code prompt has echo=true here: test echo mode works too.
    type_line(&mut rt, "000000");
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "JumpServer MFA retry prompt",
        |s| {
            s.active_tab()
                .is_some_and(|_| screen_of(s).contains("Wrong MFA code"))
        },
    );
    type_line(&mut rt, "112233");

    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "JumpServer Connected and asset menu in VT",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.conn == ConnectionStatus::Connected
                    && screen_of(s).contains("JUMPSERVER-ASSET-MENU")
            })
        },
    );
    // Selecting asset 1 via keyboard after auth goes to shell channel (JumpServer menu navigation).
    rt.click("terminal-surface");
    type_str(&mut rt, "1");
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "JumpServer asset menu keyboard selection",
        |s| {
            s.active_tab()
                .is_some_and(|_| screen_of(s).contains("Connecting to selected asset 1"))
        },
    );

    let dir = out_dir();
    render_cpu_png(&mut rt, (1280, 800), dir.join("phase5_jumpserver_ki.png")).unwrap();
    std::fs::write(
        dir.join("phase5_jumpserver_ki.txt"),
        element_tree_lines(&rt).join("\n"),
    )
    .unwrap();
}

#[test]
fn proxyjump_interactive_bastion_password_then_target_password_and_otp() {
    let servers = spawn_test_servers();
    let cfg_dir = out_dir().join("test-config-jump-e2e");
    let _ = std::fs::remove_dir_all(&cfg_dir);
    SettingsState::set_config_dir_override(Some(cfg_dir));

    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);

    let jump_id = 960u64;
    rt.update(|s, _| {
        let mut h = s.main.hosts.iter().find(|h| h.id == 3).unwrap().clone();
        h.id = jump_id;
        h.name = "internal-prod-via-jump".into();
        h.host = "127.0.0.1".into();
        h.port = servers.target_port;
        h.username = "bob".into();
        h.auth = AuthMethod::Password;
        h.password.clear();
        h.jump = Some(JumpHostConfig {
            host: "127.0.0.1".into(),
            port: servers.bastion_port,
            username: "jumpuser".into(),
            password: String::new(), // interactive jump password
        });
        h.status = HostStatus::Disconnected;
        h.open_tab = None;
        s.main.hosts.push(h);
        s.connect_host(jump_id);
        s.terminal_focused = true;
    });

    // 1) Jump host interactive password prompt (and wrong password retry).
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "jump host password prompt",
        |s| {
            s.active_tab().is_some_and(|_| {
                let sc = screen_of(s);
                sc.contains("[跳板机 jumpuser@127.0.0.1:")
                    && sc.contains("jumpuser@127.0.0.1's password:")
            })
        },
    );
    type_line(&mut rt, "bad-jump-pw");
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "jump host wrong password retry",
        |s| {
            s.active_tab().is_some_and(|_| {
                let sc = screen_of(s);
                sc.contains("Permission denied, please try again.")
                    && sc.matches("jumpuser@127.0.0.1's password:").count() >= 2
            })
        },
    );
    assert!(
        !screen_text(&rt).contains("bad-jump-pw"),
        "jump password must not echo"
    );
    type_line(&mut rt, "jump-pw");

    // 2) Target password prompt over direct-tcpip tunnel.
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "target password prompt via jump",
        |s| {
            s.active_tab().is_some_and(|_| {
                let sc = screen_of(s);
                sc.contains("跳板机 jumpuser@127.0.0.1")
                    && sc.contains("经跳板机中转连接目标")
                    && sc.contains("bob@127.0.0.1's password:")
            })
        },
    );
    type_line(&mut rt, ACCT_PW);

    // 3) Target OTP second factor over jump tunnel.
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "target OTP prompt via jump",
        |s| {
            s.active_tab()
                .is_some_and(|_| screen_of(s).contains("Verification code:"))
        },
    );
    type_line(&mut rt, OTP_CODE);

    // 4) Connected + shell banner + keystroke round-trip through tunnel.
    wait_until(
        &mut rt,
        Duration::from_secs(10),
        "target shell ready via jump",
        |s| {
            s.active_tab().is_some_and(|t| {
                t.conn == ConnectionStatus::Connected
                    && screen_of(s).contains("BASTION_TARGET_SHELL_READY")
            })
        },
    );
    rt.click("terminal-surface");
    type_line(&mut rt, "via_jump");
    wait_until(
        &mut rt,
        Duration::from_secs(8),
        "shell input round-trip through jump tunnel",
        |s| {
            s.active_tab()
                .is_some_and(|_| screen_of(s).contains("TARGET-GOT:via_jump"))
        },
    );

    assert!(
        !screen_text(&rt).contains("jump-pw")
            && !screen_text(&rt).contains(ACCT_PW)
            && !screen_text(&rt).contains(OTP_CODE),
        "neither jump password, target password nor OTP may appear on screen:\n{}",
        screen_text(&rt)
    );
    assert_eq!(
        servers.direct_tcpip_targets.lock().unwrap().as_slice(),
        &[("127.0.0.1".to_string(), u32::from(servers.target_port))],
        "bastion must receive direct-tcpip request for the target host/port"
    );
    assert!(
        String::from_utf8_lossy(&servers.target_input_log.lock().unwrap()).contains("via_jump")
    );

    // Stay connected for several more frames to confirm the bastion session is kept alive.
    for _ in 0..10 {
        frame_tick(&mut rt);
    }
    assert_eq!(
        rt.state.active_tab().map(|t| t.conn.clone()),
        Some(ConnectionStatus::Connected)
    );

    let dir = out_dir();
    render_cpu_png(&mut rt, (1280, 800), dir.join("phase5_jump_mfa.png")).unwrap();
    let tree = element_tree_lines(&rt);
    std::fs::write(dir.join("phase5_jump_mfa.txt"), tree.join("\n")).unwrap();
    for key in ["terminal-grid", "status-connection", "status-zmodem"] {
        assert!(
            tree.iter().any(|l| l.contains(key)),
            "missing element {key} in tree"
        );
    }
}

fn screen_of(s: &AppState) -> String {
    s.active_tab()
        .map(|t| t.term.text_lines.join("\n"))
        .unwrap_or_default()
}

#[test]
fn jump_spec_parser_and_new_connection_form_fields() {
    let j = parse_jump_spec("jumpadmin@bastion.example.com:2222", "bob", "jpw").unwrap();
    assert_eq!(j.username, "jumpadmin");
    assert_eq!(j.host, "bastion.example.com");
    assert_eq!(j.port, 2222);
    assert_eq!(j.password, "jpw");

    // Omitting user and port falls back to target username and port 22.
    let j = parse_jump_spec("10.0.0.1", "bob", "").unwrap();
    assert_eq!((j.username.as_str(), j.port), ("bob", 22));

    // IPv6 bracketed with port and bare IPv6 without port.
    let j = parse_jump_spec("u@[::1]:2222", "bob", "").unwrap();
    assert_eq!(
        (j.username.as_str(), j.host.as_str(), j.port),
        ("u", "::1", 2222)
    );
    let j = parse_jump_spec("::1", "bob", "").unwrap();
    assert_eq!((j.host.as_str(), j.port), ("::1", 22));

    assert!(parse_jump_spec("", "bob", "").is_none());
    assert!(parse_jump_spec("user@host:notaport", "bob", "").is_none());
    assert!(parse_jump_spec("user@host:0", "bob", "").is_none());
    assert!(parse_jump_spec("user@", "bob", "").is_none());
    assert!(parse_jump_spec("@host:22", "", "").is_none());
}

#[test]
fn new_connection_window_renders_jump_fields_and_validates_spec() {
    let cfg_dir = out_dir().join("test-config-jump-ui");
    SettingsState::set_config_dir_override(Some(cfg_dir));
    let mut rt = ui::build_headless_runtime((1280.0, 800.0));
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        s.new_conn = Some(zzzterm::model::NewConnectionForm::new());
        if let Some(f) = s.new_conn.as_mut() {
            f.advanced_open = true;
            f.host.text = "internal.example".into();
            f.username.text = "dev".into();
            f.jump_spec.text = "bad-host:notaport".into();
            f.jump_password.text = "secret-jump-pw".into();
            assert!(!f.validate());
            assert!(f.errors.jump.is_some());
            f.jump_spec.text = "jump@bastion:2222".into();
            f.errors.jump = None;
            assert!(f.validate());
            let t = f.to_target(100, 30).unwrap();
            let j = t.jump.expect("jump target populated");
            assert_eq!(
                (j.host.as_str(), j.port, j.username.as_str()),
                ("bastion", 2222, "jump")
            );
        }
    });
    rt.frame(1.0 / 60.0);
    render_cpu_png(
        &mut rt,
        (1280, 800),
        out_dir().join("phase5_new_conn_jump_fields.png"),
    )
    .unwrap();
    let tree = element_tree_lines(&rt);
    for key in [
        "field-jump",
        "field-jump-password",
        "field-wrap-jump",
        "field-wrap-jump-password",
    ] {
        assert!(
            tree.iter().any(|l| l.contains(key)),
            "{key} missing in element tree lines"
        );
        assert!(
            rt.elements().iter().any(|e| e.key.as_deref() == Some(key)),
            "missing {key} in NewConnectionWindow advanced panel"
        );
    }
}
