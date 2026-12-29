//! VT layer: wraps `alacritty_terminal::Term` fed by shell channel bytes and converts
//! `renderable_content()` into Rune `GridRow`s for `El::grid`. No SSH awaits here.

use std::cell::{Cell as StdCell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color as VtColor, CursorShape, NamedColor, Processor, Rgb};
use rune::{Color, GridRow, Span, TextDecoration, TextStyle};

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
    bell: Arc<AtomicBool>,
}

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => (self.on_pty_write)(text),
            Event::Bell => self.bell.store(true, Ordering::Relaxed),
            _ => {}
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

/// Terminal appearance derived from application settings and the active palette.
#[derive(Clone, Debug)]
pub struct TermAppearance {
    pub font_size: f32,
    pub cell_h: f32,
    pub font_family: String,
    pub fg: Color,
    pub bg: Color,
    pub search_match_bg: Color,
    pub search_current_bg: Color,
    pub scrollback_lines: u32,
    pub encoding: String,
}

/// Resolves a configured encoding label (e.g. `GBK`, `GB18030`, `Big5`) to encoding_rs.
pub fn resolve_encoding(label: &str) -> &'static encoding_rs::Encoding {
    let trimmed = label.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("utf-8")
        || trimmed.eq_ignore_ascii_case("utf8")
    {
        encoding_rs::UTF_8
    } else {
        encoding_rs::Encoding::for_label(trimmed.as_bytes()).unwrap_or(encoding_rs::UTF_8)
    }
}

/// A search match in the terminal buffer (scrollback + visible screen).
/// `line` is the absolute alacritty grid line (negative = scrollback history).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub line: i32,
    pub col: u16,
    pub len: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionMode {
    #[default]
    Simple,
    Word,
    Line,
}

/// Application mouse-reporting mode enabled by a full-screen program (vim/tmux/etc.).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseMode {
    pub enabled: bool,
    pub sgr: bool,
    pub drag: bool,
    pub motion: bool,
    pub alt_screen: bool,
}

fn default_search_match_bg() -> Color {
    Color::srgb(0xf6c177).alpha(0.32)
}

fn default_search_current_bg() -> Color {
    Color::srgb(0x7aa2f7).alpha(0.62)
}

fn default_selection_bg() -> Color {
    Color::srgb(0x7aa2f7).alpha(0.28)
}

pub struct VtTerm {
    term: Term<Proxy>,
    parser: Processor,
    cols: u16,
    lines: u16,
    font_size: f32,
    cell_h: f32,
    style: TextStyle,
    font_family: String,
    scrollback_lines: u32,
    default_fg: Rgb,
    default_bg: Rgb,
    /// Whole-screen highlight for the "select all" action.
    select_all_bg: Option<Color>,
    /// Highlight color for mouse-drag text selections.
    pointer_selection_bg: Color,
    sel_anchor: Option<Point>,
    sel_mode: SelectionMode,
    search_match_bg: Color,
    search_current_bg: Color,
    /// Legacy input/output encoding (UTF-8 or names resolved by `encoding_rs`).
    encoding_label: String,
    encoding: &'static encoding_rs::Encoding,
    decoder: encoding_rs::Decoder,
    bell_pending: Arc<AtomicBool>,
    /// Search highlights indexed by absolute grid line: `(col, width, is_current)`.
    search_highlights: BTreeMap<i32, Vec<(u16, u16, bool)>>,
    /// Set to `true` whenever the VT contents or style may have changed.
    /// `snapshot()` returns the cached result until this is cleared.
    dirty: StdCell<bool>,
    /// Cached snapshot, valid only when `dirty` is `false`.
    cached: RefCell<Option<VtSnapshot>>,
}

/// Construction parameters for a `VtTerm`; font metrics default to the app theme.
#[derive(Clone, Debug)]
pub struct VtTermConfig {
    pub cols: u16,
    pub lines: u16,
    pub font_size: f32,
    pub cell_h: f32,
    pub font_family: String,
    pub scrollback_lines: u32,
    pub fg: Color,
    pub bg: Color,
}

impl VtTermConfig {
    pub fn new(
        cols: u16,
        lines: u16,
        font_family: &str,
        scrollback_lines: u32,
        fg: Color,
        bg: Color,
    ) -> Self {
        Self {
            cols,
            lines,
            font_size: crate::theme::FONT_SIZE,
            cell_h: crate::theme::CELL_H,
            font_family: font_family.to_string(),
            scrollback_lines,
            fg,
            bg,
        }
    }
}

impl VtTerm {
    pub fn new(
        config: VtTermConfig,
        on_pty_write: impl Fn(String) + Send + Sync + 'static,
    ) -> Self {
        let VtTermConfig {
            cols,
            lines,
            font_size,
            cell_h,
            font_family,
            scrollback_lines,
            fg: default_fg,
            bg: default_bg,
        } = config;
        let size = VtSize {
            cols: cols as usize,
            lines: lines as usize,
        };
        let term_config = alacritty_terminal::term::Config {
            scrolling_history: scrollback_lines as usize,
            ..Default::default()
        };
        let on_pty_write_arc = Arc::new(on_pty_write);
        let bell_pending = Arc::new(AtomicBool::new(false));
        let proxy = Proxy {
            on_pty_write: on_pty_write_arc.clone(),
            bell: bell_pending.clone(),
        };
        let term = Term::new(term_config, &size, proxy);
        let style = Self::make_style(&font_family, font_size, cell_h);
        Self {
            term,
            parser: Processor::new(),
            cols,
            lines,
            font_size,
            cell_h,
            style,
            font_family,
            scrollback_lines,
            default_fg: color_to_rgb(default_fg),
            default_bg: color_to_rgb(default_bg),
            select_all_bg: None,
            pointer_selection_bg: default_selection_bg(),
            sel_anchor: None,
            sel_mode: SelectionMode::Simple,
            search_match_bg: default_search_match_bg(),
            search_current_bg: default_search_current_bg(),
            encoding_label: "UTF-8".to_string(),
            encoding: encoding_rs::UTF_8,
            decoder: encoding_rs::UTF_8.new_decoder_without_bom_handling(),
            bell_pending,
            search_highlights: BTreeMap::new(),
            dirty: StdCell::new(true),
            cached: RefCell::new(None),
        }
    }

    /// Applies terminal appearance (font metrics/family, default colors, search colors).
    pub fn apply_appearance(&mut self, appearance: TermAppearance) {
        let TermAppearance {
            font_size,
            cell_h,
            font_family,
            fg,
            bg,
            search_match_bg,
            search_current_bg,
            scrollback_lines,
            encoding,
        } = appearance;
        let mut changed = false;
        if self.encoding_label != encoding {
            self.set_encoding(&encoding);
            changed = true;
        }
        if self.scrollback_lines != scrollback_lines {
            self.scrollback_lines = scrollback_lines;
            self.term
                .grid_mut()
                .update_history(scrollback_lines as usize);
            self.clear_search_highlights();
            changed = true;
        }
        let style = Self::make_style(&font_family, font_size, cell_h);
        if self.style != style
            || (self.font_size - font_size).abs() > f32::EPSILON
            || (self.cell_h - cell_h).abs() > f32::EPSILON
            || self.font_family != font_family
        {
            self.font_size = font_size;
            self.cell_h = cell_h;
            self.style = style;
            self.font_family = font_family;
            changed = true;
        }
        let fg_rgb = color_to_rgb(fg);
        let bg_rgb = color_to_rgb(bg);
        if self.default_fg != fg_rgb || self.default_bg != bg_rgb {
            self.default_fg = fg_rgb;
            self.default_bg = bg_rgb;
            changed = true;
        }
        if self.search_match_bg != search_match_bg {
            self.search_match_bg = search_match_bg;
            changed = true;
        }
        if self.search_current_bg != search_current_bg {
            self.search_current_bg = search_current_bg;
            changed = true;
        }
        if changed {
            self.dirty.set(true);
        }
    }

    pub fn set_selection_highlight(&mut self, bg: Option<Color>) {
        let mut changed = self.select_all_bg != bg;
        self.select_all_bg = bg;
        if bg.is_some() {
            if self.term.selection.take().is_some() {
                changed = true;
            }
            self.sel_anchor = None;
            self.sel_mode = SelectionMode::Simple;
        } else if self.term.selection.take().is_some() {
            changed = true;
            self.sel_anchor = None;
            self.sel_mode = SelectionMode::Simple;
        }
        if changed {
            self.dirty.set(true);
        }
    }

    pub fn set_pointer_selection_bg(&mut self, color: Color) {
        if self.pointer_selection_bg != color {
            self.pointer_selection_bg = color;
            self.dirty.set(true);
        }
    }

    fn point_for_cell(&self, row: u16, col: u16) -> Point {
        let offset = self.term.grid().display_offset() as i32;
        let line = Line(row as i32 - offset);
        let max_col = self.cols.saturating_sub(1) as usize;
        let column = Column((col as usize).min(max_col));
        Point::new(line, column)
    }

    /// Starts a drag selection at a displayed cell (`clicks`: 1 = simple, 2 = word,
    /// 3+ = whole line).
    pub fn begin_pointer_selection(&mut self, row: u16, col: u16, clicks: u32) {
        self.select_all_bg = None;
        self.term.selection = None;
        let point = self.point_for_cell(row, col);
        self.sel_anchor = Some(point);
        self.sel_mode = match clicks {
            2 => SelectionMode::Word,
            c if c >= 3 => SelectionMode::Line,
            _ => SelectionMode::Simple,
        };
        match self.sel_mode {
            SelectionMode::Simple => {}
            SelectionMode::Word => {
                let mut sel = Selection::new(SelectionType::Semantic, point, Side::Left);
                sel.update(point, Side::Right);
                self.term.selection = Some(sel);
            }
            SelectionMode::Line => {
                let mut sel = Selection::new(SelectionType::Lines, point, Side::Left);
                sel.update(point, Side::Right);
                self.term.selection = Some(sel);
            }
        }
        self.dirty.set(true);
    }

    pub fn update_pointer_selection(&mut self, row: u16, col: u16) -> bool {
        let Some(anchor) = self.sel_anchor else {
            return false;
        };
        let current = self.point_for_cell(row, col);
        let sel = match self.sel_mode {
            SelectionMode::Simple => {
                let (start, end) = if anchor <= current {
                    (anchor, current)
                } else {
                    (current, anchor)
                };
                let mut sel = Selection::new(SelectionType::Simple, start, Side::Left);
                sel.update(end, Side::Right);
                sel
            }
            SelectionMode::Word => {
                let mut sel = Selection::new(SelectionType::Semantic, anchor, Side::Left);
                sel.update(current, Side::Right);
                sel
            }
            SelectionMode::Line => {
                let mut sel = Selection::new(SelectionType::Lines, anchor, Side::Left);
                sel.update(current, Side::Right);
                sel
            }
        };
        if self.term.selection.as_ref() == Some(&sel) {
            return false;
        }
        self.term.selection = Some(sel);
        self.dirty.set(true);
        true
    }

    /// Finishes a drag; a plain click without movement clears the selection. Word/line
    /// clicks keep their selection.
    pub fn finish_pointer_selection(&mut self, row: u16, col: u16) -> bool {
        let Some(anchor) = self.sel_anchor else {
            return false;
        };
        let current = self.point_for_cell(row, col);
        let mut changed = false;
        if current != anchor {
            changed |= self.update_pointer_selection(row, col);
        }
        if self.sel_mode == SelectionMode::Simple && current == anchor {
            let had = self.term.selection.take().is_some();
            if had {
                self.dirty.set(true);
                changed = true;
            }
        }
        self.sel_anchor = None;
        self.sel_mode = SelectionMode::Simple;
        changed
    }

    pub fn clear_pointer_selection(&mut self) {
        let changed = self.term.selection.take().is_some();
        self.sel_anchor = None;
        self.sel_mode = SelectionMode::Simple;
        if changed {
            self.dirty.set(true);
        }
    }

    pub fn selection_text(&self) -> Option<String> {
        self.term.selection_to_string().filter(|s| !s.is_empty())
    }

    pub fn has_pointer_selection(&self) -> bool {
        self.term.selection.is_some()
    }

    /// Jumps the viewport history to an absolute display offset (0 = live bottom).
    pub fn set_display_offset(&mut self, offset: usize) -> bool {
        let max = self.term.grid().history_size();
        let target = offset.min(max);
        let current = self.term.grid().display_offset();
        if target == current {
            return false;
        }
        self.term
            .scroll_display(Scroll::Delta(target as i32 - current as i32));
        self.dirty.set(true);
        true
    }

    /// Returns the OSC-8 hyperlink URI on a displayed cell, if any.
    pub fn hyperlink_at(&self, row: u16, col: u16) -> Option<String> {
        let offset = self.term.grid().display_offset() as i32;
        let line = row as i32 - offset;
        let history = self.term.grid().history_size() as i32;
        if line < -history || line >= self.lines as i32 {
            return None;
        }
        let column = Column((col as usize).min(self.cols.saturating_sub(1) as usize));
        let cell = &self.term.grid()[Line(line)][column];
        cell.hyperlink().map(|h| h.uri().to_string())
    }

    /// Active application mouse-reporting mode (DECSET 1000/1002/1003/1006).
    pub fn mouse_mode(&self) -> MouseMode {
        let mode = *self.term.mode();
        MouseMode {
            enabled: mode.intersects(
                TermMode::MOUSE_REPORT_CLICK | TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION,
            ),
            sgr: mode.contains(TermMode::SGR_MOUSE),
            drag: mode.contains(TermMode::MOUSE_DRAG),
            motion: mode.contains(TermMode::MOUSE_MOTION),
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
        }
    }

    /// Encodes a mouse button/wheel report. Coordinates are 0-based terminal cells; the
    /// encoded form uses 1-based cells as required by X10/SGR protocols.
    pub fn encode_mouse_report(
        button: u8,
        col: u16,
        row: u16,
        release: bool,
        sgr: bool,
    ) -> Vec<u8> {
        let x = col.saturating_add(1);
        let y = row.saturating_add(1);
        if sgr {
            let suffix = if release { 'm' } else { 'M' };
            return format!("\x1b[<{button};{x};{y}{suffix}").into_bytes();
        }
        if x > 223 || y > 223 {
            return Vec::new();
        }
        let b = if release {
            3 | (button & 0x1c)
        } else {
            button.min(223)
        };
        vec![
            0x1b,
            b'[',
            b'M',
            32u8.saturating_add(b),
            32u8.saturating_add(x as u8),
            32u8.saturating_add(y as u8),
        ]
    }

    /// Returns true when the focused application enabled DECSET 2004 bracketed paste.
    pub fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// Consumes a pending terminal bell event.
    pub fn take_bell(&self) -> bool {
        self.bell_pending.swap(false, Ordering::Relaxed)
    }

    pub fn cols(&self) -> u16 {
        self.cols
    }

    pub fn lines(&self) -> u16 {
        self.lines
    }

    /// Selects the terminal legacy encoding (resets the streaming decoder).
    pub fn set_encoding(&mut self, label: &str) {
        let resolved = resolve_encoding(label);
        if self.encoding_label != label || !std::ptr::eq(self.encoding, resolved) {
            self.encoding_label = label.to_string();
            self.encoding = resolved;
            self.decoder = resolved.new_decoder_without_bom_handling();
            self.dirty.set(true);
        }
    }

    /// Converts UTF-8 terminal input (keyboard/paste text) into the configured encoding.
    pub fn encode_input(&self, bytes: &[u8]) -> Vec<u8> {
        if std::ptr::eq(self.encoding, encoding_rs::UTF_8) {
            return bytes.to_vec();
        }
        match std::str::from_utf8(bytes) {
            Ok(text) => self.encoding.encode(text).0.into_owned(),
            Err(_) => bytes.to_vec(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        if std::ptr::eq(self.encoding, encoding_rs::UTF_8) {
            self.parser.advance(&mut self.term, bytes);
        } else {
            // decode_to_string writes into the String's spare capacity, so reserve enough.
            let mut text = String::with_capacity(bytes.len().saturating_mul(3).max(16));
            let _ = self.decoder.decode_to_string(bytes, &mut text, false);
            if !text.is_empty() {
                self.parser.advance(&mut self.term, text.as_bytes());
            }
        }
        // Absolute grid line numbers may shift when output scrolls history; the caller
        // recomputes highlights after output, so invalidate stale ones immediately.
        self.clear_search_highlights();
        self.dirty.set(true);
    }

    fn make_style(font_family: &str, font_size: f32, cell_h: f32) -> TextStyle {
        let tracking = crate::theme::terminal_font_metrics(font_family, font_size).tracking;
        crate::theme::terminal_text_style(font_family, font_size, cell_h, tracking)
    }

    pub fn set_font_metrics(&mut self, font_size: f32, cell_h: f32) {
        self.font_size = font_size;
        self.cell_h = cell_h;
        self.style = Self::make_style(&self.font_family, font_size, cell_h);
        self.dirty.set(true);
    }

    pub fn set_font_family(&mut self, font_family: &str) {
        if self.font_family != font_family {
            self.font_family = font_family.to_string();
            self.style = Self::make_style(font_family, self.font_size, self.cell_h);
            self.dirty.set(true);
        }
    }

    pub fn set_default_colors(&mut self, fg: Color, bg: Color) {
        let fg_rgb = color_to_rgb(fg);
        let bg_rgb = color_to_rgb(bg);
        if self.default_fg != fg_rgb || self.default_bg != bg_rgb {
            self.default_fg = fg_rgb;
            self.default_bg = bg_rgb;
            self.dirty.set(true);
        }
    }

    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    pub fn history_size(&self) -> usize {
        self.term.grid().history_size()
    }

    /// Scrolls the viewport history by `delta` lines (positive = older lines / content moves down).
    pub fn scroll_lines(&mut self, delta: i32) -> bool {
        if delta == 0 {
            return false;
        }
        let before = self.term.grid().display_offset();
        self.term.scroll_display(Scroll::Delta(delta));
        let after = self.term.grid().display_offset();
        if after != before {
            self.dirty.set(true);
            true
        } else {
            false
        }
    }

    pub fn scroll_to_bottom(&mut self) -> bool {
        let before = self.term.grid().display_offset();
        if before == 0 {
            return false;
        }
        self.term.scroll_display(Scroll::Bottom);
        self.dirty.set(true);
        true
    }

    /// Scrolls so an absolute grid line (negative = history) is visible.
    pub fn scroll_to_line(&mut self, line: i32) -> bool {
        let desired = if line < 0 {
            (line.unsigned_abs() as usize).min(self.term.grid().history_size())
        } else {
            0
        };
        let current = self.term.grid().display_offset();
        if desired == current {
            return false;
        }
        self.term
            .scroll_display(Scroll::Delta(desired as i32 - current as i32));
        self.dirty.set(true);
        true
    }

    /// Maximum number of search hits kept in memory/UI to bound memory and paint cost.
    const MAX_SEARCH_HITS: usize = 2000;

    pub fn search(&self, query: &str) -> Vec<SearchHit> {
        let needle: Vec<char> = query.chars().flat_map(|c| c.to_lowercase()).collect();
        if needle.is_empty() {
            return Vec::new();
        }
        let grid = self.term.grid();
        let history = grid.history_size() as i32;
        let lines = self.lines as i32;
        let cols = self.cols as usize;
        let mut hits = Vec::new();
        for line in -history..lines {
            // Build logical (char, display width) cells, skipping wide-char spacers so
            // CJK/emoji queries match consecutive characters and never match spacers.
            let mut cells: Vec<(char, usize)> = Vec::with_capacity(cols);
            let mut col = 0usize;
            while col < cols {
                let cell = &grid[Line(line)][Column(col)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    col += 1;
                    continue;
                }
                let ch = if cell.flags.contains(Flags::HIDDEN) {
                    ' '
                } else {
                    cell.c
                };
                let width = if cell.flags.contains(Flags::WIDE_CHAR) {
                    2
                } else {
                    1
                };
                cells.push((ch.to_lowercase().next().unwrap_or(' '), width));
                col += width.clamp(1, 2);
            }
            let mut i = 0usize;
            while i + needle.len() <= cells.len() {
                if cells[i..i + needle.len()]
                    .iter()
                    .map(|(c, _)| *c)
                    .eq(needle.iter().copied())
                {
                    let start_col: usize = cells[..i].iter().map(|(_, w)| *w).sum();
                    let width: usize = cells[i..i + needle.len()].iter().map(|(_, w)| *w).sum();
                    hits.push(SearchHit {
                        line,
                        col: start_col.min(u16::MAX as usize) as u16,
                        len: width.min(u16::MAX as usize) as u16,
                    });
                    if hits.len() >= Self::MAX_SEARCH_HITS {
                        return hits;
                    }
                    i += needle.len();
                } else {
                    i += 1;
                }
            }
        }
        hits
    }

    pub fn set_search_highlights(&mut self, hits: &[SearchHit], current: Option<usize>) {
        let mut by_line = BTreeMap::new();
        for (idx, hit) in hits.iter().enumerate() {
            by_line.entry(hit.line).or_insert_with(Vec::new).push((
                hit.col,
                hit.len,
                current == Some(idx),
            ));
        }
        if self.search_highlights != by_line {
            self.search_highlights = by_line;
            self.dirty.set(true);
        }
    }

    pub fn has_search_highlights(&self) -> bool {
        !self.search_highlights.is_empty()
    }

    pub fn clear_search_highlights(&mut self) {
        if !self.search_highlights.is_empty() {
            self.search_highlights.clear();
            self.dirty.set(true);
        }
    }

    pub fn set_scrollback(&mut self, scrollback_lines: u32) {
        if self.scrollback_lines != scrollback_lines {
            self.scrollback_lines = scrollback_lines;
            // Resize the history ring in place so existing screen/history content is kept.
            self.term
                .grid_mut()
                .update_history(scrollback_lines as usize);
            self.clear_search_highlights();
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
        self.clear_search_highlights();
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

        let sel_range = content.selection.as_ref().map(|r| {
            (
                r.start.line.0,
                r.start.column.0,
                r.end.line.0,
                r.end.column.0,
            )
        });
        let mut rows = Vec::with_capacity(lines);
        let mut text_lines = Vec::with_capacity(lines);
        for (row_idx, row_cells) in grid.iter().enumerate() {
            let abs_line = row_idx as i32 - content.display_offset as i32;
            let pointer_sel = sel_range.and_then(|(sl, sc, el, ec)| {
                if abs_line < sl || abs_line > el {
                    return None;
                }
                let start = if abs_line == sl { sc } else { 0 };
                let end = if abs_line == el { ec } else { cols - 1 };
                (start <= end && start < cols).then(|| (start, end.min(cols - 1)))
            });
            let (grid_row, plain) =
                self.build_row(row_cells, content.colors, abs_line, pointer_sel);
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

    fn build_row(
        &self,
        cells: &[Option<&Cell>],
        colors: &Colors,
        abs_line: i32,
        pointer_sel: Option<(usize, usize)>,
    ) -> (GridRow, String) {
        let cols = self.cols as usize;
        let mut chars: Vec<char> = vec![' '; cols];
        let mut pinned: Vec<(u16, u16, String)> = Vec::new();
        let mut plain = String::new();
        let mut resolved_fg = vec![self.default_fg; cols];
        let mut resolved_bg = vec![self.default_bg; cols];
        let mut flags_per_col = vec![Flags::empty(); cols];
        let mut link_per_col = vec![false; cols];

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
            let link = cell.hyperlink().is_some();
            if link {
                fg = Rgb {
                    r: 0x7a,
                    g: 0xa2,
                    b: 0xf7,
                };
            }
            resolved_fg[c] = fg;
            resolved_bg[c] = bg;
            flags_per_col[c] = cell.flags;
            link_per_col[c] = link;
            // A wide glyph spans two cells; carry its background/hyperlink onto the
            // trailing spacer so ANSI background colors and OSC 8 links cover the whole glyph.
            if cell.flags.contains(Flags::WIDE_CHAR) && c + 1 < cols {
                resolved_fg[c + 1] = fg;
                resolved_bg[c + 1] = bg;
                flags_per_col[c + 1] = cell.flags;
                link_per_col[c + 1] = link;
            }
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
        let mut decorations: Vec<TextDecoration> = Vec::new();
        use rune::text::{DecorationLine, DecorationStyle};
        let underline_style = |f: Flags| -> DecorationStyle {
            if f.contains(Flags::DOUBLE_UNDERLINE) {
                DecorationStyle::Double
            } else if f.contains(Flags::UNDERCURL) {
                DecorationStyle::Wavy
            } else if f.contains(Flags::DOTTED_UNDERLINE) {
                DecorationStyle::Dotted
            } else if f.contains(Flags::DASHED_UNDERLINE) {
                DecorationStyle::Dashed
            } else {
                DecorationStyle::Solid
            }
        };
        let has_extra_underline = |f: Flags| {
            f.intersects(
                Flags::DOUBLE_UNDERLINE
                    | Flags::UNDERCURL
                    | Flags::DOTTED_UNDERLINE
                    | Flags::DASHED_UNDERLINE,
            )
        };

        // Style spans over narrow columns (skip wide columns and their spacers).
        let mut c = 0;
        while c < cols {
            if flags_per_col[c].intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER) {
                c += 1;
                continue;
            }
            let start_col = c;
            let f = flags_per_col[c];
            let fg = resolved_fg[c];
            let bold = f.contains(Flags::BOLD);
            let italic = f.contains(Flags::ITALIC);
            let extra_underline = has_extra_underline(f);
            let underline = (f.contains(Flags::UNDERLINE) && !extra_underline) || link_per_col[c];
            let strike = f.contains(Flags::STRIKEOUT);
            let ustyle = underline_style(f);
            let mut end_col = c + 1;
            while end_col < cols
                && !flags_per_col[end_col].intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER)
                && resolved_fg[end_col] == fg
                && flags_per_col[end_col].contains(Flags::BOLD) == bold
                && flags_per_col[end_col].contains(Flags::ITALIC) == italic
                && ((flags_per_col[end_col].contains(Flags::UNDERLINE)
                    && !has_extra_underline(flags_per_col[end_col]))
                    || link_per_col[end_col])
                    == underline
                && underline_style(flags_per_col[end_col]) == ustyle
                && flags_per_col[end_col].contains(Flags::STRIKEOUT) == strike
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
                if extra_underline {
                    let mut deco = TextDecoration::new(start_b..end_b, DecorationLine::Underline)
                        .style(ustyle)
                        .color(rune_color(fg));
                    if ustyle == DecorationStyle::Solid {
                        deco = deco.solid();
                    }
                    decorations.push(deco);
                }
                if strike {
                    decorations
                        .push(TextDecoration::strikethrough(start_b..end_b).color(rune_color(fg)));
                }
            }
            c = end_col;
        }

        let mut row = GridRow::new(line_text, spans, self.style)
            .color(default_color)
            .byte_order(true);
        if !decorations.is_empty() {
            row = row.text_decorations(decorations);
        }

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
        let mut row = row;
        if let Some((start, end)) = pointer_sel {
            row = row.fill(start as u16, (end + 1) as u16, self.pointer_selection_bg);
        }
        if let Some(sel) = self.select_all_bg
            && !plain_trimmed.is_empty()
        {
            row = row.fill(0, cols as u16, sel);
        }
        if let Some(hits) = self.search_highlights.get(&abs_line) {
            for &(start_col, width, is_current) in hits {
                let start = (start_col as usize).min(cols);
                let end = (start + width as usize).min(cols);
                if end > start {
                    let color = if is_current {
                        self.search_current_bg
                    } else {
                        self.search_match_bg
                    };
                    row = row.fill(start as u16, end as u16, color);
                }
            }
        }
        (row, plain_trimmed)
    }
}

/// Returns true when an OSC 8 hyperlink URI may be handed to the system browser.
/// Only HTTP(S) URLs without control characters/whitespace are allowed.
pub fn is_safe_hyperlink(uri: &str) -> bool {
    if uri.is_empty() || uri.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let lower = uri.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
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

fn color_to_rgb(c: Color) -> Rgb {
    Rgb {
        r: linear_to_srgb_u8(c.r),
        g: linear_to_srgb_u8(c.g),
        b: linear_to_srgb_u8(c.b),
    }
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
        // `colors[n]` carries palette overrides for every named color (including dim
        // and bright variants); fall back to the default fg/bg when unset.
        VtColor::Named(n) => colors[n].unwrap_or(if n == NamedColor::Background {
            default_bg
        } else {
            default_fg
        }),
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

#[cfg(test)]
fn make_test_term(cols: u16, lines: u16, scrollback: u32) -> VtTerm {
    VtTerm::new(
        VtTermConfig {
            cols,
            lines,
            font_size: 14.0,
            cell_h: 19.0,
            font_family: "monospace".to_string(),
            scrollback_lines: scrollback,
            fg: Color::srgb(0xffffff),
            bg: Color::srgb(0x000000),
        },
        |_| {},
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_lines(term: &mut VtTerm, count: usize) {
        let mut data = String::new();
        for i in 0..count {
            data.push_str(&format!("line-{i:03}\r\n"));
        }
        term.feed(data.as_bytes());
    }

    #[test]
    fn wheel_scroll_offsets_history_and_clamps() {
        let mut term = make_test_term(20, 5, 200);
        feed_lines(&mut term, 40);
        assert_eq!(term.display_offset(), 0);
        assert!(term.history_size() >= 35);
        assert!(term.scroll_lines(3));
        assert_eq!(term.display_offset(), 3);
        assert!(!term.scroll_lines(0));
        assert!(term.scroll_lines(-100));
        assert_eq!(term.display_offset(), 0);
        assert!(!term.scroll_lines(-1));
        term.scroll_lines(5);
        assert!(term.scroll_to_bottom());
        assert_eq!(term.display_offset(), 0);
    }

    #[test]
    fn search_finds_scrollback_matches_and_scrolls_to_them() {
        let mut term = make_test_term(20, 5, 200);
        feed_lines(&mut term, 60);
        let hits = term.search("line-012");
        assert_eq!(hits.len(), 1, "expected one history hit, got {hits:?}");
        assert!(hits[0].line < 0, "match should live in scrollback history");
        assert_eq!(hits[0].col, 0);
        assert_eq!(hits[0].len, 8);
        assert!(term.scroll_to_line(hits[0].line));
        assert!(term.display_offset() > 0);
        let snap = term.snapshot();
        assert!(
            snap.text_lines.iter().any(|l| l.contains("line-012")),
            "scrolled viewport should show the matched line: {:?}",
            snap.text_lines
        );
    }

    #[test]
    fn search_matches_wide_cjk_characters() {
        let mut term = make_test_term(20, 3, 50);
        term.feed("中文测试\r\n".as_bytes());
        let hits = term.search("中文");
        assert_eq!(hits.len(), 1, "expected CJK match, got {hits:?}");
        assert_eq!((hits[0].col, hits[0].len), (0, 4));
        assert!(!term.search("文测").is_empty());
    }

    #[test]
    fn search_is_case_insensitive_and_handles_empty_query() {
        let mut term = make_test_term(20, 3, 50);
        term.feed(b"Hello World\r\n");
        assert!(term.search("").is_empty());
        let hits = term.search("hello");
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].col, hits[0].len), (0, 5));
        let world = term.search("WORLD");
        assert_eq!(world.len(), 1);
        assert_eq!(world[0].col, 6);
    }

    #[test]
    fn pointer_selection_extracts_text_in_both_directions() {
        let mut term = make_test_term(20, 4, 50);
        term.feed(b"hello world\r\nsecond line\r\n");
        term.begin_pointer_selection(0, 0, 1);
        assert!(term.update_pointer_selection(0, 4));
        assert_eq!(term.selection_text().as_deref(), Some("hello"));

        // Backwards drag selects the same inclusive range.
        term.begin_pointer_selection(0, 6, 1);
        assert!(term.update_pointer_selection(0, 2));
        assert_eq!(term.selection_text().as_deref(), Some("llo w"));

        // Multi-line selection crosses the line break.
        term.begin_pointer_selection(0, 6, 1);
        assert!(term.update_pointer_selection(1, 5));
        let text = term.selection_text().unwrap();
        assert!(
            text.contains("world") && text.contains("second"),
            "{text:?}"
        );

        // A press without movement clears the selection.
        term.begin_pointer_selection(1, 0, 1);
        term.finish_pointer_selection(1, 0);
        assert!(!term.has_pointer_selection());
        assert_eq!(term.selection_text(), None);
    }

    #[test]
    fn scrollback_resize_keeps_screen_content() {
        let mut term = make_test_term(20, 4, 500);
        feed_lines(&mut term, 30);
        let before = term.snapshot().text_lines.clone();
        term.set_scrollback(80);
        assert!(term.history_size() <= 80);
        let after = term.snapshot().text_lines;
        assert_eq!(after, before, "resizing history must keep visible screen");
        term.apply_appearance(TermAppearance {
            font_size: 15.0,
            cell_h: 20.0,
            font_family: "monospace".into(),
            fg: Color::srgb(0xeeeeee),
            bg: Color::srgb(0x111111),
            search_match_bg: Color::srgb(0xffcc00).alpha(0.3),
            search_current_bg: Color::srgb(0x3399ff).alpha(0.6),
            scrollback_lines: 40,
            encoding: "UTF-8".into(),
        });
        assert!(term.history_size() <= 40);
    }

    #[test]
    fn double_click_selects_word_and_triple_click_selects_line() {
        let mut term = make_test_term(24, 4, 50);
        term.feed(b"hello world\r\nsecond line\r\n");
        term.begin_pointer_selection(0, 1, 2);
        let word = term.selection_text().unwrap_or_default();
        assert!(word.contains("hello"), "word selection: {word:?}");
        assert!(
            !word.contains("world"),
            "should not select whole line: {word:?}"
        );
        term.finish_pointer_selection(0, 1);
        assert!(
            term.has_pointer_selection(),
            "word selection stays after click"
        );

        term.begin_pointer_selection(0, 1, 3);
        let line = term.selection_text().unwrap_or_default();
        assert!(line.contains("hello world"), "line selection: {line:?}");
        assert!(
            !line.contains("second"),
            "line selection is one line: {line:?}"
        );
        term.finish_pointer_selection(0, 1);
        assert!(term.has_pointer_selection());
    }

    #[test]
    fn osc8_hyperlink_and_mouse_mode_are_detected() {
        let mut term = make_test_term(40, 4, 50);
        term.feed(b"\x1b]8;;https://example.com\x1b\\CLICK\x1b]8;;\x1b\\ plain\r\n");
        assert_eq!(
            term.hyperlink_at(0, 0).as_deref(),
            Some("https://example.com")
        );
        assert_eq!(term.hyperlink_at(0, 20), None);

        assert!(!term.mouse_mode().enabled);
        term.feed(b"\x1b[?1002h\x1b[?1006h");
        let mode = term.mouse_mode();
        assert!(mode.enabled);
        assert!(mode.sgr);
        assert!(mode.drag);
        assert_eq!(
            VtTerm::encode_mouse_report(64, 3, 4, false, true),
            b"\x1b[<64;4;5M".to_vec()
        );
        assert_eq!(
            VtTerm::encode_mouse_report(0, 3, 4, true, true),
            b"\x1b[<0;4;5m".to_vec()
        );
        assert_eq!(
            VtTerm::encode_mouse_report(0, 0, 0, false, false),
            vec![0x1b, b'[', b'M', 32, 33, 33]
        );
    }

    #[test]
    fn legacy_encoding_decodes_output_and_encodes_input() {
        let mut term = make_test_term(20, 3, 50);
        term.set_encoding("GBK");
        let (gbk_chinese, _, _) = encoding_rs::GBK.encode("中文测试");
        // Feed split across chunks to exercise the streaming decoder state.
        let (a, b) = gbk_chinese.split_at(3);
        term.feed(a);
        term.feed(b);
        let snap = term.snapshot();
        assert!(
            snap.text_lines.iter().any(|l| l.contains("中文测试")),
            "GBK bytes should decode to Chinese: {:?}",
            snap.text_lines
        );
        assert_eq!(
            term.encode_input("中文".as_bytes()),
            encoding_rs::GBK.encode("中文").0.into_owned()
        );
        // Unknown labels fall back to UTF-8.
        term.set_encoding("no-such-encoding");
        assert!(std::ptr::eq(
            resolve_encoding("no-such-encoding"),
            encoding_rs::UTF_8
        ));
        assert_eq!(resolve_encoding("GB2312").name(), "GBK");
    }

    #[test]
    fn bell_bracketed_paste_and_styled_decorations() {
        let mut term = make_test_term(30, 3, 50);
        assert!(!term.bracketed_paste());
        term.feed(b"\x1b[?2004h\x07");
        assert!(term.bracketed_paste());
        assert!(term.take_bell());
        assert!(!term.take_bell());

        term.feed(b"\x1b[9mS\x1b[0m \x1b[4:2mD\x1b[0m \x1b[4:3mW\x1b[0m");
        let snap = term.snapshot();
        let decorations = snap.rows[0].decorations();
        use rune::text::{DecorationLine, DecorationStyle};
        assert!(
            decorations
                .iter()
                .any(|d| d.decoration_line() == DecorationLine::Strikethrough),
            "strikethrough should produce a decoration: {decorations:?}"
        );
        assert!(
            decorations.iter().any(|d| {
                d.decoration_line() == DecorationLine::Underline
                    && d.decoration_style() == DecorationStyle::Double
            }),
            "SGR 4:2 double underline should produce a decoration: {decorations:?}"
        );
        assert!(
            decorations.iter().any(|d| {
                d.decoration_line() == DecorationLine::Underline
                    && d.decoration_style() == DecorationStyle::Wavy
            }),
            "SGR 4:3 undercurl should produce a spring decoration: {decorations:?}"
        );
    }

    #[test]
    fn hyperlink_scheme_allowlist_only_accepts_http_and_https() {
        assert!(is_safe_hyperlink("https://example.com/path"));
        assert!(is_safe_hyperlink("HTTP://example.com"));
        assert!(!is_safe_hyperlink("file:///etc/passwd"));
        assert!(!is_safe_hyperlink("javascript:alert(1)"));
        assert!(!is_safe_hyperlink("ssh://user@host"));
        assert!(!is_safe_hyperlink("https://example.com/a b"));
        assert!(!is_safe_hyperlink("https://example.com/\x1b"));
        assert!(!is_safe_hyperlink(""));
    }

    #[test]
    fn display_offset_can_be_set_directly() {
        let mut term = make_test_term(20, 4, 200);
        feed_lines(&mut term, 60);
        assert!(term.set_display_offset(10));
        assert_eq!(term.display_offset(), 10);
        assert!(!term.set_display_offset(10));
        assert!(term.set_display_offset(9999));
        assert_eq!(term.display_offset(), term.history_size());
    }
}
