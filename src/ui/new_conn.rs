//! `NewConnectionWindow` (ui.md §2): ModalPanel 520 wide (overriding preset max_w 560/640).

use anomaly_rune_ui::{
    ARMED_SECS, Button, ButtonTone, ConfirmButton, ModalPanel, ModalSheet, ModalWidth, Paint,
    ScrimBounds, Segmented, StatusPill, Tone, field_error,
};
use rune::{El, TextEdit, Tx, col, el, row, text};
use rune_kit::{Checkbox, TextInput};
use rune_theme_opencode::icons;

use crate::model::{AppState, AuthMethod, NewConnectionForm, TestStatus};
use crate::theme::{self, Palette};

fn field(label: &str, key: &str, input: El, err: Option<&str>, p: Paint, _pal: Palette) -> El {
    col()
        .key(key.to_string())
        .w_full()
        .gap(4.0)
        .child(
            text(label.to_string())
                .key("label")
                .font(p.label())
                .color(p.muted())
                .a11y_hidden(),
        )
        .child(input)
        .child(field_error(p, format!("{key}-error"), err))
}

fn section_block(title: &str, key: &str, content: El, pal: Palette, p: Paint) -> El {
    col()
        .key(key.to_string())
        .w_full()
        .gap(8.0)
        .child(
            text(title.to_string())
                .key("section-title")
                .font(p.strong())
                .color(pal.accent),
        )
        .child(
            col()
                .key(format!("{key}-card"))
                .w_full()
                .padding(12.0)
                .radius(8.0)
                .fill(pal.bg_dark)
                .border(1.0, pal.border.alpha(0.6))
                .child(content),
        )
}

fn text_input(
    edit: &TextEdit,
    label: &str,
    placeholder: &str,
    access: fn(&mut AppState) -> &mut TextEdit,
) -> TextInput {
    TextInput::new(edit)
        .placeholder(placeholder.to_string())
        .label(label.to_string())
        .width(None)
        .on_edit(access)
}

fn body(s: &AppState, p: Paint, pal: Palette) -> El {
    let f = s.new_conn.as_ref().expect("new connection form open");

    let name = text_input(
        &f.name,
        "连接名称",
        "可选，默认同用户名@主机",
        |s| &mut s.new_conn.as_mut().unwrap().name,
    )
    .build(p.k)
    .key("field-name");

    let host = text_input(&f.host, "主机", "example.com 或 192.168.1.1", |s| {
        &mut s.new_conn.as_mut().unwrap().host
    })
    .invalid(f.errors.host.is_some())
    .build(p.k)
    .key("field-host");
    let port = text_input(&f.port, "端口", "22", |s| {
        &mut s.new_conn.as_mut().unwrap().port
    })
    .invalid(f.errors.port.is_some())
    .build(p.k)
    .key("field-port");
    let username = text_input(&f.username, "用户名", "root / deploy", |s| {
        &mut s.new_conn.as_mut().unwrap().username
    })
    .invalid(f.errors.username.is_some())
    .build(p.k)
    .key("field-username");

    let info_body = col()
        .key("conn-info-fields")
        .w_full()
        .gap(10.0)
        .child(field("连接名称", "field-wrap-name", name, None, p, pal))
        .child(
            row()
                .key("host-port-row")
                .w_full()
                .gap(10.0)
                .child(col().key("host-cell").w(0.0).grow(1.0).child(field(
                    "主机",
                    "field-wrap-host",
                    host,
                    f.errors.host.as_deref(),
                    p,
                    pal,
                )))
                .child(col().key("port-cell").w(90.0).shrink().child(field(
                    "端口",
                    "field-wrap-port",
                    port,
                    f.errors.port.as_deref(),
                    p,
                    pal,
                ))),
        )
        .child(field(
            "用户名",
            "field-wrap-username",
            username,
            f.errors.username.as_deref(),
            p,
            pal,
        ));

    let auth_labels = ["密码", "私钥", "SSH Agent"];
    let auth_idx = match f.auth {
        AuthMethod::Password => 0,
        AuthMethod::PrivateKey => 1,
        AuthMethod::Agent => 2,
    };
    let auth_tabs = Segmented::new("auth-tabs", &auth_labels, Some(auth_idx))
        .label("认证方式")
        .on_pick(|s: &mut AppState, index, tx: &mut Tx| {
            if let Some(f) = &mut s.new_conn {
                f.auth = match index {
                    0 => AuthMethod::Password,
                    1 => AuthMethod::PrivateKey,
                    _ => AuthMethod::Agent,
                };
            }
            tx.instant();
        })
        .build(p);

    let auth_panel = match f.auth {
        AuthMethod::Password => {
            let pw = text_input(
                &f.password,
                "密码",
                "留空则在终端交互输入密码",
                |s| &mut s.new_conn.as_mut().unwrap().password,
            )
            .secure()
            .invalid(f.errors.password.is_some())
            .build(p.k)
            .key("field-password");
            col()
                .key("auth-password-panel")
                .w_full()
                .gap(6.0)
                .child(field(
                    "密码",
                    "pw-wrap",
                    pw,
                    f.errors.password.as_deref(),
                    p,
                    pal,
                ))
                .child(
                    Checkbox::new(f.save_to_keychain)
                        .label("保存密码到本机凭据库（加密）")
                        .on_toggle(|s: &mut AppState| {
                            if let Some(f) = &mut s.new_conn {
                                f.save_to_keychain = !f.save_to_keychain;
                            }
                        })
                        .build(p.k)
                        .key("checkbox-save-keychain"),
                )
        }
        AuthMethod::PrivateKey => {
            let path = text_input(&f.key_path, "私钥路径", "~/.ssh/id_ed25519", |s| {
                &mut s.new_conn.as_mut().unwrap().key_path
            })
            .invalid(f.errors.key_path.is_some())
            .build(p.k)
            .key("field-key-path");
            let pass = text_input(
                &f.key_passphrase,
                "私钥口令（可选）",
                "留空则无口令或连接时交互输入",
                |s| &mut s.new_conn.as_mut().unwrap().key_passphrase,
            )
            .secure()
            .build(p.k)
            .key("field-key-passphrase");
            col()
                .key("auth-key-panel")
                .w_full()
                .gap(8.0)
                .child(
                    row()
                        .key("key-row")
                        .w_full()
                        .gap(8.0)
                        .items_end()
                        .child(col().key("key-path-cell").w(0.0).grow(1.0).child(field(
                            "私钥路径",
                            "key-wrap",
                            path,
                            f.errors.key_path.as_deref(),
                            p,
                            pal,
                        )))
                        .child(
                            Button::new("浏览")
                                .key("key-browse")
                                .on_press(|s: &mut AppState, tx: &mut Tx| {
                                    // Native file dialog is not enabled at this rev; fill a
                                    // conventional default path when the field is still empty.
                                    if let Some(f) = &mut s.new_conn
                                        && f.key_path.text.trim().is_empty()
                                    {
                                        let home = crate::store::home_dir().unwrap_or_default();
                                        f.key_path = TextEdit::new(format!(
                                            "{}/.ssh/id_ed25519",
                                            home.display()
                                        ));
                                    }
                                    tx.instant();
                                })
                                .build(p),
                        ),
                )
                .child(field("口令（可选）", "key-pass-wrap", pass, None, p, pal))
        }
        AuthMethod::Agent => el()
            .key("auth-agent-panel")
            .w_full()
            .padding(12.0)
            .radius(6.0)
            .fill(pal.bg_panel)
            .child(
                text("使用 ssh-agent 中的密钥")
                    .key("agent-hint")
                    .font(p.description())
                    .color(p.muted()),
            ),
    };

    let auth_body = col()
        .key("auth-fields")
        .w_full()
        .gap(10.0)
        .child(auth_tabs)
        .child(auth_panel);

    let toggle_label = if f.advanced_open {
        "▾ 高级选项"
    } else {
        "▸ 高级选项"
    };
    let adv_toggle = row()
        .key("advanced-toggle")
        .role("button")
        .label("高级选项")
        .w_full()
        .h(26.0)
        .center_y()
        .focusable(true)
        .keyboard_focus_only()
        .on_press(|s: &mut AppState, tx: &mut Tx| {
            if let Some(f) = &mut s.new_conn {
                f.advanced_open = !f.advanced_open;
            }
            tx.instant();
        })
        .child(text(toggle_label).font(p.row_title()).color(pal.text));

    let mut adv_col = col()
        .key("advanced-section")
        .w_full()
        .gap(8.0)
        .child(adv_toggle);
    if f.advanced_open {
        let jump = text_input(
            &f.jump_spec,
            "跳板机 (ProxyJump)",
            "[user@]host[:port]，留空直连",
            |s| &mut s.new_conn.as_mut().unwrap().jump_spec,
        )
        .invalid(f.errors.jump.is_some())
        .build(p.k)
        .key("field-jump");
        let jump_pw = text_input(
            &f.jump_password,
            "跳板机密码",
            "留空则在终端交互输入跳板机密码",
            |s| &mut s.new_conn.as_mut().unwrap().jump_password,
        )
        .secure()
        .build(p.k)
        .key("field-jump-password");
        let jump_key = text_input(
            &f.jump_key_path,
            "跳板机私钥路径（可选）",
            "~/.ssh/id_ed25519；填写后跳板机改用私钥认证",
            |s| &mut s.new_conn.as_mut().unwrap().jump_key_path,
        )
        .build(p.k)
        .key("field-jump-key");
        let jump_key_pw = text_input(
            &f.jump_key_passphrase,
            "跳板机私钥口令（可选）",
            "留空则在连接时交互输入",
            |s| &mut s.new_conn.as_mut().unwrap().jump_key_passphrase,
        )
        .secure()
        .build(p.k)
        .key("field-jump-key-passphrase");
        let proxy = text_input(
            &f.proxy,
            "代理",
            "socks5://[user:pass@]host:port 或 http://[user:pass@]host:port",
            |s| &mut s.new_conn.as_mut().unwrap().proxy,
        )
        .build(p.k)
        .key("field-proxy");
        let forward = text_input(
            &f.port_forward,
            "端口转发",
            "8080:host:80；L:8080:host:80；R:2200:127.0.0.1:22；D:1080",
            |s| &mut s.new_conn.as_mut().unwrap().port_forward,
        )
        .build(p.k)
        .key("field-port-forward");
        let startup = text_input(
            &f.startup_command,
            "启动命令",
            "连接后自动执行的命令",
            |s| &mut s.new_conn.as_mut().unwrap().startup_command,
        )
        .build(p.k)
        .key("field-startup-command");

        adv_col = adv_col.child(
            col()
                .key("advanced-panel")
                .w_full()
                .gap(8.0)
                .child(field(
                    "跳板机 (ProxyJump)",
                    "field-wrap-jump",
                    jump,
                    f.errors.jump.as_deref(),
                    p,
                    pal,
                ))
                .child(field(
                    "跳板机密码",
                    "field-wrap-jump-password",
                    jump_pw,
                    None,
                    p,
                    pal,
                ))
                .child(field(
                    "跳板机私钥路径",
                    "field-wrap-jump-key",
                    jump_key,
                    None,
                    p,
                    pal,
                ))
                .child(field(
                    "跳板机私钥口令",
                    "field-wrap-jump-key-passphrase",
                    jump_key_pw,
                    None,
                    p,
                    pal,
                ))
                .child(proxy)
                .child(forward)
                .child(
                    Checkbox::new(f.keepalive)
                        .label("保持连接 (Keepalive 30s)")
                        .on_toggle(|s: &mut AppState| {
                            if let Some(f) = &mut s.new_conn {
                                f.keepalive = !f.keepalive;
                            }
                        })
                        .build(p.k)
                        .key("checkbox-keepalive"),
                )
                .child(
                    Checkbox::new(f.accept_unknown_host)
                        .label("首次连接自动接受主机密钥（不询问）")
                        .on_toggle(|s: &mut AppState| {
                            if let Some(f) = &mut s.new_conn {
                                f.accept_unknown_host = !f.accept_unknown_host;
                            }
                        })
                        .build(p.k)
                        .key("checkbox-accept-host-key"),
                )
                .child(
                    Checkbox::new(f.strict_host_key)
                        .label("严格校验主机密钥（拒绝未知主机）")
                        .on_toggle(|s: &mut AppState| {
                            if let Some(f) = &mut s.new_conn {
                                f.strict_host_key = !f.strict_host_key;
                            }
                        })
                        .build(p.k)
                        .key("checkbox-strict-host-key"),
                )
                .child(startup),
        );
    }

    col()
        .key("new-conn-body")
        .w_full()
        .gap(14.0)
        .child(section_block(
            "连接信息",
            "sec-conn-info",
            info_body,
            pal,
            p,
        ))
        .child(section_block("认证方式", "sec-auth", auth_body, pal, p))
        .child(adv_col)
}

fn test_status_el(f: &NewConnectionForm, p: Paint) -> El {
    match &f.test_status {
        TestStatus::Idle => el().key("test-status-idle").w(4.0),
        TestStatus::Testing => row()
            .key("test-status-testing")
            .gap(6.0)
            .center_y()
            .child(p.pulsing_dot(Tone::Accent))
            .child(text("测试中…").font(p.meta()).color(p.muted())),
        TestStatus::Ok => StatusPill::new("连接成功")
            .tone(Tone::Success)
            .dot(true)
            .build(p),
        TestStatus::Failed(msg) => text(format!("失败: {msg}"))
            .key("test-status-failed")
            .font(p.meta())
            .color(p.tone(Tone::Danger)),
    }
}

pub fn mount(s: &AppState, p: Paint, pal: Palette, layer: &mut Vec<El>) {
    let Some(f) = &s.new_conn else { return };

    let lead = row()
        .key("new-conn-footer-lead")
        .gap(10.0)
        .center_y()
        .child(
            Button::new("测试连接")
                .key("test-connection")
                .on_press(|s: &mut AppState, tx: &mut Tx| {
                    s.test_new_connection();
                    tx.instant();
                })
                .build(p),
        )
        .child(test_status_el(f, p));

    let cancel: El = if f.is_dirty() {
        ConfirmButton::new(
            "new-conn-cancel",
            "取消",
            f.confirm_close,
            |s: &mut AppState| &mut s.new_conn.as_mut().expect("form open").confirm_close,
        )
        .confirm_label("确认丢弃并关闭")
        .on_confirm(|s: &mut AppState, tx: &mut Tx| {
            s.new_conn = None;
            tx.instant();
        })
        .build(p)
    } else {
        Button::new("取消")
            .key("new-conn-cancel")
            .on_press(|s: &mut AppState, tx: &mut Tx| {
                s.new_conn = None;
                tx.instant();
            })
            .build(p)
    };

    let save_only = Button::new("仅保存")
        .key("save-only")
        .on_press(|s: &mut AppState, tx: &mut Tx| {
            s.save_new_connection(false);
            tx.instant();
        })
        .build(p);

    let save_and_connect = Button::new("保存并连接")
        .tone(ButtonTone::Primary)
        .key("save-and-connect")
        .on_press(|s: &mut AppState, tx: &mut Tx| {
            s.save_new_connection(true);
            tx.instant();
        })
        .build(p);

    let editing = f.editing.is_some();
    let panel = ModalPanel::new(
        "new-connection-panel",
        if editing {
            "✎ 编辑连接"
        } else {
            "＋ 新建连接"
        },
        ModalWidth::Medium,
    )
    .icon(&icons::TERMINAL, Tone::Accent)
    .body(body(s, p, pal))
    .footer_lead(lead)
    .button(cancel)
    .button(save_only)
    .button(save_and_connect)
    .close_button(|s: &mut AppState| {
        let now = s.now;
        if let Some(f) = &mut s.new_conn {
            if f.is_dirty() {
                f.confirm_close = anomaly_rune_ui::ConfirmState::Armed {
                    until: now + ARMED_SECS,
                };
            } else {
                s.new_conn = None;
            }
        }
    })
    .build(p)
    .max_w(520.0);

    ModalSheet::new("new-connection-sheet", panel)
        .bounds(ScrimBounds::Window)
        .click_outside(false)
        .on_close_tx(|s: &mut AppState, _tx: &mut Tx| {
            let now = s.now;
            if let Some(f) = &mut s.new_conn {
                if f.is_dirty() {
                    f.confirm_close = anomaly_rune_ui::ConfirmState::Armed {
                        until: now + ARMED_SECS,
                    };
                } else {
                    s.new_conn = None;
                }
            }
        })
        .mount(p, layer);

    let _ = theme::MONO_STACK;
}
