use ghostty_vt::{CellStyle, CellWide, Error, RowAt, Terminal};

/// The Tauri client's xterm `scrollback`, kept at any width. The server's 2 MiB holds fewer, but
/// history still ends as the server's, since frames only append to it.
pub const SCROLLBACK_LINES: usize = 5_000;
/// Over a ghostty page's grid bytes (about 400 KB), which hold its 8-byte rows and cells.
const PAGE_GRID_BYTES: usize = 512 * 1024;
const AUTOWRAP: u16 = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenCell {
    /// Empty for a blank cell.
    pub text: String,
    pub wide: CellWide,
    pub style: CellStyle,
    pub linked: bool,
}

/// A PTY's screen as the server's frames draw it.
pub struct FrameScreen {
    terminal: Terminal,
}

impl FrameScreen {
    pub fn new(cols: u16, rows: u16) -> Result<Self, Error> {
        let mut terminal = Terminal::new(cols.max(1), rows.max(1), 0)?;
        terminal.set_scrollback_lines(line_limit(cols))?;
        Ok(Self { terminal })
    }

    /// Applies a `resized` event, which arrives ahead of the frame drawn at the new size.
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), Error> {
        // libghostty reflows only with autowrap on, and frames leave it off; the server's
        // screen reflows, so history would drift from it.
        let wrap = self.terminal.mode_get(AUTOWRAP)?;
        // The reflow prunes too, so it runs under the narrower width's larger limit.
        let narrowest = cols.min(self.terminal.cols()?);
        self.terminal.set_scrollback_lines(line_limit(narrowest))?;
        self.terminal.mode_set(AUTOWRAP, true)?;
        let resized = self.terminal.resize(cols.max(1), rows.max(1), 0, 0);
        self.terminal.mode_set(AUTOWRAP, wrap)?;
        resized?;
        self.terminal.set_scrollback_lines(line_limit(cols))
    }

    /// Writes a frame's decoded bytes.
    pub fn write(&mut self, frame: &[u8]) {
        self.terminal.write(frame);
        // Nothing reads them: drained so they don't pile up.
        self.terminal.take_clipboard_writes();
        self.terminal.take_pwd_changes();
    }

    pub fn terminal(&self) -> &Terminal {
        &self.terminal
    }

    /// For moving the viewport through history; frames never move it.
    pub fn terminal_mut(&mut self) -> &mut Terminal {
        &mut self.terminal
    }

    pub fn size(&self) -> Result<(u16, u16), Error> {
        Ok((self.terminal.cols()?, self.terminal.rows()?))
    }

    /// The viewport row's cells, and whether it continues the row above.
    pub fn row(&self, y: u16) -> Result<(Vec<ScreenCell>, bool), Error> {
        self.cells(RowAt::Viewport(y.into()))
    }

    pub fn rows(&self) -> Result<Vec<(Vec<ScreenCell>, bool)>, Error> {
        (0..self.terminal.rows()?).map(|y| self.row(y)).collect()
    }

    pub fn history_len(&self) -> Result<usize, Error> {
        self.terminal.scrollback_rows()
    }

    /// Each history row's text, oldest first, spacer cells dropped.
    pub fn history(&self) -> Result<Vec<String>, Error> {
        (0..self.history_len()? as u32)
            .map(|y| {
                let (cells, _) = self.cells(RowAt::History(y))?;
                Ok(cells
                    .iter()
                    .filter(|cell| cell.wide != CellWide::SpacerTail)
                    .map(|cell| cell.text.as_str())
                    .collect())
            })
            .collect()
    }

    /// The active screen's rows as text, top first, wherever the viewport is scrolled.
    pub fn active_text(&self) -> Result<Vec<String>, Error> {
        let total = self.terminal.total_rows()?;
        let rows = usize::from(self.terminal.rows()?);
        (total.saturating_sub(rows)..total)
            .map(|y| {
                let mut line = String::new();
                self.terminal
                    .for_each_screen_row_cell(y as u32, |wide, graphemes| {
                        if wide == CellWide::SpacerTail {
                            return;
                        }
                        match graphemes {
                            [] => line.push(' '),
                            text => line.extend(text.iter().filter_map(|&c| char::from_u32(c))),
                        }
                    })?;
                Ok(line)
            })
            .collect()
    }

    fn cells(&self, at: RowAt) -> Result<(Vec<ScreenCell>, bool), Error> {
        let mut cells = Vec::new();
        let (_, continues) = self.terminal.for_each_row_cell(at, |cell| {
            cells.push(ScreenCell {
                text: cell
                    .graphemes
                    .iter()
                    .filter_map(|&c| char::from_u32(c))
                    .collect(),
                wide: cell.wide,
                style: cell.style,
                linked: cell.hyperlink.is_some(),
            });
        })?;
        Ok((cells, continues))
    }
}

/// ghostty prunes whole pages, keeping up to a page's rows fewer than its limit, so the limit
/// adds one page at this width.
fn line_limit(cols: u16) -> usize {
    SCROLLBACK_LINES + PAGE_GRID_BYTES / (8 + 8 * usize::from(cols.max(1)))
}
