//! Small single-line modal prompt used for folder creation / rename.

use anomaly_rune_ui::{
    Button, ButtonTone, ModalPanel, ModalSheet, ModalWidth, Paint, ScrimBounds, field_error,
};
use rune::{El, Key, Tx, col};
use rune_kit::TextInput;
use rune_theme_opencode::icons;

use crate::model::AppState;
use crate::theme::Palette;

pub fn mount(s: &AppState, p: Paint, pal: Palette, layer: &mut Vec<El>) {
    let Some(prompt) = s.prompt.as_ref() else {
        return;
    };

    let input = TextInput::new(&prompt.edit)
        .placeholder(prompt.placeholder.clone())
        .label(prompt.title.clone())
        .width(None)
        .invalid(prompt.error.is_some())
        .on_edit(|s: &mut AppState| {
            let prompt = s.prompt.as_mut().expect("prompt open");
            prompt.error = None;
            &mut prompt.edit
        })
        .on_key_preview(
            |s: &mut AppState, ev: &rune::KeyEvent, tx: &mut Tx| match ev.key {
                Key::Enter => {
                    s.confirm_prompt();
                    tx.instant();
                    true
                }
                Key::Escape => {
                    s.cancel_prompt();
                    tx.instant();
                    true
                }
                _ => false,
            },
        )
        .build(p.k)
        .key("prompt-input");

    let body = col()
        .key("prompt-body")
        .w_full()
        .gap(8.0)
        .child(input)
        .child(field_error(p, "prompt-error", prompt.error.as_deref()));

    let cancel = Button::new("取消")
        .key("prompt-cancel")
        .on_press(|s: &mut AppState, tx: &mut Tx| {
            s.cancel_prompt();
            tx.instant();
        })
        .build(p);

    let confirm = Button::new("确定")
        .tone(ButtonTone::Primary)
        .key("prompt-confirm")
        .on_press(|s: &mut AppState, tx: &mut Tx| {
            s.confirm_prompt();
            tx.instant();
        })
        .build(p);

    let title = prompt.title.clone();
    let panel = ModalPanel::new("prompt-panel", title, ModalWidth::Narrow)
        .icon(&icons::FOLDER, anomaly_rune_ui::Tone::Accent)
        .body(body)
        .button(cancel)
        .button(confirm)
        .close_button(|s: &mut AppState| s.cancel_prompt())
        .build(p)
        .max_w(420.0);

    ModalSheet::new("prompt-sheet", panel)
        .bounds(ScrimBounds::Window)
        .click_outside(false)
        .on_close(|s: &mut AppState| s.cancel_prompt())
        .mount(p, layer);

    let _ = pal;
}
