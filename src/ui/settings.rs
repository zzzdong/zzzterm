//! `SettingsWindow` (ui.md §3): ModalPanel 760×540 (overriding preset max_w 640).

use anomaly_rune_ui::{
    Button, ButtonTone, ConfirmButton, ModalPanel, ModalSheet, ModalWidth, NavItem, Paint, Picker,
    PickerOption, PickerStyle, ScrimBounds, Segmented, SettingsRow, SettingsSection, StatusPill,
    Toast, Tone,
};
use rune::{El, ScrollSpec, TextStyle, Tx, col, el, row, text};
use rune_theme_opencode::icons;

use crate::model::{AppState, ColorScheme, Section};
use crate::theme::{self, Palette, ThemeMode};
use rune_kit::TextInput;

fn kbd(keys: &[&str], p: Paint, pal: Palette) -> El {
    let mut r = row().gap(3.0).center_y();
    for k in keys {
        r = r.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(pal.bg_dark)
                .border(1.0, pal.border)
                .child(text(*k).font(p.tabular(p.meta())).color(pal.text)),
        );
    }
    r
}

fn scale_picker(s: &AppState, p: Paint, popups: &mut Vec<El>) -> El {
    let options = [
        PickerOption::new("1", "100%"),
        PickerOption::new("1.1", "110%"),
        PickerOption::new("1.25", "125%"),
        PickerOption::new("1.5", "150%"),
    ];
    let selected = match s.settings.ui_scale {
        v if (v - 1.1).abs() < 1e-4 => "1.1",
        v if (v - 1.25).abs() < 1e-4 => "1.25",
        v if (v - 1.5).abs() < 1e-4 => "1.5",
        _ => "1",
    };
    Picker::new(
        "settings-scale-picker",
        &options,
        Some(selected),
        &s.settings.scale_picker,
        |s: &mut AppState| &mut s.settings.scale_picker,
    )
    .style(PickerStyle::Field)
    .label("界面缩放")
    .width(120.0)
    .on_choose(|s: &mut AppState, id, tx: &mut Tx| {
        s.settings.ui_scale = match id {
            "1.1" => 1.1,
            "1.25" => 1.25,
            "1.5" => 1.5,
            _ => 1.0,
        };
        s.sync_appearance();
        tx.instant();
    })
    .build(p, popups)
}

fn sidebar_width_picker(s: &AppState, p: Paint, popups: &mut Vec<El>) -> El {
    let options = [
        PickerOption::new("200", "200 px"),
        PickerOption::new("220", "220 px"),
        PickerOption::new("240", "240 px"),
        PickerOption::new("260", "260 px"),
    ];
    let selected = match s.settings.sidebar_width {
        200 => "200",
        240 => "240",
        260 => "260",
        _ => "220",
    };
    Picker::new(
        "settings-sidebar-width-picker",
        &options,
        Some(selected),
        &s.settings.sidebar_width_picker,
        |s: &mut AppState| &mut s.settings.sidebar_width_picker,
    )
    .style(PickerStyle::Field)
    .label("侧栏宽度")
    .width(120.0)
    .on_choose(|s: &mut AppState, id, tx: &mut Tx| {
        if let Ok(w) = id.parse::<u32>() {
            s.settings.sidebar_width = w;
        }
        tx.instant();
    })
    .build(p, popups)
}

fn content(s: &AppState, p: Paint, pal: Palette, popups: &mut Vec<El>) -> El {
    let sec = s.settings.active_section;
    let subtitle = match sec {
        Section::General => "会话恢复、窗口关闭行为与应用更新",
        Section::Appearance => "自定义主题、密度、缩放与布局，所有外观更改立即生效",
        Section::Terminal => "等宽字体、光标样式与滚动缓冲配置",
        Section::Ssh => "密钥、known_hosts 策略、Keepalive 与 Agent 转发",
        Section::Transfer => "SFTP 并发、ZMODEM 开关与默认下载行为",
        Section::Shortcuts => "全局与标签页快捷键（只读）",
        Section::About => "版本、构建信息与组件来源",
    };
    let body = col()
        .key("settings-content-body")
        .w(0.0)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .pl(16.0)
        .pr(4.0)
        .gap(10.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .w_full()
                .gap(2.0)
                .child(
                    text(sec.title())
                        .key("settings-content-title")
                        .role("heading")
                        .font(p.strong())
                        .color(p.text()),
                )
                .child(
                    text(subtitle)
                        .key("settings-content-subtitle")
                        .font(p.meta())
                        .color(p.muted()),
                ),
        );

    let section = match sec {
        Section::Appearance => {
            let theme_labels = ["浅色", "深色", "跟随系统"];
            let theme_seg = Segmented::new(
                "settings-theme-seg",
                &theme_labels,
                Some(s.settings.theme.index()),
            )
            .label("主题")
            .on_pick(|s: &mut AppState, idx, tx: &mut Tx| {
                s.settings.theme = ThemeMode::from_index(idx);
                s.sync_appearance();
                tx.instant();
            })
            .build(p);

            let density_labels = theme::density_labels();
            let density_seg = Segmented::new(
                "settings-density-seg",
                &density_labels,
                Some(theme::density_index(s.settings.density)),
            )
            .label("密度")
            .on_pick(|s: &mut AppState, idx, tx: &mut Tx| {
                s.settings.density = theme::density_from_index(idx);
                s.sync_appearance();
                tx.instant();
            })
            .build(p);

            let theme_card = SettingsSection::new("settings-theme-card", "主题与密度")
                .row(
                    SettingsRow::new("row-theme", "主题")
                        .control(theme_seg)
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-density", "密度")
                        .control(density_seg)
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-scale", "界面缩放")
                        .control(scale_picker(s, p, popups))
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-statusbar", "显示状态栏")
                        .switch(s.settings.show_status_bar, |s: &mut AppState, on| {
                            s.settings.show_status_bar = on;
                        })
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-frosted", "毛玻璃侧栏")
                        .switch(s.settings.frosted_sidebar, |s: &mut AppState, on| {
                            s.settings.frosted_sidebar = on;
                        })
                        .build(p),
                )
                .build(p);

            let layout_card = SettingsSection::new("settings-layout-card", "布局")
                .row(
                    SettingsRow::new("row-sidebar-width", "侧栏宽度")
                        .control(sidebar_width_picker(s, p, popups))
                        .build(p),
                )
                .build(p);

            return body.child(theme_card).child(layout_card);
        }
        Section::General => SettingsSection::new("settings-general-card", "启动与会话")
            .row(
                SettingsRow::new("row-restore-session", "启动时恢复上次会话")
                    .description("重启后恢复上次打开的标签页与分屏布局")
                    .switch(s.settings.restore_session, |s: &mut AppState, on| {
                        s.settings.restore_session = on;
                    })
                    .build(p),
            )
            .row(
                SettingsRow::new("row-sort-recent", "侧栏按最近连接排序")
                    .description("启用后主机按最近连接时间倒序排列")
                    .switch(s.settings.sort_by_recent, |s: &mut AppState, on| {
                        s.settings.sort_by_recent = on;
                    })
                    .build(p),
            )
            .row(
                SettingsRow::new("row-export-secrets", "导出包含敏感信息")
                    .description("默认脱敏（不导出密码与私钥口令）")
                    .switch(s.settings.export_include_secrets, |s: &mut AppState, on| {
                        s.settings.export_include_secrets = on;
                    })
                    .build(p),
            )
            .row(
                SettingsRow::new("row-export-workspace", "导出工作区 JSON")
                    .description("写入配置目录 workspace-export.json")
                    .control(
                        Button::new("导出")
                            .size(anomaly_rune_ui::ButtonSize::Small)
                            .tone(ButtonTone::GhostMuted)
                            .key("settings-export-workspace")
                            .on_press(|s: &mut AppState, tx: &mut Tx| {
                                match s.export_workspace_file() {
                                    Ok(path) => s.toasts.push(
                                        Toast::success("工作区已导出").description(format!(
                                            "{}（{}）",
                                            path.display(),
                                            if s.settings.export_include_secrets {
                                                "包含敏感信息"
                                            } else {
                                                "已脱敏"
                                            }
                                        )),
                                        tx,
                                    ),
                                    Err(e) => s
                                        .toasts
                                        .push(Toast::danger("导出工作区失败").description(e), tx),
                                };
                                tx.instant();
                            })
                            .build(p),
                    )
                    .build(p),
            )
            .row(
                SettingsRow::new("row-check-updates", "自动检查更新")
                    .switch(s.settings.check_updates, |s: &mut AppState, on| {
                        s.settings.check_updates = on;
                    })
                    .build(p),
            )
            .row(
                SettingsRow::new("row-close-behavior", "关闭行为")
                    .description("关闭最后一个标签页时的动作")
                    .control(text("保留窗口并显示空态").font(p.meta()).color(p.muted()))
                    .build(p),
            )
            .row(
                SettingsRow::new("row-default-shell", "默认 shell")
                    .control(
                        text("由远端 SSH 服务器决定")
                            .font(p.meta())
                            .color(p.muted()),
                    )
                    .build(p),
            )
            .build(p),
        Section::Terminal => {
            let cursor_labels = ["块", "线", "下划线"];
            let cursor_seg = Segmented::new(
                "settings-cursor-seg",
                &cursor_labels,
                Some(s.settings.cursor_shape_idx),
            )
            .on_pick(|s: &mut AppState, idx, tx: &mut Tx| {
                s.settings.cursor_shape_idx = idx.min(2);
                tx.instant();
            })
            .build(p);

            let scheme_labels = ["东京之夜 (深色)", "东京之夜 (浅色)", "Solarized 深色"];
            let scheme_seg = Segmented::new(
                "settings-scheme-seg",
                &scheme_labels,
                Some(s.settings.color_scheme.index()),
            )
            .on_pick(|s: &mut AppState, idx, tx: &mut Tx| {
                s.settings.color_scheme = ColorScheme::from_index(idx.min(2));
                s.sync_appearance();
                tx.instant();
            })
            .build(p);

            // Local shell discovery dropdown (cached in AppState, refreshed on open_settings)
            let discovered = &s.local_shells;
            let mut shell_labels: Vec<&str> = vec!["系统默认"];
            let mut shell_commands: Vec<String> = vec![String::new()];
            for (label, cmd) in discovered {
                shell_labels.push(label.as_str());
                shell_commands.push(cmd.clone());
            }
            let selected_idx = if s.settings.local_shell_command.is_empty() {
                0
            } else {
                shell_commands
                    .iter()
                    .position(|c| c == &s.settings.local_shell_command)
                    .unwrap_or(0)
            };
            let shell_seg = Segmented::new(
                "settings-local-shell-seg",
                &shell_labels,
                Some(selected_idx),
            )
            .on_pick(move |s: &mut AppState, idx, tx: &mut Tx| {
                let cmd = shell_commands.get(idx).cloned().unwrap_or_default();
                s.settings.local_shell_command = cmd;
                tx.instant();
            })
            .build(p);

            SettingsSection::new("settings-terminal-card", "终端显示")
                .row(
                    SettingsRow::new("row-font-family", "终端字体")
                        .control(
                            TextInput::new(&s.settings.font_family_edit)
                                .placeholder(theme::MONO_STACK)
                                .width(Some(0.0))
                                .on_edit(|s: &mut AppState| {
                                    s.settings.font_family =
                                        s.settings.font_family_edit.text.clone();
                                    s.sync_appearance();
                                    &mut s.settings.font_family_edit
                                })
                                .build(p.k),
                        )
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-font-size", "字号")
                        .control(
                            TextInput::new(&s.settings.font_size_edit)
                                .placeholder("14")
                                .width(Some(120.0))
                                .on_edit(|s: &mut AppState| {
                                    if let Ok(f) =
                                        s.settings.font_size_edit.text.trim().parse::<f32>()
                                        && (1.0..=72.0).contains(&f)
                                    {
                                        s.settings.font_size = f;
                                        s.sync_appearance();
                                    }
                                    &mut s.settings.font_size_edit
                                })
                                .build(p.k),
                        )
                        .description(format!(
                            "{:.0} pt / 单元格 {:.1}×{:.1} px",
                            s.settings.terminal_font_size(),
                            s.settings.terminal_cell_w(),
                            s.settings.terminal_cell_h()
                        ))
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-cursor-style", "光标样式")
                        .description("Rune 网格当前为块状光标；样式偏好会被保存")
                        .control(cursor_seg)
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-local-shell", "本地终端 Shell")
                        .description("新建本地终端时使用的命令；留空为系统默认")
                        .control(shell_seg)
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-cursor-blink", "光标闪烁")
                        .switch(s.settings.cursor_blink, |s: &mut AppState, on| {
                            s.settings.cursor_blink = on;
                        })
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-scrollback", "滚动缓冲行数")
                        .description(format!(
                            "当前 {} 行（实时生效）",
                            s.settings.scrollback_lines
                        ))
                        .control(
                            TextInput::new(&s.settings.scrollback_edit)
                                .placeholder("5000")
                                .width(Some(120.0))
                                .on_edit(|s: &mut AppState| {
                                    if let Ok(n) =
                                        s.settings.scrollback_edit.text.trim().parse::<u32>()
                                        && (100..=100000).contains(&n)
                                    {
                                        s.settings.scrollback_lines = n;
                                        s.sync_appearance();
                                    }
                                    &mut s.settings.scrollback_edit
                                })
                                .build(p.k),
                        )
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-color-scheme", "配色方案")
                        .control(scheme_seg)
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-encoding", "编码")
                        .control(
                            TextInput::new(&s.settings.encoding_edit)
                                .placeholder("UTF-8")
                                .width(Some(120.0))
                                .on_edit(|s: &mut AppState| {
                                    s.settings.encoding = s.settings.encoding_edit.text.clone();
                                    s.sync_appearance();
                                    &mut s.settings.encoding_edit
                                })
                                .build(p.k),
                        )
                        .build(p),
                )
                .build(p)
        }
        Section::Ssh => SettingsSection::new("settings-ssh-card", "SSH 默认项")
            .row(
                SettingsRow::new("row-key-path", "默认密钥路径")
                    .control(text("~/.ssh/id_ed25519").font(p.meta()).color(p.muted()))
                    .build(p),
            )
            .row(
                SettingsRow::new("row-ssh-config-path", "SSH 配置文件")
                    .description("留空使用 ~/.ssh/config")
                    .control(
                        TextInput::new(&s.settings.ssh_config_path_edit)
                            .placeholder("~/.ssh/config")
                            .width(Some(0.0))
                            .on_edit(|s: &mut AppState| {
                                s.settings.ssh_config_path =
                                    s.settings.ssh_config_path_edit.text.clone();
                                &mut s.settings.ssh_config_path_edit
                            })
                            .build(p.k),
                    )
                    .build(p),
            )
            .row(
                SettingsRow::new("row-known-hosts", "严格主机密钥校验")
                    .description("新连接默认：关闭时首次连接会弹窗确认指纹并保存；启用后拒绝未记录在 known_hosts 中的主机密钥")
                    .switch(s.settings.strict_host_key, |s: &mut AppState, on| {
                        s.settings.strict_host_key = on;
                    })
                    .build(p),
            )
            .row(
                SettingsRow::new("row-keepalive", "新连接默认 Keepalive")
                    .description("启用后每 30 秒发送一次 SSH 心跳")
                    .switch(s.settings.keepalive, |s: &mut AppState, on| {
                        s.settings.keepalive = on;
                    })
                    .build(p),
            )
            .row(
                SettingsRow::new("row-known-hosts-manage", "已保存主机密钥")
                    .description("查看或删除 known_hosts 条目")
                    .control(
                        Button::new("管理 known_hosts…")
                            .size(anomaly_rune_ui::ButtonSize::Small)
                            .tone(ButtonTone::GhostMuted)
                            .key("settings-known-hosts")
                            .on_press(|s: &mut AppState, tx: &mut Tx| {
                                s.known_hosts_open = true;
                                tx.instant();
                            })
                            .build(p),
                    )
                    .build(p),
            )
            .row(
                SettingsRow::new("row-default-port", "默认端口")
                    .control(text("22").font(p.meta()).color(p.muted()))
                    .build(p),
            )
            .row(
                SettingsRow::new("row-agent-forward", "Agent 转发")
                    .description("连接后请求 auth-agent 转发，使远端可使用本机 ssh-agent/Pageant")
                    .switch(s.settings.agent_forwarding, |s: &mut AppState, on| {
                        s.settings.agent_forwarding = on;
                    })
                    .build(p),
            )
            .build(p),
        Section::Transfer => {
            let conc_labels = ["1", "2", "3", "4", "6", "8"];
            let conc_idx = match s.settings.sftp_concurrency {
                1 => 0,
                2 => 1,
                3 => 2,
                4 => 3,
                6 => 4,
                _ => 5,
            };
            let conc_seg = Segmented::new("settings-conc-seg", &conc_labels, Some(conc_idx))
                .on_pick(|s: &mut AppState, idx, tx: &mut Tx| {
                    s.settings.sftp_concurrency = [1u32, 2, 3, 4, 6, 8][idx.min(5)];
                    tx.instant();
                })
                .build(p);
            let overwrite_labels = ["每次询问", "直接覆盖", "跳过"];
            let overwrite_seg = Segmented::new(
                "settings-overwrite-seg",
                &overwrite_labels,
                Some(s.settings.overwrite_policy.index()),
            )
            .on_pick(|s: &mut AppState, idx, tx: &mut Tx| {
                s.settings.overwrite_policy = crate::model::OverwritePolicy::from_index(idx);
                tx.instant();
            })
            .build(p);
            SettingsSection::new("settings-transfer-card", "传输设置")
                .row(
                    SettingsRow::new("row-sftp-conc", "SFTP 传输并发上限")
                        .description("同时运行的 SFTP 上传/下载数量；其余任务排队")
                        .control(conc_seg)
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-zmodem-enabled", "启用 ZMODEM 自动嗅探")
                        .switch(s.settings.zmodem_enabled, |s: &mut AppState, on| {
                            s.settings.zmodem_enabled = on;
                        })
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-download-dir", "默认下载目录")
                        .description("SFTP 与 ZMODEM 下载保存的本地目录")
                        .control(
                            TextInput::new(&s.main.sftp.download_dir_edit)
                                .placeholder("~/Downloads")
                                .width(Some(260.0))
                                .on_edit(|s: &mut AppState| {
                                    let value =
                                        s.main.sftp.download_dir_edit.text.trim().to_string();
                                    if !value.is_empty() {
                                        s.settings.download_dir = value.clone();
                                        s.main.sftp.download_dir = value;
                                    }
                                    &mut s.main.sftp.download_dir_edit
                                })
                                .build(p.k),
                        )
                        .build(p),
                )
                .row(
                    SettingsRow::new("row-overwrite", "覆盖已有文件")
                        .description("SFTP 下载/上传遇到同名文件时的处理方式")
                        .control(overwrite_seg)
                        .build(p),
                )
                .build(p)
        }
        Section::Shortcuts => {
            let primary = if cfg!(target_os = "macos") {
                "⌘"
            } else {
                "Ctrl"
            };
            let pairs: [(&str, Vec<&str>); 11] = [
                ("命令面板", vec![primary, "K"]),
                ("新建连接", vec![primary, "T"]),
                ("关闭当前标签页", vec![primary, "W"]),
                ("打开设置", vec![primary, ","]),
                ("切换侧栏", vec![primary, "B"]),
                ("切换标签页 1–9", vec![primary, "1..9"]),
                ("终端查找", vec![primary, "F"]),
                ("切换分屏焦点", vec![primary, "Shift", "←/→"]),
                ("终端全选", vec![primary, "Shift", "A"]),
                ("复制 / 粘贴选区", vec![primary, "Shift", "C / V"]),
                ("终端内换行/Tab", vec!["Tab"]),
            ];
            let mut card = SettingsSection::new("settings-shortcuts-card", "快捷键");
            for (i, (label, keys)) in pairs.iter().enumerate() {
                card = card.row(
                    SettingsRow::new(format!("shortcut-row-{i}"), *label)
                        .control(kbd(keys, p, pal))
                        .build(p),
                );
            }
            card.build(p)
        }
        Section::About => SettingsSection::new("settings-about-card", "关于 zzzterm")
            .row(
                SettingsRow::new("about-mark-row", "zzzterm")
                    .description("基于 Rune + alacritty_terminal + russh 的 SSH 终端")
                    .icon(&icons::TERMINAL)
                    .control(
                        StatusPill::new("运行中")
                            .tone(Tone::Success)
                            .dot(true)
                            .build(p),
                    )
                    .build(p),
            )
            .row(
                SettingsRow::new("about-version", "版本")
                    .control(
                        text(env!("CARGO_PKG_VERSION"))
                            .font(p.meta())
                            .color(p.muted()),
                    )
                    .build(p),
            )
            .row(
                SettingsRow::new("about-rune", "Rune rev")
                    .control(text("fe9b5cf").font(p.meta()).color(p.muted()))
                    .build(p),
            )
            .build(p),
    };

    body.child(section)
}

pub fn mount(s: &AppState, p: Paint, pal: Palette, layer: &mut Vec<El>) {
    if !s.settings_open {
        return;
    }
    let mut popups = Vec::new();

    let mut nav_col = col()
        .key("settings-nav")
        .w(168.0)
        .shrink()
        .h_full()
        .pr(4.0)
        .gap(2.0);
    for sec in Section::ALL {
        let idx = sec.index();
        let icon_glyph: &'static rune::Icon = match sec {
            Section::General => &icons::SETTINGS_GEAR,
            Section::Appearance => &icons::APPEARANCE,
            Section::Terminal => &icons::TERMINAL,
            Section::Ssh => &icons::SERVER,
            Section::Transfer => &icons::DOWNLOAD,
            Section::Shortcuts => &rune_kit::glyphs::KEYBOARD,
            Section::About => &icons::INFO,
        };
        let item = NavItem::new(format!("settings-nav-{}", idx), icon_glyph, sec.title())
            .selected(s.settings.active_section == sec)
            .on_press(move |s: &mut AppState| {
                s.settings.active_section = Section::from_index(idx);
                s.settings.reset_confirm.disarm();
            })
            .build(p);
        nav_col = nav_col.child(item);
    }

    let body_row = row()
        .key("settings-body-row")
        .w_full()
        .h_full()
        .items_stretch()
        .child(nav_col)
        .child(
            el().key("settings-nav-divider")
                .w(1.0)
                .h_full()
                .fill(pal.border)
                .a11y_hidden(),
        )
        .child(content(s, p, pal, &mut popups));

    let lead = text(format!(
        "zzzterm {} · Rune {}",
        env!("CARGO_PKG_VERSION"),
        "fe9b5cf"
    ))
    .font(TextStyle::new(11.0, 400.0))
    .color(pal.text_muted);

    let reset = ConfirmButton::new(
        "settings-reset",
        "恢复默认",
        s.settings.reset_confirm,
        |s: &mut AppState| &mut s.settings.reset_confirm,
    )
    .confirm_label("确认恢复默认？")
    .on_confirm(|s: &mut AppState, tx: &mut Tx| {
        let sec = s.settings.active_section;
        s.settings.reset_section(sec);
        if sec == Section::Transfer {
            s.main.sftp.download_dir = s.settings.download_dir.clone();
            s.main.sftp.download_dir_edit = rune::TextEdit::new(&s.settings.download_dir);
        }
        s.sync_appearance();
        tx.instant();
    })
    .build(p);

    let done = Button::new("完成")
        .tone(ButtonTone::Primary)
        .key("settings-done")
        .on_press(|s: &mut AppState, tx: &mut Tx| match s.settings.persist() {
            Ok(()) => {
                s.settings_open = false;
                tx.instant();
            }
            Err(e) => {
                s.toasts
                    .push(Toast::danger("设置保存失败").description(e), tx);
                tx.instant();
            }
        })
        .build(p);

    let panel = ModalPanel::new("settings-panel", "⚙ 设置 — zzzterm", ModalWidth::Wide)
        .icon(&icons::SETTINGS_GEAR, Tone::Accent)
        .body(body_row)
        .footer_lead(lead)
        .button(reset)
        .button(done)
        .build(p)
        .w(760.0)
        .max_w(760.0)
        .h(540.0);

    ModalSheet::new("settings-sheet", panel)
        .bounds(ScrimBounds::Window)
        .click_outside(false)
        .on_close_tx(|s: &mut AppState, tx: &mut rune::Tx| {
            if let Err(e) = s.settings.persist() {
                s.toasts.push(
                    anomaly_rune_ui::Toast::danger("设置保存失败").description(e),
                    tx,
                );
            }
            s.settings_open = false;
            s.settings.reset_confirm.disarm();
            tx.instant();
        })
        .mount(p, layer);

    layer.extend(popups);
}
