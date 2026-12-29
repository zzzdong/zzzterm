//! Known-hosts management modal: list saved host keys and delete entries.

use anomaly_rune_ui::{
    Button, ButtonSize, ButtonTone, ModalPanel, ModalSheet, ModalWidth, Paint, ScrimBounds, Toast,
};
use rune::{El, Tx, col, row, text};
use rune_theme_opencode::icons;

use crate::known_hosts::KnownHosts;
use crate::model::AppState;
use crate::theme::Palette;

pub fn mount(s: &AppState, p: Paint, pal: Palette, layer: &mut Vec<El>) {
    if !s.known_hosts_open {
        return;
    }
    let entries = KnownHosts::default_store().list();
    let mut list = col().key("known-hosts-list").w_full().gap(6.0);
    if entries.is_empty() {
        list = list.child(
            text("尚未保存任何主机密钥")
                .key("known-hosts-empty")
                .font(p.meta())
                .color(pal.text_muted),
        );
    } else {
        for (idx, entry) in entries.iter().enumerate() {
            let pattern = entry.pattern.clone();
            let key_type = entry.key_type.clone();
            let base64_key = entry.base64_key.clone();
            list = list.child(
                row()
                    .key(format!("known-host-row-{idx}"))
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        col()
                            .w(0.0)
                            .grow(1.0)
                            .gap(2.0)
                            .child(
                                text(entry.pattern.clone())
                                    .font(p.row_title())
                                    .color(pal.text),
                            )
                            .child(
                                text(format!("{} · {}", entry.key_type, entry.fingerprint))
                                    .font(p.meta())
                                    .color(pal.text_muted),
                            ),
                    )
                    .child(
                        Button::new("删除")
                            .size(ButtonSize::Small)
                            .tone(ButtonTone::Danger)
                            .key(format!("known-host-delete-{idx}"))
                            .on_press(move |s: &mut AppState, tx: &mut Tx| {
                                let store = KnownHosts::default_store();
                                match store.remove(&pattern, &key_type, &base64_key) {
                                    Ok(_) => {
                                        s.toasts.push(
                                            Toast::success("已删除主机密钥")
                                                .description(pattern.clone()),
                                            tx,
                                        );
                                    }
                                    Err(e) => {
                                        s.toasts.push(
                                            Toast::danger("删除主机密钥失败").description(e),
                                            tx,
                                        );
                                    }
                                }
                                tx.instant();
                            })
                            .build(p),
                    ),
            );
        }
    }
    let body = col()
        .key("known-hosts-body")
        .w_full()
        .h(320.0)
        .gap(8.0)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .child(list);

    let close = Button::new("关闭")
        .tone(ButtonTone::Primary)
        .key("known-hosts-close")
        .on_press(|s: &mut AppState, tx: &mut Tx| {
            s.known_hosts_open = false;
            tx.instant();
        })
        .build(p);

    let panel = ModalPanel::new(
        "known-hosts-panel",
        "已知主机密钥 (known_hosts)",
        ModalWidth::Medium,
    )
    .icon(&icons::SERVER, anomaly_rune_ui::Tone::Accent)
    .body(body)
    .button(close)
    .build(p)
    .max_w(560.0);

    ModalSheet::new("known-hosts-sheet", panel)
        .bounds(ScrimBounds::Window)
        .click_outside(false)
        .on_close(|s: &mut AppState| {
            s.known_hosts_open = false;
        })
        .mount(p, layer);
}
