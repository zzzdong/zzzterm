//! Headless 200x60 `El::grid` benchmark: plain ASCII scrolling vs mixed ASCII + wide/pinned
//! cells scrolling, measuring `Runtime::frame` CPU times (view + layout + paint build).

use std::rc::Rc;
use std::time::{Duration, Instant};

use rune::{Color, Cx, El, Env, GridRow, Runtime, Span, TextStyle, col, grid};

const COLS: u16 = 200;
const ROWS: usize = 60;
const CELL_W: f32 = 8.4;
const CELL_H: f32 = 19.0;
const W: f32 = COLS as f32 * CELL_W + 16.0;
const H: f32 = ROWS as f32 * CELL_H + 16.0;

struct Screen {
    rows: Vec<Rc<GridRow>>,
}

fn view(s: &Screen, _: &mut Cx<Screen>) -> El {
    col().w_full().h_full().child(
        grid(COLS, CELL_W, CELL_H, s.rows.clone())
            .w(COLS as f32 * CELL_W)
            .h(ROWS as f32 * CELL_H),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Ascii,
    MixedFewPinned,
    MixedManyPinned,
}

fn build_row(mode: Mode, row_idx: usize, tick: usize) -> Rc<GridRow> {
    let style = TextStyle::new(14.0, 400.0).lh(CELL_H).mono();
    let fg = Color {
        r: 0.85,
        g: 0.88,
        b: 0.9,
        a: 1.0,
    };
    let red = Color {
        r: 0.95,
        g: 0.35,
        b: 0.3,
        a: 1.0,
    };

    // 200 columns worth of base characters (narrow ASCII line; pinned cells replace slices).
    let mut line = String::with_capacity(COLS as usize);
    for c in 0..COLS as usize {
        let ch = b'a' + ((c + row_idx + tick) % 26) as u8;
        line.push(ch as char);
    }

    let mut spans = vec![Span::new(0, 12).color(red)];
    let mut row = GridRow::new(line, std::mem::take(&mut spans), style).color(fg);

    match mode {
        Mode::Ascii => {}
        Mode::MixedFewPinned => {
            // A couple of wide CJK cells + one icon glyph per row.
            row = row
                .cell(30, 2, "中", style, fg)
                .cell(80, 2, "文", style, fg)
                .cell(120, 2, "界", style, fg);
        }
        Mode::MixedManyPinned => {
            // Scatter wide CJK, emoji, and icon glyphs across every row (heavy pinning).
            let samples = ["中", "文", "🚀", "界", "é", "", "終", "端", "✓", "★"];
            for (i, ch) in samples.iter().enumerate() {
                let col = (10 + i * 19 + (row_idx % 7)) as u16;
                let w = if ch.len() > 1 && !ch.is_ascii() { 2 } else { 1 };
                row = row.cell(col.min(COLS - 2), w, *ch, style, fg);
            }
        }
    }

    if row_idx.is_multiple_of(3) {
        row = row.fill(
            0,
            10,
            Color {
                r: 0.2,
                g: 0.25,
                b: 0.35,
                a: 1.0,
            },
        );
    }
    Rc::new(row)
}

fn run_case(label: &str, mode: Mode, scroll_every_frame: bool, frames: usize) {
    let rows: Vec<Rc<GridRow>> = (0..ROWS).map(|r| build_row(mode, r, 0)).collect();
    let mut rt = Runtime::new(Screen { rows }, view, (W, H), Env::new(true, 1.0));
    for t in 0..12 {
        if scroll_every_frame {
            let tick = t;
            rt.update(|s, _| {
                s.rows = (0..ROWS).map(|r| build_row(mode, r + tick, tick)).collect();
            });
        }
        rt.frame(1.0 / 60.0);
    }

    let mut times = Vec::with_capacity(frames);
    for t in 0..frames {
        let start = Instant::now();
        if scroll_every_frame {
            let tick = t + 100;
            rt.update(|s, _| {
                s.rows = (0..ROWS).map(|r| build_row(mode, r + tick, tick)).collect();
            });
        } else {
            let tick = t + 100;
            rt.update(|s, _| {
                s.rows[5] = build_row(mode, 5 + tick, tick);
            });
        }
        rt.frame(1.0 / 60.0);
        times.push(start.elapsed());
    }

    times.sort_unstable();
    let mean: Duration = times.iter().sum::<Duration>() / times.len() as u32;
    let pct = |p: usize| times[(times.len() - 1) * p / 100];
    println!(
        "{label:<44} mean={:7.2}ms p50={:7.2}ms p95={:7.2}ms min={:7.2}ms max={:7.2}ms",
        mean.as_secs_f64() * 1e3,
        pct(50).as_secs_f64() * 1e3,
        pct(95).as_secs_f64() * 1e3,
        times[0].as_secs_f64() * 1e3,
        times[times.len() - 1].as_secs_f64() * 1e3,
    );
}

fn main() {
    println!("El::grid 200x60 headless benchmark (release, scale=1.0, cell={CELL_W}x{CELL_H})");
    for mode in [Mode::Ascii, Mode::MixedFewPinned, Mode::MixedManyPinned] {
        for scroll in [false, true] {
            let label = format!(
                "{mode:?} {}",
                if scroll {
                    "scroll-all-60-rows"
                } else {
                    "single-row-edit"
                }
            );
            run_case(&label, mode, scroll, 120);
        }
    }
}
