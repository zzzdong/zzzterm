//! VT layer: wraps `alacritty_terminal::Term` fed by shell channel bytes and converts
//! `renderable_content()` into Rune `GridRow`s for `El::grid`. No SSH awaits here.

use std::cell::{Cell as StdCell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color as VtColor, CursorShape, NamedColor, Processor, Rgb};
use rune::{Color, Family, GridRow, Span, TextStyle};

use crate::theme;

#[derive(Clone, Copy)]
pub struct VtSize {
    pub cols: usize,
    pub lines: usize,
}

impl Dimensions for VtSize {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

struct Proxy {
    on_pty_write: Arc<dyn Fn(String) + Send + Sync>,
}

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(text) = event {
            (self.on_pty_write)(text);
        }
    }
}

#[derive(Clone, Debug)]
pub struct VtSnapshot {
    pub rows: Vec<Rc<GridRow>>,
    pub cursor: (u16, u16),
    pub cursor_visible: bool,
    pub app_cursor: bool,
    pub text_lines: Vec<String>,
}

pub struct VtTerm {
    term: Term<Proxy>,
    parser: Processor,
    cols: u16,
    lines: u16,
    style: TextStyle,
    font_family: String,
    scrollback_lines: u32,
    on_pty_write: Arc<dyn Fn(String) + Send + Sync>,
    default_fg: Rgb,
    default_bg: Rgb,
    selection_bg: Option<Color>,
    /// Set to `true` whenever the VT contents or style may have changed.
    /// `snapshot()` returns the cached result until this is cleared.
    dirty: StdCell<bool>,
    /// Cached snapshot, valid only when `dirty` is `false`.
    cached: RefCell<Option<VtSnapshot>>,
}

impl VtTerm {
    pub fn new(
        cols: u16,
        lines: u16,
        font_size: f32,
        cell_h: f32,
        font_family: &str,
        scrollback_lines: u32,
        default_fg: Color,
        default_bg: Color,
        on_pty_write: impl Fn(String) + Send + Sync + 'static,
    ) -> Self {
        let size = VtSize {
            cols: cols as usize,
            lines: lines as usize,
        };
        let config = alacritty_terminal::term::Config {
            scrolling_history: scrollback_lines as usize,
            ..Default::default()
        };
        let on_pty_write_arc = Arc::new(on_pty_write);
        let proxy = Proxy {
            on_pty_write: on_pty_write_arc.clone(),
        };
        let term = Term::new(config, &size, proxy);
        let style = TextStyle::new(font_size, 400.0)
            .lh(cell_h)
            .mono()
            .family(Family::intern(font_family));
        Self {
            term,
            parser: Processor::new(),
            cols,
            lines,
            style,
            font_family: font_family.to_string(),
            scrollback_lines,
            on_pty_write: on_pty_write_arc,
            default_fg: Rgb {
                r: linear_to_srgb_u8(default_fg.r),
                g: linear_to_srgb_u8(default_fg.g),
                b: linear_to_srgb_u8(default_fg.b),
            },
            default_bg: Rgb {
                r: linear_to_srgb_u8(default_bg.r),
                g: linear_to_srgb_u8(default_bg.g),
                b: linear_to_srgb_u8(default_bg.b),
            },
            selection_bg: None,
            dirty: StdCell::new(true),
            cached: RefCell::new(None),
        }
    }

    pub fn set_selection_bg(&mut self, bg: Option<Color>) {
        if self.selection_bg != bg {
            self.selection_bg = bg;
            self.dirty.set(true);
        }
    }

    pub fn cols(&self) -> u16 {
        self.cols
    }

    pub fn lines(&self) -> u16 {
        self.lines
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
        self.dirty.set(true);
    }

    pub fn set_font_metrics(&mut self, font_size: f32, cell_h: f32) {
        self.style = TextStyle::new(font_size, 400.0)
            .lh(cell_h)
            .mono()
            .family(Family::intern(&self.font_family));
        self.dirty.set(true);
    }

    pub fn set_font_family(&mut self, font_family: &str) {
        if self.font_family != font_family {
            self.font_family = font_family.to_string();
            self.style = TextStyle::new(14.0, 400.0)
                .lh(theme::CELL_H)
                .mono()
                .family(Family::intern(font_family));
            self.dirty.set(true);
        }
    }

    pub fn set_scrollback(&mut self, scrollback_lines: u32) {
        if self.scrollback_lines != scrollback_lines {
            self.scrollback_lines = scrollback_lines;
            // Recreate the term with new scrolling history config
            let size = VtSize {
                cols: self.cols as usize,
                lines: self.lines as usize,
            };
            let config = alacritty_terminal::term::Config {
                scrolling_history: scrollback_lines as usize,
                ..Default::default()
            };
            let proxy = Proxy {
                on_pty_write: self.on_pty_write.clone(),
            };
            self.term = Term::new(config, &size, proxy);
            self.dirty.set(true);
        }
    }

    pub fn resize(&mut self, cols: u16, lines: u16) {
        if cols == 0 || lines == 0 || (self.cols == cols && self.lines == lines) {
            return;
        }
        self.term.resize(VtSize {
            cols: cols as usize,
            lines: lines as usize,
        });
        self.cols = cols;
        self.lines = lines;
        self.dirty.set(true);
    }

    pub fn snapshot(&self) -> VtSnapshot {
        if !self.dirty.get()
            && let Some(cached) = self.cached.borrow().as_ref()
        {
            return cached.clone();
        }

        let content = self.term.renderable_content();
        let cols = self.cols as usize;
        let lines = self.lines as usize;
        let mut grid: Vec<Vec<Option<&Cell>>> = vec![vec![None; cols]; lines];
        for indexed in content.display_iter {
            let r = indexed.point.line.0 + content.display_offset as i32;
            let c = indexed.point.column.0;
            if r >= 0 && (r as usize) < lines && c < cols {
                grid[r as usize][c] = Some(indexed.cell);
            }
        }

        let mut rows = Vec::with_capacity(lines);
        let mut text_lines = Vec::with_capacity(lines);
        for row_cells in &grid {
            let (grid_row, plain) = self.build_row(row_cells, content.colors);
            rows.push(Rc::new(grid_row));
            text_lines.push(plain);
        }

        let cursor_col = content.cursor.point.column.0.min(cols.saturating_sub(1));
        let cursor_row = (content.cursor.point.line.0 + content.display_offset as i32)
            .clamp(0, (lines as i32).saturating_sub(1));
        let cursor_visible = !matches!(content.cursor.shape, CursorShape::Hidden);

        let snap = VtSnapshot {
            rows,
            cursor: (cursor_col as u16, cursor_row as u16),
            cursor_visible,
            app_cursor: content.mode.contains(TermMode::APP_CURSOR),
            text_lines,
        };
        self.cached.replace(Some(snap.clone()));
        self.dirty.set(false);
        snap
    }

    fn build_row(&self, cells: &[Option<&Cell>], colors: &Colors) -> (GridRow, String) {
        let cols = self.cols as usize;
        let mut chars: Vec<char> = vec![' '; cols];
        let mut pinned: Vec<(u16, u16, String)> = Vec::new();
        let mut plain = String::new();
        let mut resolved_fg = vec![self.default_fg; cols];
        let mut resolved_bg = vec![self.default_bg; cols];
        let mut flags_per_col = vec![Flags::empty(); cols];

        for (c, slot) in cells.iter().enumerate() {
            let Some(cell) = slot else {
                continue;
            };
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            if cell.flags.contains(Flags::WIDE_CHAR) {
                let mut s = String::new();
                let ch = if cell.flags.contains(Flags::HIDDEN) {
                    ' '
                } else {
                    cell.c
                };
                s.push(ch);
                if let Some(zw) = cell.zerowidth() {
                    for z in zw {
                        s.push(*z);
                    }
                }
                plain.push(ch);
                pinned.push((c as u16, 2, s));
                chars[c] = ' ';
                if c + 1 < cols {
                    chars[c + 1] = ' ';
                }
            } else {
                let ch = if cell.flags.contains(Flags::HIDDEN) {
                    ' '
                } else {
                    cell.c
                };
                chars[c] = ch;
                plain.push(ch);
            }

            let mut fg = resolve_color(cell.fg, colors, self.default_fg, self.default_bg);
            let mut bg = resolve_color(cell.bg, colors, self.default_fg, self.default_bg);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell.flags.contains(Flags::DIM) {
                fg = scale_rgb(fg, 0.65);
            }
            resolved_fg[c] = fg;
            resolved_bg[c] = bg;
            flags_per_col[c] = cell.flags;
        }

        // Byte offsets of each column inside the narrow-cell string.
        let mut line_text = String::new();
        let mut col_byte = Vec::with_capacity(cols + 1);
        for ch in &chars {
            col_byte.push(line_text.len());
            line_text.push(*ch);
        }
        col_byte.push(line_text.len());

        let default_color = rune_color(self.default_fg);
        let mut spans: Vec<Span> = Vec::new();

        // Style spans over narrow columns (skip wide columns and their spacers).
        let mut c = 0;
        while c < cols {
            if flags_per_col[c].intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER) {
                c += 1;
                continue;
            }
            let start_col = c;
            let fg = resolved_fg[c];
            let bold = flags_per_col[c].contains(Flags::BOLD);
            let italic = flags_per_col[c].contains(Flags::ITALIC);
            let underline = flags_per_col[c].contains(Flags::UNDERLINE);
            let mut end_col = c + 1;
            while end_col < cols
                && !flags_per_col[end_col].intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER)
                && resolved_fg[end_col] == fg
                && flags_per_col[end_col].contains(Flags::BOLD) == bold
                && flags_per_col[end_col].contains(Flags::ITALIC) == italic
                && flags_per_col[end_col].contains(Flags::UNDERLINE) == underline
            {
                end_col += 1;
            }
            let start_b = col_byte[start_col];
            let end_b = col_byte[end_col];
            if end_b > start_b {
                let mut span = Span::new(start_b, end_b).color(rune_color(fg));
                if bold {
                    span = span.bold();
                }
                if italic {
                    span = span.italic();
                }
                if underline {
                    span = span.underline(rune_color(fg));
                }
                spans.push(span);
            }
            c = end_col;
        }

        let mut row = GridRow::new(line_text, spans, self.style)
            .color(default_color)
            .byte_order(true);

        // Pinned wide cells.
        for (col, width, text) in pinned {
            let fg = rune_color(resolved_fg[col as usize]);
            row = row.cell(col, width, text, self.style, fg);
        }

        // Background runs (only non-default backgrounds).
        let default_bg = self.default_bg;
        let mut col = 0;
        while col < cols {
            let bg = resolved_bg[col];
            if bg == default_bg {
                col += 1;
                continue;
            }
            let start = col;
            while col < cols && resolved_bg[col] == bg {
                col += 1;
            }
            row = row.fill(start as u16, col as u16, rune_color(bg));
        }

        let plain_trimmed = plain.trim_end().to_string();
        let row = match self.selection_bg {
            Some(sel) if !plain_trimmed.is_empty() => row.fill(0, cols as u16, sel),
            _ => row,
        };
        (row, plain_trimmed)
    }
}

fn scale_rgb(rgb: Rgb, k: f32) -> Rgb {
    Rgb {
        r: ((rgb.r as f32 * k).round().clamp(0.0, 255.0)) as u8,
        g: ((rgb.g as f32 * k).round().clamp(0.0, 255.0)) as u8,
        b: ((rgb.b as f32 * k).round().clamp(0.0, 255.0)) as u8,
    }
}

fn rune_color(rgb: Rgb) -> Color {
    Color::srgb_u8(rgb.r, rgb.g, rgb.b)
}

fn linear_to_srgb_u8(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round() as u8
}

fn resolve_color(color: VtColor, colors: &Colors, default_fg: Rgb, default_bg: Rgb) -> Rgb {
    match color {
        VtColor::Spec(rgb) => rgb,
        VtColor::Indexed(i) => colors[i as usize].unwrap_or_else(|| palette_256(i)),
        VtColor::Named(n) => match n {
            NamedColor::Foreground | NamedColor::Cursor => colors[n].unwrap_or(default_fg),
            NamedColor::Background => colors[n].unwrap_or(default_bg),
            _ => {
                let idx = n as usize;
                if idx < 256 {
                    colors[idx].unwrap_or_else(|| palette_256(idx as u8))
                } else {
                    default_fg
                }
            }
        },
    }
}

fn palette_256(i: u8) -> Rgb {
    const BASE16: [(u8, u8, u8); 16] = [
        (30, 32, 40),
        (224, 88, 88),
        (98, 196, 108),
        (220, 188, 80),
        (90, 152, 240),
        (198, 118, 224),
        (72, 196, 200),
        (208, 212, 220),
        (110, 116, 128),
        (245, 118, 118),
        (128, 224, 134),
        (240, 210, 110),
        (130, 180, 250),
        (222, 150, 240),
        (110, 222, 224),
        (245, 247, 250),
    ];
    if i < 16 {
        let (r, g, b) = BASE16[i as usize];
        Rgb { r, g, b }
    } else if i < 232 {
        let n = i - 16;
        let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
        Rgb {
            r: level(n / 36),
            g: level((n % 36) / 6),
            b: level(n % 6),
        }
    } else {
        let v = 8 + 10 * (i - 232);
        Rgb { r: v, g: v, b: v }
    }
}
