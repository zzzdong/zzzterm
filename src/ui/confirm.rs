//! Confirmation modal for destructive or overwrite actions (SFTP delete/overwrite).

use anomaly_rune_ui::{
    Button, ButtonTone, ModalPanel, ModalSheet, ModalWidth, Paint, ScrimBounds,
};
use rune::{El, Tx, col, text};
use rune_theme_opencode::icons;

use crate::model::AppState;
use crate::theme::Palette;

pub fn mount(s: &AppState, p: Paint, pal: Palette, layer: &mut Vec<El>) {
    let Some(dialog) = s.confirm.as_ref() else {
        return;
    };
    let body = col()
        .key("confirm-body")
        .w_full()
        .gap(8.0)
        .child(
            text(dialog.message.clone())
                .key("confirm-message")
                .font(p.row_title())
                .color(pal.text),
        );

    let cancel = Button::new("取消")
        .key("confirm-cancel")
        .on_press(|s: &mut AppState, tx: &mut Tx| {
            s.cancel_confirm();
            tx.instant();
        })
        .build(p);
    let confirm = Button::new(dialog.confirm_label.clone())
        .tone(ButtonTone::Primary)
        .key("confirm-ok")
        .on_press(|s: &mut AppState, tx: &mut Tx| {
            s.accept_confirm();
            tx.instant();
        })
        .build(p);

    let panel = ModalPanel::new("confirm-panel", dialog.title.clone(), ModalWidth::Narrow)
        .icon(&icons::INFO, anomaly_rune_ui::Tone::Warning)
        .body(body)
        .button(cancel)
        .button(confirm)
        .close_button(|s: &mut AppState| s.cancel_confirm())
        .build(p)
        .max_w(460.0);

    ModalSheet::new("confirm-sheet", panel)
        .bounds(ScrimBounds::Window)
        .click_outside(false)
        .on_close(|s: &mut AppState| s.cancel_confirm())
        .mount(p, layer);
}
