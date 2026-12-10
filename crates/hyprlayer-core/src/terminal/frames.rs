use std::io::Write as _;
use std::time::{Duration, Instant};

use ghostty_vt::{ActiveScreen, CellColor, CellRead, CellStyle, CellWide, Error, RowAt, Terminal};

const ATTACH_ROWS: u64 = 1000;
/// The desktop's own scrollback: more catch-up rows than it keeps would only cost bytes.
const CATCH_UP_ROWS: u64 = 5000;
/// History text one frame carries; the rest goes in the frames after it. A flood then still
/// crosses a 16 KiB/s link a frame every 3 s or so.
const FRAME_HISTORY_BYTES: usize = 48 * 1024;
/// More rows than this within `FLOOD_GAP` of the last render is a flood. History waits it out:
/// rendering it holds the lock the PTY's output is parsed under, and most of it scrolls past
/// `CATCH_UP_ROWS`. A slow link renders further apart than the gap, so it never waits.
const FLOOD_ROWS: u64 = 1000;
const FLOOD_GAP: Duration = Duration::from_millis(100);
/// The longest a hold lasts. Then one frame sends history and the hold starts over, so the
/// viewer's scrollback keeps up with a flood that never ends.
const MAX_HOLD: Duration = Duration::from_millis(500);

/// Modes xterm encodes keys, mouse, focus and paste by, and reverse video. All are off by default.
const MODES: [u16; 12] = [
    1, 5, 9, 1000, 1002, 1003, 1004, 1005, 1006, 1015, 1016, 2004,
];
const KEYPAD: u16 = 66;

pub struct Frame {
    pub bytes: Vec<u8>,
    /// `(cols, rows)` the client takes before it writes `bytes`, when the size changed.
    pub resized: Option<(u16, u16)>,
    /// The history count a reattach resumes from once `bytes` are written.
    pub history: u64,
}

/// One stream's baseline. A rendered frame becomes the baseline only once `commit` says it was sent.
pub struct Frames {
    client: Client,
    next: Option<Client>,
    /// The history count at the last render, and when that was.
    seen: Option<(u64, Instant)>,
    /// When the current hold began, while the latest render held history back.
    held_since: Option<Instant>,
}

impl Frames {
    /// `resume` is a history count a client already holds; `None` starts a fresh client.
    pub fn new(t: &Terminal, resume: Option<u64>) -> (Self, bool) {
        let pushed = t.history_pushed().unwrap_or(0);
        let alt = t.active_screen().ok() == Some(ActiveScreen::Alternate);
        let held = held(t, alt);
        let resumed = resume.is_some_and(|h| h <= pushed && (alt || pushed - h <= held));
        let client = Client {
            fresh: !resumed,
            history: resume.filter(|_| resumed).unwrap_or(pushed),
            cleared: t.history_cleared().unwrap_or(0),
            ..Client::default()
        };
        let frames = Self {
            client,
            next: None,
            seen: None,
            held_since: None,
        };
        (frames, resumed)
    }

    pub fn commit(&mut self) {
        if let Some(next) = self.next.take() {
            self.client = next;
        }
    }

    /// After the latest frame, history is still owed and the main screen is up to take it.
    pub fn catching_up(&self) -> bool {
        let client = self.next.as_ref().unwrap_or(&self.client);
        self.holding() || (client.backlog > 0 && client.alt == Some(false))
    }

    /// The latest render held history back for a flood: render again after a pause, output or
    /// not, so what is owed follows once the flood ends.
    pub fn holding(&self) -> bool {
        self.held_since.is_some()
    }

    pub fn render(&mut self, t: &Terminal) -> Option<Frame> {
        self.render_at(t, Instant::now())
    }

    fn render_at(&mut self, t: &Terminal, now: Instant) -> Option<Frame> {
        let model = Model::read(t).ok()?;
        // A stream's first frame is the screen alone, so a slow link shows it before history.
        let history_bytes = match self.client.size {
            None => 0,
            Some(_) => FRAME_HISTORY_BYTES,
        };
        let flood = self
            .seen
            .replace((model.pushed, now))
            .is_some_and(|(pushed, at)| {
                model.pushed.saturating_sub(pushed) > FLOOD_ROWS
                    && now.duration_since(at) < FLOOD_GAP
            });
        let resized = self.client.size != Some((model.rows, model.cols));
        // A resize or a cleared history can't wait: both change which rows are still owed.
        let can_hold = flood && !model.alt && !resized && model.cleared == self.client.cleared;
        self.held_since = can_hold.then(|| hold(self.held_since, now)).flatten();
        let mut out = Out {
            bytes: Vec::new(),
            client: self.client.clone(),
            cols: model.cols,
            height: model.rows,
            changed: false,
            history_bytes,
            hold_history: self.holding(),
        };
        out.render(t, &model);
        let history = out.client.history.saturating_sub(out.client.backlog);
        self.next = Some(out.client);
        out.changed.then(|| Frame {
            bytes: out.bytes,
            resized: resized.then_some((model.cols, model.rows)),
            history,
        })
    }
}

/// When the hold a flood's render at `now` keeps up began, or `None` once the hold has lasted
/// `MAX_HOLD`: that render sends history.
fn hold(since: Option<Instant>, now: Instant) -> Option<Instant> {
    let since = since.unwrap_or(now);
    (now.duration_since(since) < MAX_HOLD).then_some(since)
}

fn held(t: &Terminal, alt: bool) -> u64 {
    if alt {
        return 0;
    }
    t.scrollback_rows().unwrap_or(0) as u64
}

#[derive(Clone, Default)]
struct Client {
    /// `(rows, cols)`.
    size: Option<(u16, u16)>,
    /// `None` for a row whose content is unknown.
    rows: Vec<Option<Row>>,
    history: u64,
    /// History rows held before `history` that the client still has to be sent.
    backlog: u64,
    cleared: u64,
    alt: Option<bool>,
    modes: Option<u16>,
    keypad: Option<bool>,
    /// The active screen's: each screen keeps its own.
    kitty: Option<u8>,
    modify_other_keys: Option<bool>,
    shape: Option<u8>,
    cursor: Option<(u16, u16, bool)>,
    pen: Option<Style>,
    link: Option<String>,
    autowrap: Option<bool>,
    /// Starts with RIS: a client that couldn't resume shows nothing worth keeping.
    fresh: bool,
}

struct Model {
    rows: u16,
    cols: u16,
    screen: Vec<Row>,
    cursor: (u16, u16, bool),
    shape: u8,
    modes: u16,
    keypad: bool,
    kitty: u8,
    modify_other_keys: bool,
    alt: bool,
    pushed: u64,
    cleared: u64,
    held: u64,
}

impl Model {
    fn read(t: &Terminal) -> Result<Self, Error> {
        let (rows, cols) = (t.rows()?, t.cols()?);
        let alt = t.active_screen()? == ActiveScreen::Alternate;
        let mut modes = 0;
        for (bit, &mode) in MODES.iter().enumerate() {
            if t.mode_get(mode)? {
                modes |= 1 << bit;
            }
        }
        Ok(Self {
            rows,
            cols,
            screen: (0..rows)
                .map(|y| read_row(t, RowAt::Viewport(y.into())))
                .collect::<Result<_, _>>()?,
            cursor: (t.cursor_y()?, t.cursor_x()?, t.cursor_visible()?),
            shape: t.cursor_shape()?,
            modes,
            keypad: t.mode_get(KEYPAD)?,
            kitty: t.kitty_keyboard_flags()?,
            modify_other_keys: t.modify_other_keys_enabled()?,
            alt,
            pushed: t.history_pushed()?,
            cleared: t.history_cleared()?,
            held: held(t, alt),
        })
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Row {
    text: String,
    cells: Vec<Cell>,
    links: Vec<String>,
    wraps: bool,
    continues: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Cell {
    /// Where this cell's text ends in the row's string; it starts where the previous one ends.
    end: u32,
    /// 0 for the second half of a wide cell.
    width: u8,
    /// 1-based into the row's links; 0 for none.
    link: u8,
    style: Style,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Style {
    fg: Color,
    bg: Color,
    underline_color: Color,
    flags: u8,
    underline: u8,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Color {
    #[default]
    Default,
    Palette(u8),
    Rgb(u8, u8, u8),
}

const BOLD: u8 = 1;
const FAINT: u8 = 2;
const ITALIC: u8 = 4;
const BLINK: u8 = 8;
const INVERSE: u8 = 16;
const INVISIBLE: u8 = 32;
const STRIKE: u8 = 64;
const OVERLINE: u8 = 128;

impl Style {
    fn bg_only(bg: Color) -> Self {
        Self {
            bg,
            ..Self::default()
        }
    }
}

impl From<&CellStyle> for Style {
    fn from(s: &CellStyle) -> Self {
        let color = |c: Option<CellColor>| match c {
            None => Color::Default,
            Some(CellColor::Palette(i)) => Color::Palette(i),
            Some(CellColor::Rgb(c)) => Color::Rgb(c.r, c.g, c.b),
        };
        let flags = [
            (s.bold, BOLD),
            (s.faint, FAINT),
            (s.italic, ITALIC),
            (s.blink, BLINK),
            (s.inverse, INVERSE),
            (s.invisible, INVISIBLE),
            (s.strikethrough, STRIKE),
            (s.overline, OVERLINE),
        ]
        .iter()
        .filter(|(on, _)| *on)
        .fold(0, |flags, (_, bit)| flags | bit);
        Self {
            fg: color(s.fg_color),
            bg: color(s.bg_color),
            underline_color: color(s.underline_color),
            flags,
            underline: if s.underlined { s.underline.max(1) } else { 0 },
        }
    }
}

fn read_row(t: &Terminal, at: RowAt) -> Result<Row, Error> {
    let mut row = Row::default();
    let (wraps, continues) = t.for_each_row_cell(at, |cell: CellRead<'_>| {
        row.text
            .extend(cell.graphemes.iter().filter_map(|&c| char::from_u32(c)));
        let link = match cell.hyperlink {
            Some(uri) => match row.links.iter().position(|l| l == uri) {
                Some(i) => i + 1,
                None if row.links.len() < usize::from(u8::MAX) => {
                    row.links.push(uri.to_string());
                    row.links.len()
                }
                None => 0,
            },
            None => 0,
        };
        row.cells.push(Cell {
            end: row.text.len() as u32,
            width: match cell.wide {
                CellWide::SpacerTail => 0,
                CellWide::Wide => 2,
                CellWide::Narrow | CellWide::SpacerHead => 1,
            },
            link: link as u8,
            style: Style::from(&cell.style),
        });
    })?;
    row.wraps = wraps;
    row.continues = continues;
    Ok(row)
}

impl Row {
    fn text_of(&self, x: usize) -> &str {
        let start = x.checked_sub(1).map_or(0, |prev| self.cells[prev].end);
        &self.text[start as usize..self.cells[x].end as usize]
    }

    fn link_of(&self, cell: &Cell) -> Option<&str> {
        let i = usize::from(cell.link).checked_sub(1)?;
        self.links.get(i).map(String::as_str)
    }

    /// Where the trailing cells an erase can draw begin, and the background it erases with.
    fn trailing(&self) -> (usize, Color) {
        let bg = self.cells.last().map_or(Color::Default, |c| c.style.bg);
        let erasable = |x: usize| {
            let cell = &self.cells[x];
            cell.width == 1
                && cell.link == 0
                && cell.style == Style::bg_only(bg)
                && self.text_of(x).is_empty()
        };
        let mut end = self.cells.len();
        while end > 0 && erasable(end - 1) {
            end -= 1;
        }
        (end, bg)
    }

    fn blank(cols: u16) -> Self {
        Self::marker_or_blank(None, cols)
    }

    fn marker(skipped: u64, cols: u16) -> Self {
        Self::marker_or_blank(Some(skipped), cols)
    }

    fn marker_or_blank(skipped: Option<u64>, cols: u16) -> Self {
        let mut row = Row::default();
        let faint = Style {
            flags: FAINT,
            ..Style::default()
        };
        let text = skipped.map(|n| format!("[… {n} lines skipped]"));
        for ch in text.iter().flat_map(|text| text.chars()) {
            if row.cells.len() == usize::from(cols) {
                break;
            }
            row.text.push(ch);
            row.cells.push(Cell {
                end: row.text.len() as u32,
                width: 1,
                link: 0,
                style: faint,
            });
        }
        while row.cells.len() < usize::from(cols) {
            row.cells.push(Cell {
                end: row.text.len() as u32,
                width: 1,
                link: 0,
                style: Style::default(),
            });
        }
        row
    }
}

/// Whether xterm 5.5, which measures with Unicode 6 and joins no clusters, draws `text` `width` wide.
fn xterm_agrees(text: &str, width: u8) -> bool {
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return text.is_empty() && width == 1;
    };
    let c = u32::from(c);
    if c < 0x7f {
        return c >= 0x20 && width == 1;
    }
    let combining =
        matches!(c, 0x0300..=0x036f | 0x200b..=0x200f | 0x20d0..=0x20ff | 0xfe00..=0xfe0f);
    let wide = matches!(c,
        0x1100..=0x115f | 0x2329 | 0x232a | 0x2e80..=0x303e | 0x3040..=0xa4cf | 0xac00..=0xd7a3
        | 0xf900..=0xfaff | 0xfe10..=0xfe19 | 0xfe30..=0xfe6f | 0xff00..=0xff60 | 0xffe0..=0xffe6
        | 0x20000..=0x2fffd | 0x30000..=0x3fffd);
    !combining && wide == (width == 2)
}

struct Out {
    bytes: Vec<u8>,
    client: Client,
    cols: u16,
    height: u16,
    changed: bool,
    history_bytes: usize,
    hold_history: bool,
}

impl Out {
    fn render(&mut self, t: &Terminal, model: &Model) {
        let size = (model.rows, model.cols);
        self.bytes.extend_from_slice(b"\x1b[?2026h\x1b[?25l");
        if self.client.fresh {
            self.client.fresh = false;
            self.bytes.extend_from_slice(b"\x1bc");
            self.client.alt = Some(false);
            self.client.modes = Some(0);
            self.client.keypad = Some(false);
            self.client.shape = Some(0);
            self.client.pen = Some(Style::default());
            self.client.link = None;
            self.client.autowrap = Some(true);
            self.client.rows = vec![Some(Row::blank(model.cols)); usize::from(model.rows)];
            self.client.size = Some(size);
            // A resize moves rows into history too, uncounted, so a fresh client's backlog is
            // what is held, counted here: a resize since the attach has reflowed it.
            self.client.history = model.pushed;
            self.client.backlog = model.held.min(ATTACH_ROWS);
            self.changed = true;
        }
        // A reflow renumbers the model's history, so history still owed can't be found by count.
        let rewind = self.client.backlog > 0 && self.client.size != Some(size);
        if self.client.size != Some(size) {
            self.client.size = Some(size);
            self.client.rows = vec![None; usize::from(model.rows)];
            self.client.cursor = None;
            self.changed = true;
        }
        if self.client.autowrap != Some(false) {
            self.bytes.extend_from_slice(b"\x1b[?7l");
            self.client.autowrap = Some(false);
        }
        if self.client.pen.is_none() || self.client.link.is_some() {
            self.link(None);
            self.pen(Style::default());
        }

        // History is the primary screen's: it goes into the client's normal buffer, and
        // waits while the model shows the alternate screen.
        if !model.alt {
            self.alt(false);
        }
        if !model.alt && !self.hold_history {
            if rewind {
                self.pen(Style::default());
                self.bytes.extend_from_slice(b"\x1b[3J");
                self.client.history = model.pushed;
                self.client.backlog = model.held.min(ATTACH_ROWS);
            }
            let mut pending =
                model.pushed.saturating_sub(self.client.history) + self.client.backlog;
            self.client.backlog = 0;
            let mut skipped = 0;
            if model.cleared != self.client.cleared {
                self.client.cleared = model.cleared;
                self.pen(Style::default());
                self.bytes.extend_from_slice(b"\x1b[3J");
                pending = pending.min(model.held);
                self.changed = true;
            } else if pending > model.held.min(CATCH_UP_ROWS) {
                let sent = model.held.min(CATCH_UP_ROWS);
                skipped = pending - sent;
                pending = sent;
            }
            let mut list = Vec::new();
            if skipped > 0 {
                list.push(Row::marker(skipped, model.cols));
            }
            let (mut sent, mut text) = (0, 0);
            while sent < pending && text < self.history_bytes {
                let at = model.held - pending + sent;
                let Ok(row) = read_row(t, RowAt::History(at as u32)) else {
                    sent = pending;
                    break;
                };
                text += row.text.len();
                list.push(row);
                sent += 1;
            }
            // Print through the last history row before it scrolls offscreen.
            let continuation = model
                .screen
                .first()
                .filter(|row| sent == pending && row.continues)
                .filter(|_| list.last().is_some_and(|above| above.wraps));
            self.push(&list, continuation);
            self.client.backlog = pending - sent;
            self.client.history = model.pushed;
        }
        if model.alt {
            self.alt(true);
        }

        self.modes(model);
        self.screen(&model.screen);

        let (y, x, visible) = model.cursor;
        if self.client.shape != Some(model.shape) {
            let _ = write!(self.bytes, "\x1b[{} q", model.shape);
            self.client.shape = Some(model.shape);
            self.changed = true;
        }
        if self.client.cursor != Some(model.cursor) {
            self.changed = true;
        }
        self.cup(y, x);
        if visible {
            self.bytes.extend_from_slice(b"\x1b[?25h");
        }
        self.client.cursor = Some(model.cursor);
        self.bytes.extend_from_slice(b"\x1b[?2026l");
    }

    fn alt(&mut self, on: bool) {
        if self.client.alt == Some(on) {
            return;
        }
        self.link(None);
        self.pen(Style::default());
        let _ = write!(self.bytes, "\x1b[?1049{}", if on { 'h' } else { 'l' });
        self.client.alt = Some(on);
        self.client.kitty = None;
        let blank = on.then(|| Row::blank(self.cols));
        self.client.rows = vec![blank; usize::from(self.height)];
        self.client.cursor = None;
        self.changed = true;
    }

    fn modes(&mut self, model: &Model) {
        let have = self.client.modes;
        // Resets first: xterm turns off whichever mouse tracking mode is on at any reset of one.
        for set in [false, true] {
            for (bit, mode) in MODES.iter().enumerate() {
                let want = model.modes & (1 << bit) != 0;
                if want == set && have.is_none_or(|have| (have & (1 << bit) != 0) != want) {
                    let _ = write!(self.bytes, "\x1b[?{mode}{}", if want { 'h' } else { 'l' });
                    self.changed = true;
                }
            }
        }
        self.client.modes = Some(model.modes);
        if self.client.keypad != Some(model.keypad) {
            self.bytes
                .extend_from_slice(if model.keypad { b"\x1b=" } else { b"\x1b>" });
            self.client.keypad = Some(model.keypad);
            self.changed = true;
        }
        if self.client.kitty != Some(model.kitty) {
            let _ = write!(self.bytes, "\x1b[={};1u", model.kitty);
            self.client.kitty = Some(model.kitty);
            self.changed = true;
        }
        if self.client.modify_other_keys != Some(model.modify_other_keys) {
            self.bytes.extend_from_slice(if model.modify_other_keys {
                b"\x1b[>4;2m"
            } else {
                b"\x1b[>4m"
            });
            self.client.modify_other_keys = Some(model.modify_other_keys);
            self.changed = true;
        }
    }

    /// Rows into the client's history, oldest first: each takes the top row, which is
    /// repainted first when it isn't that row already, and rows past the screen's height
    /// are written at the bottom as they scroll, so a soft-wrapped row stays joined.
    fn push(&mut self, list: &[Row], continuation: Option<&Row>) {
        if list.is_empty() {
            return;
        }
        self.changed = true;
        let height = usize::from(self.height);
        let bottom = self.height - 1;
        let mut rows = list.iter().chain(continuation);
        for (y, row) in rows.by_ref().take(height).enumerate() {
            if y == list.len() || self.client.rows[y].as_ref() != Some(row) {
                self.paint(y as u16, row);
            }
        }
        self.link(None);
        self.pen(Style::default());
        self.cup(bottom, 0);
        for k in 0..list.len() {
            let above = &list[(k + height - 1).min(list.len() - 1)];
            match rows.next() {
                Some(row) if row.continues && above.wraps => {
                    self.pending_wrap(bottom, above);
                    self.pen(Style::default());
                    self.bytes.extend_from_slice(b"\x1b[?7h \x1b[?7l");
                    self.shift();
                    self.paint_cells(bottom, row, false, false);
                    self.client.rows[height - 1] = Some(row.clone());
                }
                next => {
                    self.pen(Style::default());
                    self.bytes.push(b'\n');
                    self.shift();
                    if let Some(row) = next {
                        self.bytes.push(b'\r');
                        self.paint_cells(bottom, row, true, false);
                        self.client.rows[height - 1] = Some(row.clone());
                    }
                }
            }
        }
    }

    fn shift(&mut self) {
        self.client.rows.remove(0);
        self.client.rows.push(Some(Row::blank(self.cols)));
        self.client.cursor = None;
    }

    /// The rows that changed, or a cleared screen and every row when that is shorter.
    fn screen(&mut self, rows: &[Row]) {
        let stale = rows
            .iter()
            .zip(&self.client.rows)
            .filter(|(row, have)| have.as_ref() != Some(*row))
            .count();
        if stale == 0 {
            return;
        }
        self.changed = true;
        let unknown = self.client.rows.iter().any(Option::is_none);
        // Clearing the viewport would sever its first row's wrap from history.
        let can_clear = !rows.first().is_some_and(|row| row.continues);
        let mut out = self.fork();
        if !unknown || !can_clear {
            out.paint_rows(rows);
        }
        if can_clear && (unknown || stale * 2 > rows.len()) {
            let mut full = self.fork();
            full.link(None);
            full.pen(Style::default());
            full.bytes.extend_from_slice(b"\x1b[H\x1b[2J");
            full.client.rows = vec![Some(Row::blank(self.cols)); rows.len()];
            full.paint_rows(rows);
            if unknown || full.bytes.len() < out.bytes.len() {
                out = full;
            }
        }
        self.bytes.extend_from_slice(&out.bytes);
        self.client = out.client;
    }

    fn fork(&self) -> Out {
        Out {
            bytes: Vec::new(),
            client: self.client.clone(),
            cols: self.cols,
            height: self.height,
            changed: true,
            history_bytes: self.history_bytes,
            hold_history: self.hold_history,
        }
    }

    fn paint_rows(&mut self, rows: &[Row]) {
        for (y, row) in rows.iter().enumerate() {
            if self.client.rows[y].as_ref() != Some(row) {
                self.paint(y as u16, row);
            }
        }
    }

    /// Row `y` as the model has it. A continued row is reached by wrapping from the row
    /// above, so xterm marks it wrapped and joins the two for links, selection and reflow.
    fn paint(&mut self, y: u16, row: &Row) {
        let above = (y > 0)
            .then(|| self.client.rows[usize::from(y) - 1].clone())
            .flatten();
        match above.filter(|above| row.continues && above.wraps) {
            Some(above) => {
                self.pending_wrap(y - 1, &above);
                self.pen(Style::default());
                self.bytes.extend_from_slice(b"\x1b[?7h \x1b[?7l");
                self.paint_cells(y, row, false, true);
            }
            None if row.continues => {
                self.cup(y, 0);
                self.paint_cells(y, row, true, true);
            }
            None => {
                self.link(None);
                self.pen(Style::default());
                self.cup(y, 0);
                self.bytes.extend_from_slice(b"\x1b[2K");
                self.paint_cells(y, row, true, false);
            }
        }
        self.client.rows[usize::from(y)] = Some(row.clone());
    }

    /// Prints the last cell of row `y` again, leaving xterm's cursor waiting to wrap.
    fn pending_wrap(&mut self, y: u16, row: &Row) {
        let last = row.cells.len() - 1;
        let (x, cell) = match row.cells[last] {
            tail if tail.width == 0 && last > 0 => (last - 1, row.cells[last - 1]),
            cell => (last, cell),
        };
        let text = row.text_of(x);
        self.link(row.link_of(&cell));
        self.pen(cell.style);
        if xterm_agrees(text, cell.width) && !text.is_empty() {
            self.cup(y, x as u16);
            self.bytes.extend_from_slice(text.as_bytes());
        } else {
            self.cup(y, self.cols - 1);
            self.bytes.push(b' ');
        }
        self.link(None);
    }

    /// An erase from the first column would drop xterm's wrap mark, so an empty continued row
    /// erases from where its wrap left the cursor.
    fn paint_cells(&mut self, y: u16, row: &Row, at_start: bool, mut stale: bool) {
        let (end, bg) = row.trailing();
        if end > 0 && !at_start {
            self.cup(y, 0);
        }
        for x in 0..end {
            let cell = row.cells[x];
            if cell.width == 0 {
                continue;
            }
            self.link(row.link_of(&cell));
            self.pen(cell.style);
            let text = row.text_of(x);
            if text.is_empty() {
                self.bytes.push(b' ');
            } else if xterm_agrees(text, cell.width) {
                self.bytes.extend_from_slice(text.as_bytes());
            } else {
                // Its cells painted first, then the cluster, then the next cell placed: xterm's own width can't shift the row.
                // What it draws past its cells is painted over by the cells after it, or erased.
                stale = true;
                for _ in 0..cell.width {
                    self.bytes.push(b' ');
                }
                let _ = write!(self.bytes, "\x1b[{}G", x + 1);
                self.bytes.extend_from_slice(text.as_bytes());
                let _ = write!(self.bytes, "\x1b[{}G", x + usize::from(cell.width) + 1);
            }
        }
        self.link(None);
        if end < row.cells.len() && (stale || bg != Color::Default) {
            self.pen(Style::bg_only(bg));
            self.bytes.extend_from_slice(b"\x1b[K");
        }
    }

    fn cup(&mut self, y: u16, x: u16) {
        match x {
            0 => write!(self.bytes, "\x1b[{}H", y + 1),
            _ => write!(self.bytes, "\x1b[{};{}H", y + 1, x + 1),
        }
        .expect("writes to a Vec");
    }

    fn link(&mut self, uri: Option<&str>) {
        if self.client.link.as_deref() == uri {
            return;
        }
        let _ = write!(self.bytes, "\x1b]8;;{}\x07", uri.unwrap_or(""));
        self.client.link = uri.map(str::to_string);
    }

    fn pen(&mut self, style: Style) {
        if self.client.pen == Some(style) {
            return;
        }
        self.bytes.extend_from_slice(b"\x1b[0");
        for (bit, code) in [
            (BOLD, "1"),
            (FAINT, "2"),
            (ITALIC, "3"),
            (BLINK, "5"),
            (INVERSE, "7"),
            (INVISIBLE, "8"),
            (STRIKE, "9"),
            (OVERLINE, "53"),
        ] {
            if style.flags & bit != 0 {
                let _ = write!(self.bytes, ";{code}");
            }
        }
        match style.underline {
            0 => {}
            1 => self.bytes.extend_from_slice(b";4"),
            n => {
                let _ = write!(self.bytes, ";4:{n}");
            }
        }
        self.color(style.fg, 30, 90, 38);
        self.color(style.bg, 40, 100, 48);
        match style.underline_color {
            Color::Default => {}
            Color::Palette(i) => {
                let _ = write!(self.bytes, ";58;5;{i}");
            }
            Color::Rgb(r, g, b) => {
                let _ = write!(self.bytes, ";58;2;{r};{g};{b}");
            }
        }
        self.bytes.push(b'm');
        self.client.pen = Some(style);
    }

    /// Palette colours stay indices, so each desktop paints them with its own theme.
    fn color(&mut self, color: Color, base: u8, bright: u8, extended: u8) {
        let _ = match color {
            Color::Default => Ok(()),
            Color::Palette(i @ 0..=7) => write!(self.bytes, ";{}", base + i),
            Color::Palette(i @ 8..=15) => write!(self.bytes, ";{}", bright + i - 8),
            Color::Palette(i) => write!(self.bytes, ";{extended};5;{i}"),
            Color::Rgb(r, g, b) => write!(self.bytes, ";{extended};2;{r};{g};{b}"),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flood_holds_history_until_it_ends() {
        let mut model = Terminal::new(40, 5, 4 * 1024 * 1024).unwrap();
        let mut client = Terminal::new(40, 5, 4 * 1024 * 1024).unwrap();
        let (mut frames, _) = Frames::new(&model, None);
        let mut show = |frames: &mut Frames, model: &Terminal| {
            let frame = frames.render(model);
            if let Some(frame) = &frame {
                client.write(&frame.bytes);
                frames.commit();
            }
            client.scrollback_rows().unwrap()
        };
        show(&mut frames, &model);

        let lines: String = (0..3000).map(|n| format!("line {n}\r\n")).collect();
        model.write(lines.as_bytes());
        assert_eq!(show(&mut frames, &model), 0);
        assert!(frames.holding() && frames.catching_up());

        let mut held = show(&mut frames, &model);
        assert!(!frames.holding());
        while frames.catching_up() {
            held = show(&mut frames, &model);
        }
        assert_eq!(held, model.scrollback_rows().unwrap());
    }

    #[test]
    fn a_hold_lasts_at_most_max_hold_then_starts_over() {
        let start = Instant::now();
        let end = start + MAX_HOLD;
        let next = end + Duration::from_millis(16);
        assert_eq!(hold(None, start), Some(start));
        assert_eq!(
            hold(Some(start), end - Duration::from_millis(1)),
            Some(start)
        );
        assert_eq!(hold(Some(start), end), None);
        assert_eq!(hold(None, next), Some(next));
    }

    #[test]
    fn a_flood_that_never_ends_still_sends_history() {
        let mut model = Terminal::new(40, 5, 4 * 1024 * 1024).unwrap();
        let mut client = Terminal::new(40, 5, 4 * 1024 * 1024).unwrap();
        let (mut frames, _) = Frames::new(&model, None);
        let start = Instant::now();
        let mut shown = Vec::new();
        for n in 1..=(10 * 1000 / 16) {
            model.write("y\r\n".repeat(2000).as_bytes());
            if let Some(frame) = frames.render_at(&model, start + Duration::from_millis(16 * n)) {
                client.write(&frame.bytes);
                frames.commit();
            }
            shown.push(client.scrollback_rows().unwrap());
        }
        let first = shown.iter().position(|&rows| rows > 0);
        assert!(
            first.is_some_and(|frame| frame as u64 * 16 <= MAX_HOLD.as_millis() as u64 + 32),
            "history first reached the client at frame {first:?} of a 10 s flood"
        );
    }

    #[test]
    fn a_flush_mid_flood_sends_each_history_row_once() {
        const STEPS: usize = 60;
        const LINES: usize = 1200;
        let mut model = Terminal::new(40, 5, 4 * 1024 * 1024).unwrap();
        let mut client = Terminal::new(40, 5, 64 * 1024 * 1024).unwrap();
        let (mut frames, _) = Frames::new(&model, None);
        let mut now = Instant::now();
        let mut show = |frames: &mut Frames, model: &Terminal, now: Instant| {
            if let Some(frame) = frames.render_at(model, now) {
                client.write(&frame.bytes);
                frames.commit();
            }
            client.scrollback_rows().unwrap()
        };
        show(&mut frames, &model, now);
        let mut shown_mid_flood = 0;
        for step in 0..STEPS {
            let lines: String = (step * LINES..(step + 1) * LINES)
                .map(|n| format!("line {n}\r\n"))
                .collect();
            model.write(lines.as_bytes());
            now += Duration::from_millis(50);
            shown_mid_flood = show(&mut frames, &model, now);
        }
        assert!(
            shown_mid_flood > 0,
            "no history reached the client mid-flood"
        );
        while {
            now += FLOOD_GAP;
            show(&mut frames, &model, now);
            frames.catching_up()
        } {}

        let held = client.scrollback_rows().unwrap() as u32;
        let rows = (0..held)
            .map(RowAt::History)
            .chain((0..5).map(RowAt::Viewport))
            .map(|at| read_row(&client, at).unwrap().text.trim_end().to_string())
            .filter(|row| !row.is_empty());
        let mut next = 0;
        for row in rows {
            match row
                .strip_prefix("[… ")
                .and_then(|rest| rest.strip_suffix(" lines skipped]"))
            {
                Some(skipped) => next += skipped.parse::<usize>().unwrap(),
                None => {
                    assert_eq!(row, format!("line {next}"), "after {next} rows");
                    next += 1;
                }
            }
        }
        assert_eq!(next, STEPS * LINES);
    }

    #[test]
    fn viewport_continues_the_last_history_row() {
        for leading in ["", "zero\r\none\r\ntwo\r\n"] {
            let mut model = Terminal::new(8, 3, 64 * 1024).unwrap();
            model.write(format!("{leading}abcdefghij\r\nsecond\r\nthird").as_bytes());
            let expected = read_row(&model, RowAt::Viewport(0)).unwrap();
            assert!(expected.continues);

            let mut client = Terminal::new(8, 3, 64 * 1024).unwrap();
            let (mut frames, _) = Frames::new(&model, None);
            let initial = frames.render(&model).unwrap();
            client.write(&initial.bytes);
            frames.commit();
            let history = frames.render(&model).unwrap();
            client.write(&history.bytes);

            let painted = read_row(&client, RowAt::Viewport(0)).unwrap();
            assert_eq!(painted.text, expected.text);
            assert!(painted.continues);
            assert_eq!(
                client.scrollback_rows().unwrap(),
                model.scrollback_rows().unwrap()
            );
        }
    }
}
