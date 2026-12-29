//! `MainWindow` chrome: TopBar, Sidebar, TabBar, TerminalBody, SftpPanel, StatusBar.

use anomaly_rune_ui::{
    ActionMenu, Button, ButtonSize, ButtonTone, Callout, EmptyState, MenuEntry, MenuItem, Paint,
    Tone,
};
use rune::{
    Color, El, Icon, PointerPress, PopupItem, PopupMenu, ScrollSpec, TextStyle, Tx, col, el, grid,
    icon, row, text,
};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, TextInput};
use rune_theme_opencode::icons;

use crate::model::{
    AppState, ConnectionStatus, DragItem, DragTarget, FileKind, FolderEntry, HostEntry, HostStatus,
    TabId, TransferState, TransferStatus, ZmodemState, sftp_breadcrumbs,
};
use crate::theme::{self, Palette};
use rune::{DragPayload, PayloadHover, PayloadHoverPhase, PointerEvent};

pub const PRIMARY_LABEL: &str = if cfg!(target_os = "macos") {
    "⌘"
} else {
    "Ctrl"
};

pub fn icon_btn(glyph: &'static Icon, help: &str, variant: IconButtonVariant) -> IconButton {
    IconButton::new(glyph)
        .control_size(ControlSize::Small)
        .variant(variant)
        .help(help)
}

fn hairline_b(p: &Palette) -> Color {
    p.border.alpha(if p.dark { 0.7 } else { 1.0 })
}

// ---------------------------------------------------------------------------
// TopBar (36px, custom chrome, drag region, menu bar, window controls)
// ---------------------------------------------------------------------------

const MENU_TITLES: [&str; 5] = ["文件", "编辑", "视图", "连接", "帮助"];

fn menu_entries(index: usize, s: &AppState) -> Vec<MenuEntry> {
    let sc = PRIMARY_LABEL;
    match index {
        0 => vec![
            MenuItem::new("new-connection", "新建连接…")
                .icon(&icons::PLUS)
                .shortcut(&[sc, "T"])
                .into(),
            MenuItem::new("import-ssh-config", "导入 SSH 配置主机…")
                .icon(&icons::SERVER)
                .into(),
            MenuItem::new("open-settings", "设置…")
                .icon(&icons::SETTINGS_GEAR)
                .shortcut(&[sc, ","])
                .into(),
            MenuEntry::Separator,
            MenuItem::new("close-tab", "关闭当前标签页")
                .shortcut(&[sc, "W"])
                .into(),
            MenuItem::new("quit", "退出").danger(true).into(),
        ],
        1 => vec![
            MenuItem::new("copy-placeholder", "复制终端选区").into(),
            MenuItem::new("paste-placeholder", "粘贴").into(),
            MenuEntry::Separator,
            MenuItem::new("clear-placeholder", "清屏 (clear)").into(),
        ],
        2 => vec![
            MenuItem::new("toggle-sidebar", "显示/隐藏侧栏")
                .icon(&icons::LAYOUT_LEFT_PARTIAL)
                .checked(s.main.sidebar_open)
                .into(),
            MenuItem::new("toggle-sftp", "显示/隐藏 SFTP 面板")
                .checked(s.main.sftp.open)
                .into(),
            MenuItem::new("toggle-split", "切换当前标签分屏")
                .checked(s.active_tab().is_some_and(|t| t.split))
                .into(),
            MenuItem::new("toggle-split-focus", "切换分屏焦点").into(),
            MenuItem::new("open-search", "终端查找…")
                .shortcut(&[sc, "F"])
                .into(),
            MenuItem::new("toggle-statusbar", "显示状态栏")
                .checked(s.settings.show_status_bar)
                .into(),
            MenuEntry::Separator,
            MenuItem::new("theme-dark", "深色主题")
                .checked(s.main.theme == theme::ThemeMode::Dark)
                .into(),
            MenuItem::new("theme-light", "浅色主题")
                .checked(s.main.theme == theme::ThemeMode::Light)
                .into(),
            MenuItem::new("palette", "命令面板…")
                .shortcut(&[sc, "K"])
                .into(),
        ],
        3 => vec![
            MenuItem::new("connect-active", "连接到当前主机")
                .icon(&icons::TERMINAL)
                .into(),
            MenuItem::new("disconnect-active", "断开当前标签页").into(),
            MenuItem::new("reconnect-active", "重连当前标签页").into(),
            MenuEntry::Separator,
            MenuItem::new("next-tab", "下一个标签页").into(),
        ],
        _ => vec![
            MenuItem::new("about-zzzterm", "关于 zzzterm").into(),
            MenuItem::new("show-shortcuts", "键盘快捷键").into(),
        ],
    }
}

fn on_menu_choose(s: &mut AppState, id: &str, tx: &mut Tx) {
    match id {
        "new-connection" => s.open_new_connection(),
        "import-ssh-config" => match s.import_ssh_config() {
            Ok(n) if n > 0 => {
                s.toasts.push(
                    anomaly_rune_ui::Toast::success(format!("已导入 {n} 台主机"))
                        .description("来源：~/.ssh/config"),
                    tx,
                );
            }
            Ok(_) => {
                s.toasts.push(
                    anomaly_rune_ui::Toast::warning("没有新主机可导入")
                        .description("~/.ssh/config 中的主机已全部存在"),
                    tx,
                );
            }
            Err(e) => {
                s.toasts.push(
                    anomaly_rune_ui::Toast::danger("导入 SSH 配置失败").description(e),
                    tx,
                );
            }
        },
        "open-settings" => s.open_settings(),
        "close-tab" => s.close_active_tab(),
        "quit" => tx.close_window(),
        "toggle-sidebar" => s.main.sidebar_open = !s.main.sidebar_open,
        "toggle-sftp" => s.main.sftp.open = !s.main.sftp.open,
        "toggle-split" => s.split_active_tab(),
        "toggle-split-focus" => {
            s.toggle_split_focus();
        }
        "open-search" => {
            if s.main.active_tab.is_some() {
                s.clear_active_search();
                s.search_open = true;
                s.search_edit = rune::TextEdit::new("");
                tx.focus_when_shown("terminal-search-input", true);
            }
        }
        "toggle-statusbar" => {
            s.settings.show_status_bar = !s.settings.show_status_bar;
            let _ = s.settings.persist();
        }
        "theme-dark" => {
            s.settings.theme = theme::ThemeMode::Dark;
            s.sync_appearance();
            let _ = s.settings.persist();
        }
        "theme-light" => {
            s.settings.theme = theme::ThemeMode::Light;
            s.sync_appearance();
            let _ = s.settings.persist();
        }
        "palette" => {
            if !s.palette.is_open() {
                s.palette.open();
            }
        }
        "copy-placeholder" => {
            if let Some(id) = s.main.active_tab {
                s.copy_tab_selection(id, tx);
            }
        }
        "paste-placeholder" => {
            if let Some(id) = s.main.active_tab {
                s.paste_clipboard_into_tab(id, tx);
            }
        }
        "clear-placeholder" => {
            // Ctrl+L: universal clear-screen sequence understood by bash/zsh/PowerShell.
            s.send_active_input(vec![0x0c]);
        }
        "connect-active" => {
            let target = s.main.selected_host.or_else(|| {
                s.main
                    .hosts
                    .iter()
                    .find(|h| h.recent || h.favorite)
                    .map(|h| h.id)
            });
            if let Some(hid) = target {
                s.connect_host(hid);
            }
        }
        "disconnect-active" => s.disconnect_active_tab(),
        "reconnect-active" => {
            if let Some(tab_id) = s.main.active_tab
                && s.reconnect_tab(tab_id)
            {
                s.toasts.push(
                    anomaly_rune_ui::Toast::warning("正在重新连接")
                        .description("将建立新的 SSH 会话，原滚动历史不会保留"),
                    tx,
                );
            }
        }
        "next-tab" => {
            if !s.main.tabs.is_empty() {
                let cur = s
                    .active_tab()
                    .and_then(|t| s.main.tabs.iter().position(|x| x.id == t.id))
                    .unwrap_or(0);
                let next = (cur + 1) % s.main.tabs.len();
                s.main.active_tab = Some(s.main.tabs[next].id);
            }
        }
        "about-zzzterm" | "show-shortcuts" => {
            s.settings.active_section = if id == "about-zzzterm" {
                crate::model::Section::About
            } else {
                crate::model::Section::Shortcuts
            };
            s.open_settings();
        }
        _ => {}
    }
    tx.instant();
}

pub fn top_bar(s: &AppState, p: Paint, pal: Palette, layer: &mut Vec<El>) -> El {
    let mut bar = row()
        .key("top-bar-row")
        .w_full()
        .h(36.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .window_drag()
        .child(
            text("▚")
                .key("app-icon")
                .font(TextStyle::new(15.0, 700.0).lh(18.0))
                .color(pal.accent)
                .a11y_hidden(),
        )
        .child(
            text("zzzterm")
                .key("app-name")
                .font(TextStyle::new(13.0, 600.0).lh(18.0))
                .color(pal.text),
        );

    let mut menubar = row().key("menu-bar").h(28.0).gap(2.0).center_y();
    for (i, title) in MENU_TITLES.iter().enumerate() {
        let entries = menu_entries(i, s);
        let trigger_key = format!("top-menu-trigger-{i}");
        let btn = el()
            .key(trigger_key.clone())
            .role("menuitem")
            .label(*title)
            .h(24.0)
            .px(8.0)
            .radius(5.0)
            .center()
            .child(text(*title).font(p.meta()).color(pal.text));
        let menu = ActionMenu::new(
            format!("top-menu-{i}"),
            &entries,
            &s.menus[i],
            move |s: &mut AppState| &mut s.menus[i],
        )
        .label(*title)
        .min_width(210.0)
        .on_choose(on_menu_choose);
        menubar = menubar.child(menu.trigger(btn));
        menu.mount(p, &trigger_key, layer);
    }
    bar = bar
        .child(menubar)
        .child(el().key("top-bar-spacer").grow(1.0));

    let controls = row()
        .key("window-controls")
        .h(30.0)
        .gap(4.0)
        .center_y()
        .child(
            el().key("window-minimize")
                .role("button")
                .label("最小化")
                .size(34.0, 24.0)
                .radius(5.0)
                .center()
                .child(icon(&icons::MINUS, 13.0).color(pal.text_muted))
                .on_press(|_s: &mut AppState, tx: &mut Tx| tx.minimize()),
        )
        .child(
            el().key("window-maximize")
                .role("button")
                .label("最大化")
                .size(34.0, 24.0)
                .radius(5.0)
                .center()
                .child(icon(&icons::OUTLINE_MAXIMIZE, 13.0).color(pal.text_muted))
                .on_press(|_s: &mut AppState, tx: &mut Tx| tx.toggle_maximized()),
        )
        .child(
            el().key("window-close")
                .role("button")
                .label("关闭窗口")
                .size(34.0, 24.0)
                .radius(5.0)
                .center()
                .fill(if s.close_hover {
                    pal.error.alpha(0.2)
                } else {
                    pal.bg_dark.alpha(0.0)
                })
                .child(icon(&icons::CLOSE, 13.0).color(if s.close_hover {
                    pal.error
                } else {
                    pal.text_muted
                }))
                .on_hover_change(|s: &mut AppState, hovered: bool, tx: &mut Tx| {
                    s.close_hover = hovered;
                    tx.instant();
                })
                .on_press(|_s: &mut AppState, tx: &mut Tx| tx.close_window()),
        );

    col()
        .key("top-bar")
        .w_full()
        .shrink()
        .fill(pal.bg_dark)
        .child(bar.child(controls))
        .child(
            el().key("top-bar-border")
                .w_full()
                .h(p.hair.max(0.5))
                .fill(hairline_b(&pal))
                .a11y_hidden(),
        )
}

// ---------------------------------------------------------------------------
// Sidebar (hosts + folders + filter)
// ---------------------------------------------------------------------------

fn host_item(
    s: &AppState,
    h: &HostEntry,
    active: bool,
    depth: usize,
    p: Paint,
    pal: Palette,
) -> El {
    let id = h.id;
    let dot = match h.status {
        HostStatus::Connected => el()
            .key("host-status-dot")
            .size(7.0, 7.0)
            .radius(3.5)
            .fill(pal.success)
            .box_shadow(rune::Shadow {
                spread: 0.0,
                blur: 6.0,
                color: pal.success.alpha(0.65),
                ..Default::default()
            }),
        HostStatus::Connecting => p.pulsing_dot(Tone::Warning),
        HostStatus::Disconnected => el()
            .key("host-status-dot")
            .size(7.0, 7.0)
            .radius(3.5)
            .fill(pal.text_muted.alpha(0.65)),
    };
    let meta = format!("{}@{}:{}", h.username, h.host, h.port);
    let indent = (depth as f32) * 14.0;
    let can_disconnect = matches!(h.status, HostStatus::Connected | HostStatus::Connecting);
    let is_drag_target = s.main.drag_target == Some(crate::model::DragTarget::Host(id));
    let drag_fill = if is_drag_target {
        pal.accent.alpha(0.25)
    } else if active {
        pal.bg_active
    } else {
        pal.bg_dark.alpha(0.0)
    };
    row()
        .key(format!("host-item-{id}"))
        .role("button")
        .label(h.name.clone())
        .w_full()
        .h(42.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .pl(indent + 10.0)
        .fill(drag_fill)
        .border_sides(
            [
                0.0,
                0.0,
                0.0,
                if active || is_drag_target { 2.0 } else { 0.0 },
            ],
            if active || is_drag_target {
                pal.accent
            } else {
                pal.bg_dark.alpha(0.0)
            },
        )
        .on_press(move |s: &mut AppState, tx: &mut Tx| {
            s.select_host(id);
            tx.instant();
        })
        .on_double_press(move |s: &mut AppState, tx: &mut Tx| {
            s.connect_host(id);
            tx.instant();
        })
        .on_secondary_press(move |s: &mut AppState, p: PointerPress, tx: &mut Tx| {
            s.select_host(id);
            for m in &mut s.menus {
                m.close();
            }
            let menu = PopupMenu::new()
                .item(PopupItem::new("host-connect", "连接"))
                .item(PopupItem::new("host-edit", "编辑"))
                .item(PopupItem::new("host-disconnect", "断开连接").enabled(can_disconnect))
                .separator()
                .item(PopupItem::new("host-delete", "删除").destructive(true));
            tx.popup_menu(
                menu,
                (p.x, p.y),
                move |s: &mut AppState, picked: Option<&str>, tx: &mut Tx| {
                    s.open_menu = None;
                    match picked {
                        Some("host-connect") => {
                            s.connect_host(id);
                        }
                        Some("host-edit") => {
                            s.open_edit_connection(id);
                        }
                        Some("host-disconnect") => {
                            // Close all tabs belonging to this host, including tabs orphaned
                            // when the same host was opened more than once.
                            let tab_ids: Vec<_> = s
                                .main
                                .tabs
                                .iter()
                                .filter(|t| t.host_id == Some(id))
                                .map(|t| t.id)
                                .collect();
                            for tab_id in tab_ids {
                                s.close_tab(tab_id);
                            }
                            let h = s.main.hosts.iter_mut().find(|h| h.id == id);
                            if let Some(h) = h {
                                h.status = HostStatus::Disconnected;
                                h.open_tab = None;
                            }
                        }
                        Some("host-delete") => {
                            s.delete_host(id);
                        }
                        _ => {}
                    }
                    s.terminal_focused = true;
                    tx.instant();
                },
            );
            tx.instant();
        })
        // Drag-and-drop: this host item can be dragged as a source
        .drag_payload(DragItem::Host(id))
        // Accept drops of other hosts or folders onto this host (reorder within same folder)
        .accepts_payload(move |_s: &AppState, p: &DragPayload| {
            if p.is::<DragItem>() {
                let item = p.downcast_ref::<DragItem>().unwrap();
                // Don't accept dropping onto itself
                match item {
                    DragItem::Host(hid) => *hid != id,
                    DragItem::Folder(_) => true,
                }
            } else {
                false
            }
        })
        .on_payload_drop(
            move |s: &mut AppState, p: &DragPayload, _point: PointerEvent, tx: &mut Tx| {
                if p.is::<DragItem>() {
                    let item = p.downcast_ref::<DragItem>().unwrap();
                    match item {
                        DragItem::Host(src_id) => {
                            // Reorder: move the dragged host to just before this host
                            s.reorder_host_before(*src_id, id);
                        }
                        DragItem::Folder(src_id) => {
                            // Move folder onto this host: move folder under this host's folder
                            let target_folder = s
                                .main
                                .hosts
                                .iter()
                                .find(|h| h.id == id)
                                .and_then(|h| h.folder_id);
                            s.move_folder(*src_id, target_folder);
                        }
                    }
                }
                s.clear_drag_target();
                tx.instant();
            },
        )
        // Hover feedback: set drag target when payload enters/moves over this host
        .on_payload_hover(
            move |s: &mut AppState, hover: &PayloadHover, _tx: &mut Tx| match hover.phase() {
                PayloadHoverPhase::Enter | PayloadHoverPhase::Over => {
                    s.set_drag_target(Some(DragTarget::Host(id)));
                }
                PayloadHoverPhase::Leave => {
                    s.clear_drag_target();
                }
            },
        )
        .child(dot)
        .child(
            icon(&icons::SERVER, 13.0)
                .color(pal.text_muted)
                .a11y_hidden(),
        )
        .child(
            col()
                .key("host-text")
                .grow(1.0)
                .w(0.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(h.name.clone())
                        .key("host-name")
                        .font(p.row_title())
                        .color(pal.text)
                        .truncate(),
                )
                .child(
                    text(meta)
                        .key("host-meta")
                        .font(p.meta())
                        .color(pal.text_muted)
                        .truncate(),
                ),
        )
}

fn folder_item(
    s: &AppState,
    folder: &FolderEntry,
    active: bool,
    depth: usize,
    p: Paint,
    pal: Palette,
) -> El {
    let id = folder.id;
    let indent = (depth as f32) * 14.0;
    let has_children = AppState::folder_has_children(id, &s.main.folders, &s.main.hosts);
    let is_drag_target = s.main.drag_target == Some(crate::model::DragTarget::Folder(id));
    let arrow = if has_children {
        if folder.expanded {
            text("▾").font(p.meta()).color(pal.text_muted)
        } else {
            text("▸").font(p.meta()).color(pal.text_muted)
        }
    } else {
        el().key("folder-no-arrow").size(11.0, 11.0).a11y_hidden()
    };
    row()
        .key(format!("folder-item-{id}"))
        .role("button")
        .label(folder.name.clone())
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .pl(indent + 10.0)
        .fill(if is_drag_target {
            pal.accent.alpha(0.25)
        } else if active {
            pal.bg_active
        } else {
            pal.bg_dark.alpha(0.0)
        })
        .border_sides(
            [
                0.0,
                0.0,
                0.0,
                if active || is_drag_target { 2.0 } else { 0.0 },
            ],
            if active || is_drag_target {
                pal.accent
            } else {
                pal.bg_dark.alpha(0.0)
            },
        )
        .on_press(move |s: &mut AppState, tx: &mut Tx| {
            s.toggle_folder(id);
            tx.instant();
        })
        .on_secondary_press(move |s: &mut AppState, p: PointerPress, tx: &mut Tx| {
            for m in &mut s.menus {
                m.close();
            }
            let menu = PopupMenu::new()
                .item(PopupItem::new("folder-rename", "重命名"))
                .item(PopupItem::new("folder-new-sub", "新建子文件夹"))
                .separator()
                .item(PopupItem::new("folder-delete", "删除文件夹").destructive(true));
            tx.popup_menu(
                menu,
                (p.x, p.y),
                move |s: &mut AppState, picked: Option<&str>, tx: &mut Tx| {
                    s.open_menu = None;
                    match picked {
                        Some("folder-rename") => s.open_rename_folder(id),
                        Some("folder-new-sub") => s.open_new_folder(Some(id)),
                        Some("folder-delete") => s.delete_folder(id),
                        _ => {}
                    }
                    tx.instant();
                },
            );
            tx.instant();
        })
        // Drag-and-drop: this folder item can be dragged as a source
        .drag_payload(DragItem::Folder(id))
        // Accept drops of hosts or other folders into this folder
        .accepts_payload(move |_s: &AppState, p: &DragPayload| {
            if p.is::<DragItem>() {
                let item = p.downcast_ref::<DragItem>().unwrap();
                // Don't accept dropping a folder onto itself or its descendant
                match item {
                    DragItem::Host(_) => true,
                    DragItem::Folder(src_id) => *src_id != id,
                }
            } else {
                false
            }
        })
        // Hover feedback: set drag target when payload enters/moves over this folder
        .on_payload_hover(
            move |s: &mut AppState, hover: &PayloadHover, _tx: &mut Tx| match hover.phase() {
                PayloadHoverPhase::Enter | PayloadHoverPhase::Over => {
                    s.set_drag_target(Some(DragTarget::Folder(id)));
                }
                PayloadHoverPhase::Leave => {
                    s.clear_drag_target();
                }
            },
        )
        .on_payload_drop(
            move |s: &mut AppState, p: &DragPayload, _point: PointerEvent, tx: &mut Tx| {
                if p.is::<DragItem>() {
                    let item = p.downcast_ref::<DragItem>().unwrap();
                    match item {
                        DragItem::Host(src_id) => {
                            // Move host into this folder
                            s.move_host_to_folder(*src_id, Some(id));
                        }
                        DragItem::Folder(src_id) => {
                            // Move folder into this folder as a child
                            s.move_folder(*src_id, Some(id));
                        }
                    }
                }
                s.clear_drag_target();
                tx.instant();
            },
        )
        .child(arrow)
        .child(
            icon(&icons::FOLDER, 13.0)
                .color(pal.text_muted)
                .a11y_hidden(),
        )
        .child(
            text(folder.name.clone())
                .key("folder-name")
                .font(p.row_title())
                .color(pal.text)
                .truncate(),
        )
}

pub fn sidebar(s: &AppState, p: Paint, pal: Palette) -> El {
    let bg = if s.settings.frosted_sidebar {
        pal.bg_panel.alpha(0.9)
    } else {
        pal.bg_dark
    };
    let connected_count = s
        .main
        .hosts
        .iter()
        .filter(|h| h.status == HostStatus::Connected)
        .count();
    let col_el = col()
        .key("sidebar")
        .w(s.settings.sidebar_width as f32)
        .h_full()
        .shrink()
        .fill(bg)
        .border_sides([0.0, 1.0, 0.0, 0.0], hairline_b(&pal))
        .child(
            row()
                .key("sidebar-header")
                .w_full()
                .h(42.0)
                .px(12.0)
                .center_y()
                .justify_between()
                .child(
                    row()
                        .key("sidebar-title-row")
                        .gap(6.0)
                        .center_y()
                        .child(
                            text("连接")
                                .key("sidebar-title")
                                .font(p.strong())
                                .color(pal.text),
                        )
                        .child(
                            text(format!("{connected_count} 已连接"))
                                .key("sidebar-connected-count")
                                .font(p.meta())
                                .color(if connected_count > 0 {
                                    pal.success
                                } else {
                                    pal.text_muted
                                }),
                        ),
                )
                .child(
                    row()
                        .key("sidebar-actions")
                        .gap(2.0)
                        .center_y()
                        .child(
                            icon_btn(&icons::FOLDER, "新建文件夹", IconButtonVariant::GhostMuted)
                                .on_press(|s: &mut AppState, tx: &mut Tx| {
                                    s.open_new_folder(None);
                                    tx.instant();
                                })
                                .build(p.k)
                                .key("sidebar-new-folder"),
                        )
                        .child(
                            icon_btn(
                                &icons::PLUS,
                                "新建连接 (Ctrl+T)",
                                IconButtonVariant::GhostMuted,
                            )
                            .on_press(|s: &mut AppState, tx: &mut Tx| {
                                s.open_new_connection();
                                tx.instant();
                            })
                            .build(p.k)
                            .key("sidebar-new-host"),
                        ),
                ),
        )
        .child(
            col()
                .key("sidebar-search")
                .w_full()
                .px(10.0)
                .pb(8.0)
                .gap(4.0)
                .child(
                    TextInput::new(&s.main.host_filter_edit)
                        .placeholder("搜索主机…")
                        .label("搜索主机")
                        .width(None)
                        .on_edit(|s: &mut AppState| &mut s.main.host_filter_edit)
                        .build(p.k)
                        .key("host-filter-input"),
                )
                .child(
                    TextInput::new(&s.main.quick_connect_edit)
                        .placeholder("快速连接 user@host[:port]")
                        .label("快速连接")
                        .width(None)
                        .on_edit(|s: &mut AppState| &mut s.main.quick_connect_edit)
                        .on_key_preview(|s: &mut AppState, ev: &rune::KeyEvent, tx: &mut Tx| {
                            if ev.key != rune::Key::Enter {
                                return false;
                            }
                            let spec = s.main.quick_connect_edit.text.clone();
                            match s.quick_connect(&spec) {
                                Ok(_) => {
                                    s.main.quick_connect_edit = rune::TextEdit::new("");
                                }
                                Err(e) => {
                                    s.toasts.push(
                                        anomaly_rune_ui::Toast::danger("快速连接失败")
                                            .description(e),
                                        tx,
                                    );
                                }
                            }
                            tx.instant();
                            true
                        })
                        .build(p.k)
                        .key("quick-connect-input"),
                ),
        );

    let filter_q = if s.main.host_filter_edit.text.trim().is_empty() {
        None
    } else {
        Some(s.main.host_filter_edit.text.trim())
    };
    let tree = crate::model::AppState::build_sidebar_tree_sorted(
        &s.main.folders,
        &s.main.hosts,
        filter_q,
        s.settings.sort_by_recent,
    );

    let mut list = col()
        .key("sidebar-list")
        .w_full()
        .px(4.0)
        .gap(2.0)
        // Accept drops onto the empty list area to move items to root level
        .accepts_payload(move |_s: &AppState, p: &DragPayload| p.is::<DragItem>())
        // Hover feedback: set drag target to root when payload is over the list background
        .on_payload_hover(
            move |s: &mut AppState, hover: &PayloadHover, _tx: &mut Tx| match hover.phase() {
                PayloadHoverPhase::Enter | PayloadHoverPhase::Over => {
                    s.set_drag_target(Some(DragTarget::Root));
                }
                PayloadHoverPhase::Leave => {
                    s.clear_drag_target();
                }
            },
        )
        // Drop onto root level: move host/folder out of any folder
        .on_payload_drop(
            move |s: &mut AppState, p: &DragPayload, _point: PointerEvent, tx: &mut Tx| {
                if p.is::<DragItem>() {
                    let item = p.downcast_ref::<DragItem>().unwrap();
                    match item {
                        DragItem::Host(src_id) => {
                            s.move_host_to_folder(*src_id, None);
                        }
                        DragItem::Folder(src_id) => {
                            s.move_folder(*src_id, None);
                        }
                    }
                }
                s.clear_drag_target();
                tx.instant();
            },
        );
    if tree.is_empty() {
        list = list.child(
            text("没有匹配的主机")
                .key("host-filter-empty")
                .font(p.meta())
                .color(pal.text_muted)
                .px(10.0)
                .py(10.0),
        );
    } else {
        for (node, depth) in &tree {
            match node {
                crate::model::SidebarTreeNode::Folder(folder_id) => {
                    let folder = s.main.folders.iter().find(|f| f.id == *folder_id);
                    if let Some(folder) = folder {
                        let active = false; // folders don't have "active" selection state
                        list = list.child(folder_item(s, folder, active, *depth, p, pal));
                    }
                }
                crate::model::SidebarTreeNode::Host(host_id) => {
                    let host = s.main.hosts.iter().find(|h| h.id == *host_id);
                    if let Some(host) = host {
                        let active = s.main.selected_host == Some(*host_id);
                        list = list.child(host_item(s, host, active, *depth, p, pal));
                    }
                }
            }
        }
    }

    col_el.child(list)
}

// ---------------------------------------------------------------------------
// TabBar (34px) + TabsRight
// ---------------------------------------------------------------------------

pub fn tab_bar(s: &AppState, p: Paint, pal: Palette) -> El {
    let mut tabs_row = row().key("tabs-list").h(34.0).gap(2.0).center_y().px(6.0);

    for t in &s.main.tabs {
        let id = t.id;
        let active = s.main.active_tab == Some(id);
        let can_clone = t
            .term
            .session
            .as_ref()
            .is_some_and(|s| s.can_clone_channel());
        let has_many_tabs = s.main.tabs.len() > 1;
        let dot: El = match &t.conn {
            ConnectionStatus::Connecting => p.pulsing_dot(Tone::Warning),
            ConnectionStatus::Connected => el().size(7.0, 7.0).radius(3.5).fill(pal.success),
            ConnectionStatus::Error(_) => el().size(7.0, 7.0).radius(3.5).fill(pal.error),
            ConnectionStatus::Disconnected => el().size(7.0, 7.0).radius(3.5).fill(pal.text_muted),
        };
        tabs_row = tabs_row.child(
            row()
                .key(format!("tab-{id}"))
                .role("tab")
                .label(t.title.clone())
                .h(34.0)
                .px(10.0)
                .gap(7.0)
                .center_y()
                .fill(if active {
                    pal.bg
                } else {
                    pal.bg_dark.alpha(0.0)
                })
                .border_sides(
                    [0.0, 0.0, if active { 2.0 } else { 0.0 }, 0.0],
                    if active {
                        pal.accent
                    } else {
                        pal.bg_dark.alpha(0.0)
                    },
                )
                .on_press(move |s: &mut AppState, tx: &mut Tx| {
                    s.select_tab(id);
                    tx.instant();
                })
                .on_secondary_press(move |s: &mut AppState, p: PointerPress, tx: &mut Tx| {
                    s.select_tab(id);
                    for m in &mut s.menus {
                        m.close();
                    }
                    let menu = PopupMenu::new()
                        .item(PopupItem::new("tab-rename", "重命名标签页"))
                        .item(PopupItem::new("tab-duplicate", "复制标签页"))
                        .item(PopupItem::new("tab-clone-channel", "复制会话").enabled(can_clone))
                        .separator()
                        .item(PopupItem::new("tab-close", "关闭标签页").destructive(true))
                        .item(
                            PopupItem::new("tab-close-others", "关闭其他标签页")
                                .enabled(has_many_tabs),
                        );
                    tx.popup_menu(
                        menu,
                        (p.x, p.y),
                        move |s: &mut AppState, picked: Option<&str>, tx: &mut Tx| {
                            s.open_menu = None;
                            match picked {
                                Some("tab-rename") => {
                                    s.open_rename_tab(id);
                                }
                                Some("tab-duplicate") => {
                                    s.duplicate_tab(id);
                                }
                                Some("tab-clone-channel") => {
                                    s.clone_tab_via_channel(id);
                                }
                                Some("tab-close") => {
                                    s.close_tab(id);
                                }
                                Some("tab-close-others") => {
                                    s.close_other_tabs(id);
                                }
                                _ => {}
                            }
                            tx.instant();
                        },
                    );
                    tx.instant();
                })
                .child(dot)
                .child(
                    text(t.title.clone())
                        .key("tab-title")
                        .font(p.meta())
                        .color(if active { pal.text } else { pal.text_muted }),
                )
                .child(
                    el().key(format!("tab-close-{id}"))
                        .role("button")
                        .label(format!("关闭 {}", t.title))
                        .size(18.0, 18.0)
                        .radius(4.0)
                        .center()
                        .focusable(false)
                        .on_press(move |s: &mut AppState, tx: &mut Tx| {
                            s.close_tab(id);
                            tx.instant();
                        })
                        .child(text("×").font(p.meta()).color(pal.text_muted)),
                ),
        );
    }

    tabs_row = tabs_row.child(
        icon_btn(
            &icons::PLUS,
            "新建连接 (Ctrl+T)",
            IconButtonVariant::GhostMuted,
        )
        .on_press(|s: &mut AppState, tx: &mut Tx| {
            s.open_new_connection();
            tx.instant();
        })
        .build(p.k)
        .key("tab-new"),
    );

    tabs_row = tabs_row.child(
        icon_btn(
            &icons::TERMINAL,
            "新建本地终端",
            IconButtonVariant::GhostMuted,
        )
        .on_press(|s: &mut AppState, tx: &mut Tx| {
            match s.open_local_shell_tab() {
                Ok(_) => {}
                Err(e) => {
                    s.toasts.push(
                        anomaly_rune_ui::Toast::danger("本地终端启动失败").description(e),
                        tx,
                    );
                }
            }
            tx.instant();
        })
        .build(p.k)
        .key("tab-new-local"),
    );

    let sftp_open = s.main.sftp.open;
    let split_on = s.active_tab().map(|t| t.split).unwrap_or(false);
    let right = row()
        .key("tabs-right")
        .h(34.0)
        .gap(4.0)
        .pr(8.0)
        .center_y()
        .child(
            el().key("tab-toggle-sftp")
                .role("button")
                .label("切换 SFTP 面板")
                .h(24.0)
                .px(8.0)
                .radius(5.0)
                .center()
                .fill(if sftp_open {
                    pal.bg_active
                } else {
                    pal.bg_dark.alpha(0.0)
                })
                .border(
                    1.0,
                    if sftp_open {
                        pal.accent.alpha(0.5)
                    } else {
                        pal.border.alpha(0.6)
                    },
                )
                .child(text("SFTP").font(p.meta()).color(if sftp_open {
                    pal.accent
                } else {
                    pal.text_muted
                }))
                .on_press(|s: &mut AppState, tx: &mut Tx| {
                    s.main.sftp.open = !s.main.sftp.open;
                    tx.instant();
                }),
        )
        .child(
            icon_btn(
                &icons::SPLIT,
                "分屏 (切换当前标签分屏)",
                IconButtonVariant::GhostMuted,
            )
            .pressed(split_on)
            .on_press(|s: &mut AppState, tx: &mut Tx| {
                if s.active_tab_mut().is_some() {
                    s.split_active_tab();
                }
                tx.instant();
            })
            .build(p.k)
            .key("tab-toggle-split"),
        );

    col()
        .key("tab-bar")
        .w_full()
        .shrink()
        .fill(pal.bg_dark)
        .child(
            row()
                .key("tab-bar-inner")
                .w_full()
                .h(34.0)
                .center_y()
                .child(tabs_row)
                .child(el().key("tab-bar-spacer").grow(1.0))
                .child(right),
        )
        .child(
            el().key("tab-bar-border")
                .w_full()
                .h(p.hair.max(0.5))
                .fill(hairline_b(&pal))
                .a11y_hidden(),
        )
}

// ---------------------------------------------------------------------------
// TerminalBody (El::grid or EmptyState)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn term_grid_el(
    t: &crate::model::TabState,
    pal: Palette,
    suffix: &str,
    cell_w: f32,
    cell_h: f32,
    blink_on: bool,
    tab_id: TabId,
    right: bool,
) -> El {
    let mut g = grid(t.term.vt.cols(), cell_w, cell_h, t.term.rows.clone())
        .key(format!("terminal-grid{suffix}"))
        .label(format!("terminal screen {}", t.title))
        .focusable(true)
        .keyboard_focus_only()
        .hit()
        .on_drag(move |s: &mut AppState, d: &mut rune::Drag, tx: &mut Tx| {
            handle_terminal_drag(s, d, tx, tab_id, right);
        });
    if t.term.cursor_visible && blink_on {
        g = g
            .grid_caret(t.term.cursor.0, t.term.cursor.1)
            .grid_caret_color(pal.accent);
    }
    g
}

fn term_grid_el_right(
    t: &crate::model::TabState,
    pal: Palette,
    cell_w: f32,
    cell_h: f32,
    blink_on: bool,
    tab_id: TabId,
) -> El {
    let Some(right) = &t.term_right else {
        return el().key("terminal-grid-right-empty").w_full().h_full();
    };
    let mut g = grid(right.vt.cols(), cell_w, cell_h, right.rows.clone())
        .key("terminal-grid-right")
        .label(format!("terminal screen right {}", t.title))
        .focusable(true)
        .keyboard_focus_only()
        .hit()
        .on_drag(move |s: &mut AppState, d: &mut rune::Drag, tx: &mut Tx| {
            handle_terminal_drag(s, d, tx, tab_id, true);
        });
    if right.cursor_visible && blink_on {
        g = g
            .grid_caret(right.cursor.0, right.cursor.1)
            .grid_caret_color(pal.accent);
    }
    g
}

fn cell_at_pointer(s: &AppState, x: f32, y: f32, cols: u16, rows: u16) -> (u16, u16) {
    let cw = s.settings.terminal_cell_w().max(1.0);
    let ch = s.settings.terminal_cell_h().max(1.0);
    let col = ((x.max(0.0) / cw).floor() as i64).clamp(0, (cols as i64 - 1).max(0)) as u16;
    let row = ((y.max(0.0) / ch).floor() as i64).clamp(0, (rows as i64 - 1).max(0)) as u16;
    (col, row)
}

/// Handles wheel input on a pane: passes SGR/X10 wheel reports to apps in mouse mode,
/// otherwise scrolls the history viewport.
fn handle_terminal_wheel(
    s: &mut AppState,
    e: &rune::WheelEvent,
    tx: &mut Tx,
    tab_id: TabId,
    right: bool,
) -> bool {
    let mouse = s.pane_mouse_mode(tab_id, right);
    if mouse.enabled && !e.mods.shift {
        let (cols, rows) = s.pane_size(tab_id, right).unwrap_or((80, 24));
        let (col, row) = cell_at_pointer(s, e.x, e.y, cols, rows);
        let up = e.dy > 0.0 || e.ticks.is_some_and(|t| t > 0.0);
        let button = if up { 64 } else { 65 };
        if s.send_pane_mouse_report(tab_id, right, button, col, row, false) {
            tx.instant();
        }
        return true;
    }
    let delta = wheel_scroll_lines(e, s.settings.terminal_cell_h());
    if s.scroll_pane(tab_id, right, delta) {
        tx.instant();
    }
    true
}

/// Converts a drag gesture on a terminal pane into selection, hyperlink click, or app
/// mouse report. Dragging past the top/bottom edge auto-scrolls history one line per event.
fn handle_terminal_drag(s: &mut AppState, d: &rune::Drag, tx: &mut Tx, tab_id: TabId, right: bool) {
    let cw = s.settings.terminal_cell_w().max(1.0);
    let ch = s.settings.terminal_cell_h().max(1.0);
    let (cols, rows) = s.pane_size(tab_id, right).unwrap_or((80, 24));
    let raw_col = (d.x.max(0.0) / cw).floor().min(u16::MAX as f32) as u16;
    let raw_row = (d.y.max(0.0) / ch).floor().min(u16::MAX as f32) as u16;
    let mouse = s.pane_mouse_mode(tab_id, right);
    let press_shift = d.press_mods.shift;

    match d.phase {
        rune::Phase::Down => {
            let col = raw_col.min(cols.saturating_sub(1));
            let row = raw_row.min(rows.saturating_sub(1));
            if mouse.enabled && !press_shift {
                let button = match tx.button() {
                    rune::PointerButton::Middle => 1,
                    rune::PointerButton::Secondary => 2,
                    _ => 0,
                };
                s.mouse_pressed = Some((tab_id, right, button));
                s.send_pane_mouse_report(tab_id, right, button, col, row, false);
                tx.instant();
                return;
            }
            if (d.press_mods.ctrl || d.press_mods.cmd)
                && d.clicks == 1
                && let Some(uri) = s.pane_hyperlink_at(tab_id, right, row, col)
            {
                if crate::vt::is_safe_hyperlink(&uri) {
                    let _ = tx.open_url(&uri);
                }
                return;
            }
            s.begin_terminal_selection(tab_id, right, row, col, d.clicks);
            tx.instant();
        }
        rune::Phase::Move => {
            if mouse.enabled && !press_shift {
                if mouse.drag || mouse.motion {
                    let col = raw_col.min(cols.saturating_sub(1));
                    let row = raw_row.min(rows.saturating_sub(1));
                    s.send_pane_mouse_report(tab_id, right, 32, col, row, false);
                    tx.instant();
                }
                return;
            }
            let mut scrolled = false;
            let row = if d.y < 0.0 {
                if s.scroll_pane(tab_id, right, 1) {
                    scrolled = true;
                }
                0
            } else if d.y >= d.h {
                if s.scroll_pane(tab_id, right, -1) {
                    scrolled = true;
                }
                rows.saturating_sub(1)
            } else {
                raw_row.min(rows.saturating_sub(1))
            };
            let col = raw_col.min(cols.saturating_sub(1));
            let changed = s.update_terminal_selection(tab_id, right, row, col);
            if changed || scrolled {
                tx.instant();
            }
        }
        rune::Phase::Up => {
            if mouse.enabled && !press_shift {
                let col = raw_col.min(cols.saturating_sub(1));
                let row = raw_row.min(rows.saturating_sub(1));
                let button = match s.mouse_pressed.take() {
                    Some((t, r, b)) if t == tab_id && r == right => b,
                    _ => 0,
                };
                s.send_pane_mouse_report(tab_id, right, button, col, row, true);
                tx.instant();
                return;
            }
            let col = raw_col.min(cols.saturating_sub(1));
            let row = raw_row.min(rows.saturating_sub(1));
            if s.finish_terminal_selection(tab_id, right, row, col) {
                tx.instant();
            }
        }
    }
}

/// Builds the overlay scrollbar thumb/track for a pane (None when there is no history).
fn terminal_scrollbar_el(s: &AppState, tab_id: TabId, right: bool, pal: Palette) -> Option<El> {
    let (offset, history, lines) = s.pane_scroll_info(tab_id, right)?;
    if history == 0 {
        return None;
    }
    let p = (offset as f32 / history as f32).clamp(0.0, 1.0);
    let visible = (lines as f32 / (history + lines as usize) as f32).clamp(0.06, 1.0);
    let center = 1.0 - p;
    const SEGS: usize = 12;
    let mut track = col()
        .key(if right {
            "terminal-scrollbar-right"
        } else {
            "terminal-scrollbar"
        })
        .pin(None, Some(2.0), Some(2.0), Some(2.0))
        .w(6.0)
        .gap(1.0)
        .hit()
        .on_drag(move |s: &mut AppState, d: &mut rune::Drag, tx: &mut Tx| {
            let ratio = if d.h > 0.0 {
                (1.0 - (d.y / d.h).clamp(0.0, 1.0)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            if s.scroll_pane_ratio(tab_id, right, ratio) {
                tx.instant();
            }
        });
    for i in 0..SEGS {
        let c = (i as f32 + 0.5) / SEGS as f32;
        let in_thumb = (c - center).abs() <= visible * 0.5;
        track = track.child(
            el().key(format!("scrollbar-seg-{i}"))
                .w_full()
                .grow(1.0)
                .radius(2.0)
                .fill(if in_thumb {
                    pal.accent.alpha(0.9)
                } else {
                    pal.border.alpha(0.35)
                }),
        );
    }
    Some(track)
}

/// Converts a wheel delta (content-movement points/ticks) into history lines to scroll.
fn wheel_scroll_lines(e: &rune::WheelEvent, cell_h: f32) -> i32 {
    let amount = match e.ticks {
        Some(t) => t,
        None => e.dy / cell_h.max(1.0),
    };
    if amount == 0.0 || !amount.is_finite() {
        0
    } else if amount.abs() < 1.0 {
        amount.signum() as i32
    } else {
        amount.round() as i32
    }
}

/// Builds one terminal pane surface (shared by single pane and both split panes):
/// focus routing, paste, wheel scrolling and the terminal context menu.
fn terminal_surface_el(
    key: &'static str,
    tab_id: TabId,
    right: bool,
    has_sel: bool,
    content: El,
) -> El {
    col()
        .key(key)
        .w_full()
        .h_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .focusable(true)
        .keyboard_focus_only()
        .hit()
        .on_focus_change(move |s: &mut AppState, focused: bool, tx: &mut Tx| {
            s.terminal_focused = focused;
            if focused {
                if let Some(t) = s.main.tabs.iter_mut().find(|t| t.id == tab_id) {
                    t.set_focus_right(right);
                }
                tx.instant();
            }
        })
        .on_key(|s: &mut AppState, ev: &rune::KeyEvent, tx: &mut Tx| {
            super::terminal_key_handler(s, ev, tx)
        })
        .on_paste(move |s: &mut AppState, text: &str, tx: &mut Tx| {
            if let Some(t) = s.main.tabs.iter_mut().find(|t| t.id == tab_id) {
                t.set_focus_right(right);
            }
            s.paste_text_into_tab(tab_id, text);
            tx.instant();
        })
        .on_wheel(move |s: &mut AppState, e: rune::WheelEvent, tx: &mut Tx| {
            handle_terminal_wheel(s, &e, tx, tab_id, right)
        })
        .on_drag(move |s: &mut AppState, d: &mut rune::Drag, tx: &mut Tx| {
            handle_terminal_drag(s, d, tx, tab_id, right);
        })
        .on_secondary_press(move |s: &mut AppState, p: PointerPress, tx: &mut Tx| {
            s.terminal_focused = true;
            s.select_tab(tab_id);
            if let Some(t) = s.main.tabs.iter_mut().find(|t| t.id == tab_id) {
                t.set_focus_right(right);
            }
            for m in &mut s.menus {
                m.close();
            }
            let menu = PopupMenu::new()
                .item(
                    PopupItem::new("term-select-all", "全选")
                        .key_equivalent("ctrl+shift+a".parse().unwrap()),
                )
                .item(
                    PopupItem::new("term-copy", "复制")
                        .enabled(has_sel)
                        .key_equivalent("ctrl+shift+c".parse().unwrap()),
                )
                .item(
                    PopupItem::new("term-paste", "粘贴")
                        .key_equivalent("ctrl+shift+v".parse().unwrap()),
                )
                .separator()
                .item(PopupItem::new("term-clear-selection", "取消选择").enabled(has_sel));
            tx.popup_menu(
                menu,
                (p.x, p.y),
                move |s: &mut AppState, picked: Option<&str>, tx: &mut Tx| {
                    s.open_menu = None;
                    match picked {
                        Some("term-select-all") => {
                            s.select_all_tab(tab_id);
                        }
                        Some("term-copy") => {
                            s.copy_tab_selection(tab_id, tx);
                        }
                        Some("term-paste") => {
                            s.paste_clipboard_into_tab(tab_id, tx);
                        }
                        Some("term-clear-selection") => {
                            s.clear_selection_tab(tab_id);
                        }
                        _ => {}
                    }
                    s.terminal_focused = true;
                    tx.instant();
                },
            );
            tx.instant();
        })
        .child(content)
}

pub fn terminal_body(s: &AppState, p: Paint, pal: Palette) -> El {
    let body = col()
        .key("terminal-body")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .px(12.0)
        .py(8.0)
        .gap(6.0)
        .fill(pal.bg);

    let Some(tab) = s.active_tab() else {
        let shortcut = if cfg!(target_os = "macos") {
            vec!["⌘", "T"]
        } else {
            vec!["Ctrl", "T"]
        };
        let hint: Vec<&str> = shortcut;
        return body.center().child(
            EmptyState::new("no-tabs-empty", &icons::TERMINAL, "还没有连接")
                .description("从左侧双击一台主机发起连接（单击仅选中），或新建一个 SSH 连接。")
                .action(
                    Button::new("新建连接")
                        .tone(ButtonTone::Primary)
                        .key("empty-new-connection")
                        .on_press(|s: &mut AppState, tx: &mut Tx| {
                            s.open_new_connection();
                            tx.instant();
                        })
                        .build(p),
                )
                .hint(&hint)
                .build(p),
        );
    };

    let mut body = body;
    let tab_id = tab.id;
    let banner: Option<(&'static str, &'static str, String)> = match &tab.conn {
        ConnectionStatus::Error(msg) => {
            Some(("terminal-error-callout", "SSH 连接错误", msg.clone()))
        }
        ConnectionStatus::Disconnected => tab
            .term
            .disconnect_reason
            .clone()
            .filter(|_| tab.source_target.is_some())
            .map(|reason| ("terminal-disconnect-callout", "连接已断开", reason)),
        _ => None,
    };
    if let Some((key, title, msg)) = banner {
        let can_reconnect = tab.source_target.is_some() || tab.host_id.is_some();
        let mut banner_row = row()
            .key("terminal-conn-banner")
            .w_full()
            .gap(8.0)
            .items_center()
            .child(
                col()
                    .w(0.0)
                    .grow(1.0)
                    .child(Callout::danger(key, title).description(msg).build(p)),
            );
        if can_reconnect {
            banner_row = banner_row.child(
                Button::new("重新连接")
                    .tone(ButtonTone::Primary)
                    .key("reconnect-tab")
                    .on_press(move |s: &mut AppState, tx: &mut Tx| {
                        if s.reconnect_tab(tab_id) {
                            s.toasts.push(
                                anomaly_rune_ui::Toast::warning("正在重新连接")
                                    .description("将建立新的 SSH 会话，原滚动历史不会保留"),
                                tx,
                            );
                        }
                        tx.instant();
                    })
                    .build(p),
            );
        }
        body = body.child(banner_row);
    }

    if let Some(card) = zmodem_card(s, p, pal) {
        body = body.child(card);
    }

    let blink_on = s.cursor_blink_on();
    let cell_w = s.settings.terminal_cell_w();
    let cell_h = s.settings.terminal_cell_h();
    let left_grid = term_grid_el(tab, pal, "", cell_w, cell_h, blink_on, tab_id, false);
    let left_has_sel = tab.sel_all || tab.term.has_pointer_selection();
    let mut left_content = col()
        .key("terminal-left-content")
        .w_full()
        .h_full()
        .child(left_grid);
    if let Some(sb) = terminal_scrollbar_el(s, tab_id, false, pal) {
        left_content = left_content.child(sb);
    }
    let surface = terminal_surface_el(
        "terminal-surface",
        tab_id,
        false,
        left_has_sel,
        left_content,
    );

    let view_content: El = if tab.split {
        let right_has_sel = tab.sel_all
            || tab
                .term_right
                .as_ref()
                .is_some_and(|t| t.has_pointer_selection());
        let right_grid = term_grid_el_right(tab, pal, cell_w, cell_h, blink_on, tab_id);
        let mut right_content = col()
            .key("terminal-right-content")
            .w_full()
            .h_full()
            .child(right_grid);
        if let Some(sb) = terminal_scrollbar_el(s, tab_id, true, pal) {
            right_content = right_content.child(sb);
        }
        let right_surface = col()
            .key("split-right-surface")
            .w_full()
            .h_full()
            .grow(1.0)
            .min_h(0.0)
            .min_w(0.0)
            .focusable(true)
            .keyboard_focus_only()
            .hit()
            .on_focus_change(move |s: &mut AppState, focused: bool, tx: &mut Tx| {
                s.terminal_focused = focused;
                if focused {
                    if let Some(t) = s.main.tabs.iter_mut().find(|t| t.id == tab_id) {
                        t.set_focus_right(true);
                    }
                    tx.instant();
                }
            })
            .on_key(|s: &mut AppState, ev: &rune::KeyEvent, tx: &mut Tx| {
                super::terminal_key_handler(s, ev, tx)
            })
            .on_paste(move |s: &mut AppState, text: &str, tx: &mut Tx| {
                if let Some(t) = s.main.tabs.iter_mut().find(|t| t.id == tab_id) {
                    t.set_focus_right(true);
                }
                s.paste_text_into_tab(tab_id, text);
                tx.instant();
            })
            .on_wheel(move |s: &mut AppState, e: rune::WheelEvent, tx: &mut Tx| {
                handle_terminal_wheel(s, &e, tx, tab_id, true)
            })
            .on_drag(move |s: &mut AppState, d: &mut rune::Drag, tx: &mut Tx| {
                handle_terminal_drag(s, d, tx, tab_id, true);
            })
            .on_secondary_press(move |s: &mut AppState, p: PointerPress, tx: &mut Tx| {
                s.terminal_focused = true;
                if let Some(t) = s.main.tabs.iter_mut().find(|t| t.id == tab_id) {
                    t.set_focus_right(true);
                }
                for m in &mut s.menus {
                    m.close();
                }
                let menu = PopupMenu::new()
                    .item(
                        PopupItem::new("term-select-all", "全选")
                            .key_equivalent("ctrl+shift+a".parse().unwrap()),
                    )
                    .item(
                        PopupItem::new("term-copy", "复制")
                            .enabled(right_has_sel)
                            .key_equivalent("ctrl+shift+c".parse().unwrap()),
                    )
                    .item(
                        PopupItem::new("term-paste", "粘贴")
                            .key_equivalent("ctrl+shift+v".parse().unwrap()),
                    )
                    .separator()
                    .item(
                        PopupItem::new("term-clear-selection", "取消选择").enabled(right_has_sel),
                    );
                tx.popup_menu(
                    menu,
                    (p.x, p.y),
                    move |s: &mut AppState, picked: Option<&str>, tx: &mut Tx| {
                        s.open_menu = None;
                        match picked {
                            Some("term-select-all") => {
                                s.select_all_tab(tab_id);
                            }
                            Some("term-copy") => {
                                s.copy_tab_selection(tab_id, tx);
                            }
                            Some("term-paste") => {
                                s.paste_clipboard_into_tab(tab_id, tx);
                            }
                            Some("term-clear-selection") => {
                                s.clear_selection_tab(tab_id);
                            }
                            _ => {}
                        }
                        s.terminal_focused = true;
                        tx.instant();
                    },
                );
                tx.instant();
            })
            .child(right_content);

        row()
            .key("terminal-split-row")
            .w_full()
            .h_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(8.0)
            .child(
                col()
                    .key("split-left")
                    .w_full()
                    .h_full()
                    .grow(1.0)
                    .w(0.0)
                    .on_layout_tx(move |s: &mut AppState, rect: [f32; 4], tx: &mut Tx| {
                        let cols = (rect[2] / s.settings.terminal_cell_w()).floor() as i32;
                        let lines = (rect[3] / s.settings.terminal_cell_h()).floor() as i32;
                        if cols >= 20
                            && lines >= 5
                            && s.apply_split_pane_cells(tab_id, false, cols as u16, lines as u16)
                        {
                            tx.instant();
                        }
                    })
                    .child(surface),
            )
            .child(
                col()
                    .key("split-right")
                    .w_full()
                    .h_full()
                    .grow(1.0)
                    .w(0.0)
                    .border_sides([0.0, 0.0, 0.0, 1.0], pal.border)
                    .pl(8.0)
                    .on_layout_tx(move |s: &mut AppState, rect: [f32; 4], tx: &mut Tx| {
                        let cols = (rect[2] / s.settings.terminal_cell_w()).floor() as i32;
                        let lines = (rect[3] / s.settings.terminal_cell_h()).floor() as i32;
                        if cols >= 20
                            && lines >= 5
                            && s.apply_split_pane_cells(tab_id, true, cols as u16, lines as u16)
                        {
                            tx.instant();
                        }
                    })
                    .child(right_surface),
            )
    } else {
        surface
    };

    body.child(
        col()
            .key("terminal-viewport")
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .items_start()
            .on_layout_tx(|s: &mut AppState, rect: [f32; 4], tx: &mut Tx| {
                let cols = (rect[2] / s.settings.terminal_cell_w()).floor() as i32;
                let lines = (rect[3] / s.settings.terminal_cell_h()).floor() as i32;
                if s.active_tab().is_some_and(|t| t.split) {
                    // Split panes measure themselves; keep the full viewport size for
                    // restoring the left pane when the split is closed.
                    if cols >= 20 && lines >= 5 {
                        s.term_viewport_cells = (cols as u16, lines as u16);
                    }
                    return;
                }
                if cols >= 20 && lines >= 5 && s.apply_viewport_cells(cols as u16, lines as u16) {
                    tx.instant();
                }
            })
            .child(view_content),
    )
}

// ---------------------------------------------------------------------------
// ZMODEM transfer card (independent UI state, above terminal-surface)
// ---------------------------------------------------------------------------

fn zmodem_card(s: &AppState, p: Paint, pal: Palette) -> Option<El> {
    let tab = s.active_tab()?;
    let has_notice = tab.zmodem_notice.is_some();
    if matches!(tab.zmodem, ZmodemState::Idle) && !has_notice {
        return None;
    }

    let state_text = match &tab.zmodem {
        ZmodemState::Idle => "已完成",
        ZmodemState::Offering => "等待开始",
        ZmodemState::Transferring { .. } => "传输中",
        ZmodemState::Finishing => "收尾中",
        ZmodemState::Error(_) => "失败",
    };
    let accent = match &tab.zmodem {
        ZmodemState::Error(_) => pal.error,
        ZmodemState::Idle => pal.success,
        _ => pal.accent,
    };

    let mut root = col()
        .key("zmodem-panel")
        .w_full()
        .shrink()
        .fill(pal.bg_dark)
        .border_sides([1.0, 1.0, 1.0, 1.0], hairline_b(&pal))
        .radius(6.0)
        .px(12.0)
        .py(8.0)
        .gap(6.0);

    let mut header = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(text("ZMODEM").font(p.strong()).color(pal.text));
    header = header.child(text(state_text).font(p.meta()).color(accent));
    header = header.child(el().key("zmodem-header-spacer").grow(1.0));

    if tab.zmodem.is_busy() {
        header = header.child(
            Button::new("取消")
                .size(ButtonSize::Small)
                .tone(ButtonTone::GhostMuted)
                .key("zmodem-cancel")
                .on_press(|s: &mut AppState, tx: &mut Tx| {
                    s.zmodem_cancel();
                    tx.instant();
                })
                .build(p),
        );
    } else {
        header = header.child(
            Button::new("关闭")
                .size(ButtonSize::Small)
                .tone(ButtonTone::GhostMuted)
                .key("zmodem-dismiss")
                .on_press(|s: &mut AppState, tx: &mut Tx| {
                    s.zmodem_dismiss();
                    tx.instant();
                })
                .build(p),
        );
    }
    root = root.child(header);

    match &tab.zmodem {
        ZmodemState::Offering => {
            root = root.child(
                text(&tab.zmodem_detail)
                    .key("zmodem-detail")
                    .font(p.meta())
                    .color(pal.text_muted),
            );
            root = root.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        el().key("zmodem-upload-input-wrap").grow(1.0).child(
                            TextInput::new(&s.main.sftp.zmodem_upload_edit)
                                .label("本地文件路径（ZMODEM 上传用）")
                                .placeholder("本地文件路径（远端 rz 上传用）")
                                .width(None)
                                .on_edit(|s: &mut AppState| &mut s.main.sftp.zmodem_upload_edit)
                                .build(p.k)
                                .key("zmodem-upload-path"),
                        ),
                    )
                    .child(
                        Button::new("发送文件")
                            .size(ButtonSize::Small)
                            .tone(ButtonTone::Primary)
                            .key("zmodem-send-btn")
                            .on_press(|s: &mut AppState, tx: &mut Tx| {
                                s.zmodem_send_from_edit();
                                tx.instant();
                            })
                            .build(p),
                    ),
            );
        }
        ZmodemState::Transferring { name, progress } => {
            let segs = 24usize;
            let prog = progress.clamp(0.0, 1.0);
            let filled = (prog * segs as f32).round() as usize;
            let mut bar = row()
                .key("zmodem-progress-bar")
                .w_full()
                .h(4.0)
                .gap(0.0)
                .radius(2.0);
            for i in 0..segs {
                let seg = el().key(format!("zmodem-seg-{i}")).w(0.0).grow(1.0).h(4.0);
                let seg = if i < filled {
                    seg.fill(theme::mix(
                        pal.accent,
                        pal.cyan,
                        i as f32 / (segs - 1) as f32,
                    ))
                } else {
                    seg.fill(pal.bg_active)
                };
                bar = bar.child(seg);
            }
            root = root
                .child(
                    row()
                        .w_full()
                        .gap(10.0)
                        .center_y()
                        .child(
                            text(name.clone())
                                .key("zmodem-file-name")
                                .font(p.meta())
                                .color(pal.text)
                                .grow(1.0)
                                .truncate(),
                        )
                        .child(
                            text(tab.zmodem_speed.clone())
                                .key("zmodem-speed")
                                .font(p.meta())
                                .color(pal.text_muted),
                        )
                        .child(
                            text(format!("{:.1}%", prog * 100.0))
                                .key("zmodem-progress-pct")
                                .font(p.meta())
                                .color(pal.accent),
                        ),
                )
                .child(bar)
                .child(
                    text(&tab.zmodem_detail)
                        .key("zmodem-detail")
                        .font(TextStyle::new(10.0, 400.0))
                        .color(pal.text_muted),
                );
        }
        ZmodemState::Finishing => {
            root = root.child(
                text(&tab.zmodem_detail)
                    .key("zmodem-detail")
                    .font(p.meta())
                    .color(pal.text_muted),
            );
        }
        ZmodemState::Error(e) => {
            root = root.child(
                text(e.clone())
                    .key("zmodem-error")
                    .font(p.meta())
                    .color(pal.error),
            );
        }
        ZmodemState::Idle => {
            if let Some(notice) = &tab.zmodem_notice {
                root = root.child(
                    text(notice.clone())
                        .key("zmodem-notice")
                        .font(p.meta())
                        .color(pal.text),
                );
            }
        }
    }

    Some(root)
}

// ---------------------------------------------------------------------------
// SftpPanel (280px, collapsible)
// ---------------------------------------------------------------------------

fn transfer_item(t: &TransferState, pal: Palette) -> El {
    // El has no public horizontal fill-gradient setter at this rev, so render an
    // accent->cyan gradient track from 24 interpolated color segments clipped by progress.
    let id = t.id;
    let segs = 24usize;
    let filled = ((t.progress.clamp(0.0, 1.0)) * segs as f32).round() as usize;
    let mut bar = row()
        .key("progress-bar")
        .w_full()
        .h(4.0)
        .gap(0.0)
        .radius(2.0);
    for i in 0..segs {
        let c = match t.status {
            TransferStatus::Failed(_) => pal.error,
            _ => theme::mix(pal.accent, pal.cyan, i as f32 / (segs - 1) as f32),
        };
        let seg = el()
            .key(format!("seg-{i}"))
            .w(0.0)
            .grow(1.0)
            .h(4.0)
            .fill(if i < filled { c } else { pal.bg_hover });
        bar = bar.child(seg);
    }

    let status_text = match &t.status {
        TransferStatus::Queued => "排队中".to_string(),
        TransferStatus::Running => {
            if t.speed.is_empty() {
                t.eta.clone()
            } else {
                format!("{} · {}", t.speed, t.eta)
            }
        }
        TransferStatus::Done => "已完成".to_string(),
        TransferStatus::Cancelled => "已取消".to_string(),
        TransferStatus::Failed(_) => "传输失败".to_string(),
    };
    let status_color = match t.status {
        TransferStatus::Done => pal.success,
        TransferStatus::Failed(_) => pal.error,
        _ => pal.text_muted,
    };

    col()
        .key(format!("transfer-item-{id}"))
        .w_full()
        .px(10.0)
        .py(6.0)
        .gap(4.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], pal.border.alpha(0.5))
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(
                    text(t.name.clone())
                        .key("transfer-name")
                        .font(TextStyle::new(12.0, 500.0))
                        .color(pal.text)
                        .truncate(),
                )
                .child(
                    el().key(format!("transfer-cancel-{id}"))
                        .role("button")
                        .label(format!("取消传输 {}", t.name))
                        .size(18.0, 18.0)
                        .center()
                        .focusable(false)
                        .on_press(move |s: &mut AppState, tx: &mut Tx| {
                            s.cancel_transfer(id);
                            tx.instant();
                        })
                        .child(
                            text("×")
                                .font(TextStyle::new(11.0, 500.0))
                                .color(pal.text_muted),
                        ),
                ),
        )
        .child(bar)
        .child(
            row()
                .w_full()
                .justify_between()
                .child(
                    text(format!("{:.0}%", t.progress * 100.0))
                        .font(TextStyle::new(10.0, 400.0))
                        .color(pal.text_muted),
                )
                .child(
                    text(status_text)
                        .font(TextStyle::new(10.0, 400.0))
                        .color(status_color),
                ),
        )
}

fn sftp_file_row(
    i: usize,
    f: &crate::model::FileEntry,
    selected: bool,
    p: Paint,
    pal: Palette,
) -> El {
    let is_dir = f.kind == FileKind::Dir;
    let name = if is_dir {
        format!("{}/", f.name)
    } else {
        f.name.clone()
    };
    let glyph = if is_dir {
        &icons::FOLDER
    } else {
        &icons::FILE_DOCUMENT
    };
    let icon_color = if is_dir { pal.accent } else { pal.text_muted };
    row()
        .key(format!("file-item-{i}"))
        .role("button")
        .label(f.name.clone())
        .w_full()
        .h(28.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .fill(if selected {
            pal.bg_active
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut AppState, tx: &mut Tx| {
            let mods = tx.mods();
            let multi = mods.ctrl || mods.cmd || mods.shift;
            s.sftp_click_entry(i, multi);
            tx.instant();
        })
        .on_secondary_press(move |s: &mut AppState, p: PointerPress, tx: &mut Tx| {
            if let Some(tab) = s.active_tab()
                && !tab.sftp.selected.contains(&i)
            {
                s.sftp_select(i);
            }
            for m in &mut s.menus {
                m.close();
            }
            let menu = PopupMenu::new()
                .item(PopupItem::new("sftp-file-download", "下载"))
                .item(PopupItem::new("sftp-file-rename", "重命名"))
                .item(PopupItem::new("sftp-file-move", "移动到…"))
                .item(PopupItem::new("sftp-file-chmod", "修改权限…"))
                .separator()
                .item(PopupItem::new("sftp-file-delete", "删除").destructive(true));
            tx.popup_menu(
                menu,
                (p.x, p.y),
                |s: &mut AppState, picked: Option<&str>, tx: &mut Tx| {
                    s.open_menu = None;
                    match picked {
                        Some("sftp-file-download") => s.sftp_download_selected(),
                        Some("sftp-file-rename") => s.sftp_request_rename(),
                        Some("sftp-file-move") => s.sftp_request_move(),
                        Some("sftp-file-chmod") => s.sftp_request_chmod(),
                        Some("sftp-file-delete") => s.sftp_delete_selected(),
                        _ => {}
                    }
                    tx.instant();
                },
            );
            tx.instant();
        })
        .child(icon(glyph, 13.0).color(icon_color))
        .child(
            text(name)
                .font(p.meta())
                .color(pal.text)
                .grow(1.0)
                .truncate(),
        )
        .child(text(f.meta.clone()).font(p.meta()).color(pal.text_muted))
}

pub fn sftp_panel(s: &AppState, p: Paint, pal: Palette) -> El {
    let active = s.active_tab();
    let zm_busy = active.is_some_and(|t| t.zmodem.is_busy());

    let mut files_col = col()
        .key("sftp-file-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .py(6.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    let ready = active.is_some_and(|t| t.sftp.ready);
    let has_sftp_selection = active.is_some_and(|t| !t.sftp.selected.is_empty());
    if let Some(tab) = active.filter(|t| t.sftp.ready) {
        if let Some(err) = &tab.sftp.error {
            files_col = files_col.child(
                text(err.clone())
                    .key("sftp-error")
                    .font(TextStyle::new(10.0, 400.0))
                    .color(pal.error)
                    .px(10.0)
                    .py(2.0)
                    .truncate(),
            );
        }
        if tab.sftp.cwd != "/" && !tab.sftp.cwd.is_empty() {
            files_col = files_col.child(
                row()
                    .key("sftp-file-up")
                    .role("button")
                    .label("上一级目录")
                    .w_full()
                    .h(26.0)
                    .px(10.0)
                    .gap(6.0)
                    .center_y()
                    .on_press(|s: &mut AppState, tx: &mut Tx| {
                        s.sftp_up();
                        tx.instant();
                    })
                    .child(icon(&icons::ARROW_UP, 12.0).color(pal.text_muted))
                    .child(text("../").font(p.meta()).color(pal.text_muted)),
            );
        }
        for (i, f) in tab.sftp.files.iter().enumerate() {
            let selected = tab.sftp.selected.contains(&i);
            files_col = files_col.child(sftp_file_row(i, f, selected, p, pal));
        }
        if tab.sftp.files.is_empty() && !tab.sftp.loading {
            files_col = files_col.child(
                text("空目录")
                    .key("sftp-dir-empty")
                    .font(p.meta())
                    .color(pal.text_muted)
                    .px(10.0)
                    .py(8.0),
            );
        }
    } else {
        let (title, desc) = match active {
            None => (
                "SFTP 未连接",
                "先连接一台主机，SFTP 子系统会自动挂载".to_string(),
            ),
            Some(tab) => {
                if let Some(err) = &tab.sftp.error {
                    ("SFTP 未连接", err.clone())
                } else {
                    ("SFTP 未连接", "SFTP 子系统正在后台初始化…".to_string())
                }
            }
        };
        files_col = files_col.center().child(
            EmptyState::new("sftp-empty", &icons::FOLDER, title)
                .description(desc)
                .build(p),
        );
    }

    let mut breadcrumb = row()
        .key("sftp-breadcrumb")
        .h(28.0)
        .px(10.0)
        .gap(4.0)
        .center_y();
    if ready {
        let crumbs = sftp_breadcrumbs(&active.unwrap().sftp.cwd);
        let last = crumbs.len().saturating_sub(1);
        for (i, (label, full_path)) in crumbs.into_iter().enumerate() {
            if i > 0 {
                breadcrumb = breadcrumb.child(text("/").font(p.meta()).color(pal.text_muted));
            }
            let crumb_label = if i == 0 {
                "根".to_string()
            } else {
                label.clone()
            };
            let ink = if i == last { pal.text } else { pal.accent };
            breadcrumb = breadcrumb.child(
                el().key(format!("sftp-crumb-{i}"))
                    .role("button")
                    .label(label)
                    .px(3.0)
                    .focusable(false)
                    .on_press(move |s: &mut AppState, tx: &mut Tx| {
                        s.sftp_go_to(full_path.clone());
                        tx.instant();
                    })
                    .child(text(crumb_label).font(p.meta()).color(ink)),
            );
        }
    } else {
        breadcrumb = breadcrumb.child(text("—").font(p.meta()).color(pal.text_muted));
    }

    let tab_transfers: Vec<&TransferState> = s
        .main
        .transfers
        .iter()
        .filter(|t| Some(t.tab_id) == s.main.active_tab)
        .collect();
    let mut queue = col().key("transfer-queue").w_full().shrink_by(0.0);
    if !tab_transfers.is_empty() {
        queue = queue.child(
            text("传输队列")
                .font(p.label())
                .color(pal.text_muted)
                .px(10.0)
                .pt(8.0)
                .pb(4.0),
        );
        for t in tab_transfers {
            queue = queue.child(transfer_item(t, pal));
        }
    }

    col()
        .key("sftp-panel")
        .w(280.0)
        .h_full()
        .shrink()
        .fill(pal.bg_dark)
        .border_sides([0.0, 0.0, 0.0, 1.0], hairline_b(&pal))
        .child(
            row()
                .key("sftp-header")
                .w_full()
                .h(36.0)
                .px(12.0)
                .center_y()
                .justify_between()
                .child(
                    text("SFTP")
                        .key("sftp-title")
                        .font(p.strong())
                        .color(pal.text),
                )
                .child(
                    icon_btn(
                        &icons::CLOSE_SMALL,
                        "关闭 SFTP 面板",
                        IconButtonVariant::GhostMuted,
                    )
                    .on_press(|s: &mut AppState, tx: &mut Tx| {
                        s.main.sftp.open = false;
                        tx.instant();
                    })
                    .build(p.k)
                    .key("sftp-close"),
                ),
        )
        .child(breadcrumb)
        .child(
            row()
                .key("sftp-toolbar")
                .w_full()
                .px(8.0)
                .py(4.0)
                .gap(4.0)
                .child(
                    Button::new("上传")
                        .size(ButtonSize::Small)
                        .tone(ButtonTone::GhostMuted)
                        .disabled(zm_busy)
                        .key("sftp-upload")
                        .on_press(|s: &mut AppState, tx: &mut Tx| {
                            s.sftp_upload_from_edit();
                            tx.instant();
                        })
                        .build(p),
                )
                .child(
                    Button::new("下载")
                        .size(ButtonSize::Small)
                        .tone(ButtonTone::GhostMuted)
                        .disabled(zm_busy)
                        .key("sftp-download")
                        .on_press(|s: &mut AppState, tx: &mut Tx| {
                            s.sftp_download_selected();
                            tx.instant();
                        })
                        .build(p),
                )
                .child(
                    Button::new("刷新")
                        .size(ButtonSize::Small)
                        .tone(ButtonTone::GhostMuted)
                        .key("sftp-refresh")
                        .on_press(|s: &mut AppState, tx: &mut Tx| {
                            s.sftp_refresh();
                            tx.instant();
                        })
                        .build(p),
                ),
        )
        .child(
            row()
                .key("sftp-toolbar-ops")
                .w_full()
                .px(8.0)
                .pb(4.0)
                .gap(4.0)
                .child(
                    Button::new("新建文件夹")
                        .size(ButtonSize::Small)
                        .tone(ButtonTone::GhostMuted)
                        .disabled(!ready)
                        .key("sftp-mkdir")
                        .on_press(|s: &mut AppState, tx: &mut Tx| {
                            s.sftp_request_mkdir();
                            tx.instant();
                        })
                        .build(p),
                )
                .child(
                    Button::new("删除所选")
                        .size(ButtonSize::Small)
                        .tone(ButtonTone::GhostMuted)
                        .disabled(!ready || !has_sftp_selection)
                        .key("sftp-delete")
                        .on_press(|s: &mut AppState, tx: &mut Tx| {
                            s.sftp_delete_selected();
                            tx.instant();
                        })
                        .build(p),
                ),
        )
        .child(
            el().key("sftp-upload-input-wrap")
                .w_full()
                .px(8.0)
                .py(2.0)
                .child(
                    TextInput::new(&s.main.sftp.upload_edit)
                        .label("本地文件路径（上传用）")
                        .placeholder("本地文件路径（上传用）")
                        .width(None)
                        .on_edit(|s: &mut AppState| &mut s.main.sftp.upload_edit)
                        .build(p.k)
                        .key("sftp-upload-path"),
                ),
        )
        .child(files_col)
        .child(queue)
}

// ---------------------------------------------------------------------------
// StatusBar (24px, read-only derived from state)
// ---------------------------------------------------------------------------

pub fn status_bar(s: &AppState, p: Paint, pal: Palette) -> El {
    let (conn_label, conn_color, size_str, user_host) = match s.active_tab() {
        Some(t) => {
            let c = match &t.conn {
                ConnectionStatus::Connected => ("已连接", pal.success),
                ConnectionStatus::Connecting => ("连接中…", pal.warning),
                ConnectionStatus::Disconnected => ("未连接", pal.text_muted),
                ConnectionStatus::Error(_) => ("连接错误", pal.error),
            };
            (
                c.0.to_string(),
                c.1,
                format!("{}×{}", t.cols, t.lines),
                t.username_host.clone(),
            )
        }
        None => (
            "未连接".to_string(),
            pal.text_muted,
            "0×0".into(),
            "—".into(),
        ),
    };

    let zm_label = match s
        .active_tab()
        .map(|t| &t.zmodem)
        .unwrap_or(&ZmodemState::Idle)
    {
        ZmodemState::Idle => "ZMODEM: 空闲".to_string(),
        ZmodemState::Offering => "ZMODEM: 提议中…".to_string(),
        ZmodemState::Transferring { name, progress } => {
            format!("ZMODEM: {} {:.0}%", name, progress * 100.0)
        }
        ZmodemState::Finishing => "ZMODEM: 完成中".to_string(),
        ZmodemState::Error(e) => format!("ZMODEM 错误: {e}"),
    };
    let transfer_count = s.main.transfers.len();

    let item = |txt: String, key: &str, color: Color| {
        text(txt)
            .key(key.to_string())
            .font(p.meta())
            .color(color)
            .px(6.0)
    };

    col()
        .key("status-bar")
        .w_full()
        .shrink()
        .fill(pal.bg_dark)
        .child(
            el().key("status-bar-top-border")
                .w_full()
                .h(p.hair.max(0.5))
                .fill(hairline_b(&pal))
                .a11y_hidden(),
        )
        .child(
            row()
                .key("status-bar-row")
                .w_full()
                .h(24.0)
                .px(8.0)
                .gap(10.0)
                .center_y()
                .child(
                    row()
                        .key("status-conn-pill")
                        .gap(5.0)
                        .center_y()
                        .child(el().size(6.0, 6.0).radius(3.0).fill(conn_color))
                        .child(item(conn_label, "status-connection", conn_color)),
                )
                .child(item(user_host.clone(), "status-user-host", pal.text))
                .child(item(size_str, "status-size", pal.text_muted))
                .child(item("UTF-8".into(), "status-encoding", pal.text_muted))
                .child(item(
                    "SSH-2.0 · russh".into(),
                    "status-ssh-version",
                    pal.text_muted,
                ))
                .child(el().key("status-spacer").grow(1.0))
                .child(item(zm_label, "status-zmodem", pal.text_muted))
                .child(item(
                    format!("SFTP 传输: {transfer_count}"),
                    "status-sftp-count",
                    pal.text_muted,
                )),
        )
}
