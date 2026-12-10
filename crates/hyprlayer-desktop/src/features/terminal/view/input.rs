//! Keyboard, mouse, scroll, clipboard, drag-and-drop and IME input handling for `TerminalView`.

use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ghostty_vt::{ActiveScreen, FocusEvent};
use gpui::{
    App, Bounds, Context, EntityInputHandler, KeyDownEvent, Keystroke, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollDelta, ScrollEvent, UTF16Selection,
    Window,
};
use hyprlayer_client::hosts::Target;
use hyprlayer_client::terminal::drop;
use hyprlayer_proto::WireError;
use hyprlayer_ui::terminal::{keys, select, Highlight, Point};

use super::{Kind, TerminalView};
use crate::effects::{self, Effect};
use crate::keymap::COMMANDS;
use crate::navigation::{ShellServices, Toast, Tone};

/// The browsers' transient-activation window `terminalEngine.ts` gates a program's copy by.
const USER_GESTURE: Duration = Duration::from_secs(5);
/// Set by a test so a gesture never goes stale: a copy then needs a press, not a quick host.
#[cfg(feature = "test-support")]
pub static HOLD_USER_GESTURE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Set by a test so a local server's drop takes the remote upload.
#[cfg(feature = "test-support")]
pub static UPLOAD_DROPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const ALTERNATE_SCROLL: u16 = 1007;
const FOCUS_EVENTS: u16 = 1004;

impl TerminalView {
    /// Typing or a press: the user is here, so a program's copy may land.
    pub(super) fn acted(&mut self) {
        self.last_gesture = Some(Instant::now());
    }

    pub(super) fn report_focus(&mut self, event: FocusEvent) {
        if !self
            .screen
            .terminal()
            .mode_get(FOCUS_EVENTS)
            .unwrap_or(false)
        {
            return;
        }
        if let Ok(bytes) = ghostty_vt::encode_focus(event) {
            if let Some(writer) = &self.link.writer {
                let _ = writer.send(bytes);
            }
        }
    }

    pub(super) fn cell_at(&self, position: gpui::Point<Pixels>) -> Option<(u16, u16)> {
        let (bounds, m) = (self.bounds?, self.metrics.as_ref()?);
        let (cols, rows) = self.screen.size().ok()?;
        let local = position - bounds.origin;
        let col = (local.x / m.cell.width)
            .floor()
            .clamp(0.0, f32::from(cols - 1)) as u16;
        let row = (local.y / m.cell.height)
            .floor()
            .clamp(0.0, f32::from(rows - 1)) as u16;
        Some((col, row))
    }

    fn screen_point(&self, (col, row): (u16, u16)) -> Point {
        Point {
            row: hyprlayer_ui::terminal::viewport_top(self.screen.terminal()) + usize::from(row),
            col,
        }
    }

    /// Whether the program takes this pointer event; Shift (and Option on macOS) keeps it ours.
    fn program_mouse(&self, modifiers: &Modifiers) -> bool {
        let forced = modifiers.shift || (cfg!(target_os = "macos") && modifiers.alt);
        !forced
            && self
                .screen
                .terminal()
                .mouse_tracking_enabled()
                .unwrap_or(false)
    }

    fn mouse_bytes(
        &self,
        action: keys::MouseAction,
        button: Option<MouseButton>,
        wheel: Option<bool>,
        modifiers: &Modifiers,
        position: gpui::Point<Pixels>,
        window: &Window,
    ) -> Option<Vec<u8>> {
        let (bounds, m) = (self.bounds?, self.metrics.as_ref()?);
        let scale = window.scale_factor();
        let local = position - bounds.origin;
        let device = |p: Pixels| (f32::from(p) * scale).max(0.0);
        keys::encode_mouse(
            self.screen.terminal(),
            action,
            button,
            wheel,
            modifiers,
            (device(local.x), device(local.y)),
            (
                device(bounds.size.width) as u32,
                device(bounds.size.height) as u32,
            ),
            (device(m.cell.width) as u32, device(m.cell.height) as u32),
        )
    }

    pub(super) fn link_at(&self, cell: (u16, u16)) -> Option<(String, Highlight)> {
        hyprlayer_ui::terminal::links::link_at(self.screen.terminal(), cell)
    }

    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.key(&event.keystroke, event.is_held, cx) {
            cx.stop_propagation();
        }
    }

    /// Whether the view took the key; plain text is left to the input handler, and an unencoded
    /// chord to the app's keymap.
    pub(super) fn key(&mut self, k: &Keystroke, held: bool, cx: &mut Context<Self>) -> bool {
        let m = &k.modifiers;
        if let Some(key) = clipboard(k) {
            self.acted();
            if key == "c" {
                self.copy(cx);
            } else {
                self.paste(cx);
            }
            return true;
        }
        let alt = self.screen.terminal().active_screen().ok() == Some(ActiveScreen::Alternate);
        if m.shift && !alt && !m.control && !m.platform {
            let page = i64::from(
                self.screen
                    .size()
                    .map(|s| s.1)
                    .unwrap_or(24)
                    .saturating_sub(1),
            );
            let delta = match k.key.as_str() {
                "pageup" => Some(-page),
                "pagedown" => Some(page),
                "home" => Some(i64::MIN / 2),
                "end" => Some(i64::MAX / 2),
                _ => None,
            };
            if let Some(delta) = delta {
                self.scroll(delta as isize, cx);
                return true;
            }
        }
        if m.platform {
            return false;
        }
        self.acted();
        if keys::types_text(self.screen.terminal(), k) {
            return false;
        }
        let Some(bytes) = keys::encode_key(self.screen.terminal(), k, held) else {
            return false;
        };
        self.follow_output();
        self.send(bytes, cx);
        cx.notify();
        true
    }

    /// Input goes to the program: the view returns to its output and drops a selection the output
    /// may change under.
    pub(super) fn follow_output(&mut self) {
        self.selection = None;
        self.invalidate_hover();
        self.screen.terminal_mut().scroll_viewport_bottom();
    }

    pub(super) fn scroll(&mut self, rows: isize, cx: &mut Context<Self>) {
        self.invalidate_hover();
        self.screen.terminal_mut().scroll_viewport_delta(rows);
        cx.notify();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.selection.map(|s| s.text(self.screen.terminal())) {
            if !text.is_empty() {
                effects::run(Effect::Copy { text }, cx);
            }
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste_text(&text, cx);
        }
    }

    fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let bytes = keys::paste(self.screen.terminal(), text);
        self.follow_output();
        self.send(bytes, cx);
        cx.notify();
    }

    /// Pastes the dropped paths, once a remote server holds copies of the files.
    pub(super) fn dropped(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if !uploads(self.connection.read(cx).target()) {
            let local: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
            return self.paste_text(&drop::paste_text(&local), cx);
        }
        let workstream = match &self.kind {
            Kind::Shell { workstream } | Kind::Agent { workstream, .. } => Some(workstream.clone()),
            _ => self.place.as_ref().map(|p| p.workstream.clone()),
        };
        let (Some(client), Some(workstream)) = (self.client(cx), workstream) else {
            return drop_failed(
                "This terminal can't take files from this machine.".into(),
                cx,
            );
        };
        let reply = self
            .io
            .spawn(async move { drop::uploaded(&client, &workstream, &paths).await });
        cx.spawn(async move |this, cx| {
            let uploaded = reply
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let _ = this.update(cx, |this, cx| match uploaded {
                Ok(text) => this.paste_text(&text, cx),
                Err(e) => drop_failed(e.message, cx),
            });
        })
        .detach();
    }

    pub(super) fn on_mouse_down(
        &mut self,
        e: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        self.acted();
        self.claim(cx);
        if self.program_mouse(&e.modifiers) {
            if let Some(bytes) = self.mouse_bytes(
                keys::MouseAction::Press,
                Some(e.button),
                None,
                &e.modifiers,
                e.position,
                window,
            ) {
                self.reporting = Some(e.button);
                self.send(bytes, cx);
            }
            return;
        }
        if e.button == MouseButton::Middle {
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            if let Some(text) = cx.read_from_primary().and_then(|i| i.text()) {
                let bytes = keys::paste(self.screen.terminal(), &text);
                self.send(bytes, cx);
            }
            return;
        }
        if e.button != MouseButton::Left {
            return;
        }
        let Some(cell) = self.cell_at(e.position) else {
            return;
        };
        let at = self.screen_point(cell);
        let unit = match e.click_count {
            1 => select::Unit::Cell,
            2 => select::Unit::Word,
            _ => select::Unit::Line,
        };
        self.pressed_at = Some(at);
        self.dragging = true;
        self.selection = (unit != select::Unit::Cell).then_some(select::Selection {
            anchor: at,
            head: at,
            unit,
        });
        cx.notify();
    }

    pub(super) fn on_mouse_move(
        &mut self,
        e: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(button) = self.reporting {
            if let Some(bytes) = self.mouse_bytes(
                keys::MouseAction::Motion,
                Some(button),
                None,
                &e.modifiers,
                e.position,
                window,
            ) {
                self.send(bytes, cx);
            }
            return;
        }
        if !self.dragging && self.program_mouse(&e.modifiers) {
            if let Some(bytes) = self.mouse_bytes(
                keys::MouseAction::Motion,
                None,
                None,
                &e.modifiers,
                e.position,
                window,
            ) {
                self.send(bytes, cx);
            }
            return;
        }
        let Some(cell) = self.cell_at(e.position) else {
            let had_link = self.link_hover.is_some();
            self.invalidate_hover();
            if had_link {
                cx.notify();
            }
            return;
        };
        if self.dragging && e.pressed_button == Some(MouseButton::Left) {
            let head = self.screen_point(cell);
            let anchor = self.pressed_at.unwrap_or(head);
            let unit = self.selection.map_or(select::Unit::Cell, |s| s.unit);
            if head != anchor || unit != select::Unit::Cell {
                self.selection = Some(select::Selection { anchor, head, unit });
                cx.notify();
            }
            return;
        }
        if self.hover_cell == Some(cell) {
            return;
        }
        self.hover_cell = Some(cell);
        let hover = self.link_at(cell).map(|(_, h)| h);
        if hover != self.link_hover {
            self.link_hover = hover;
            cx.notify();
        }
    }

    pub(super) fn on_mouse_up(
        &mut self,
        e: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.reporting.take().is_some() {
            if let Some(bytes) = self.mouse_bytes(
                keys::MouseAction::Release,
                Some(e.button),
                None,
                &e.modifiers,
                e.position,
                window,
            ) {
                self.send(bytes, cx);
            }
            return;
        }
        if !std::mem::take(&mut self.dragging) || e.button != MouseButton::Left {
            return;
        }
        let Some(cell) = self.cell_at(e.position) else {
            return;
        };
        let clicked = self.pressed_at.take() == Some(self.screen_point(cell)) && e.click_count == 1;
        if clicked {
            self.selection = None;
            if let Some((url, _)) = self.link_at(cell) {
                crate::effects::open_link(url, cx);
            }
        } else {
            // X11 and Wayland's middle-click paste reads the primary selection.
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            if let Some(text) = self.selection.map(|s| s.text(self.screen.terminal())) {
                crate::effects::run(crate::effects::Effect::CopyPrimary { text }, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn on_scroll(
        &mut self,
        e: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = &self.metrics else { return };
        let lines = match e.delta {
            ScrollDelta::Lines(d) => d.y,
            ScrollDelta::Pixels(d) => d.y / m.cell.height,
        };
        let steps = lines.round() as i32;
        if steps == 0 {
            return;
        }
        let up = steps > 0;
        if self.program_mouse(&e.modifiers) {
            for _ in 0..steps.unsigned_abs() {
                if let Some(bytes) = self.mouse_bytes(
                    keys::MouseAction::Press,
                    None,
                    Some(up),
                    &e.modifiers,
                    e.position,
                    window,
                ) {
                    self.send(bytes, cx);
                }
            }
            return;
        }
        let t = self.screen.terminal();
        let alt = t.active_screen().ok() == Some(ActiveScreen::Alternate);
        if alt && t.mode_get(ALTERNATE_SCROLL).unwrap_or(false) {
            let arrow = if up { "up" } else { "down" };
            let k = gpui::Keystroke::parse(arrow).expect("an arrow key");
            let bytes: Vec<u8> = (0..steps.unsigned_abs())
                .filter_map(|_| keys::encode_key(t, &k, false))
                .flatten()
                .collect();
            self.send(bytes, cx);
            return;
        }
        self.scroll(-(steps as isize), cx);
    }
}

/// A bound chord the shown, focused terminal takes before the keymap: its copy and paste, and what
/// the Tauri app's xterm consumes. `terminal.*` stays the app's, as that app keeps ctrl+_ for zoom.
pub(super) fn program_wins(keystroke: &Keystroke, context: &[gpui::KeyContext], cx: &App) -> bool {
    if !context.iter().any(|c| c.contains("Terminal")) {
        return false;
    }
    let (bindings, _) = cx
        .key_bindings()
        .borrow()
        .bindings_for_input(std::slice::from_ref(keystroke), context);
    let bound = bindings.first().is_some_and(|binding| {
        !COMMANDS
            .iter()
            .any(|c| c.id.starts_with("terminal.") && (c.action)().partial_eq(binding.action()))
    });
    bound && (clipboard(keystroke).is_some() || keys::xterm_takes(keystroke))
}

/// The terminal's own copy (`c`) and paste (`v`) chords.
fn clipboard(k: &Keystroke) -> Option<&str> {
    let m = &k.modifiers;
    let chord = if cfg!(target_os = "macos") {
        m.platform && !m.control && !m.alt && !m.shift
    } else {
        m.control && m.shift && !m.alt && !m.platform
    };
    (chord && matches!(k.key.as_str(), "c" | "v")).then_some(k.key.as_str())
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.preedit.as_ref().map(|p| 0..p.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.preedit = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preedit = None;
        self.acted();
        self.follow_output();
        self.send(text.as_bytes().to_vec(), cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preedit = (!text.is_empty()).then(|| text.to_string());
        cx.notify();
    }

    /// The cursor's cell, where the platform puts the candidate window.
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        element: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let m = self.metrics.as_ref()?;
        let t = self.screen.terminal();
        let (x, y) = (t.cursor_x().ok()?, t.cursor_y().ok()?);
        Some(Bounds::new(
            gpui::point(
                element.origin.x + m.cell.width * f32::from(x),
                element.origin.y + m.cell.height * f32::from(y),
            ),
            m.cell,
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: gpui::Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

fn uploads(target: &Target) -> bool {
    #[cfg(feature = "test-support")]
    if UPLOAD_DROPS.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    matches!(target, Target::Remote(_))
}

fn drop_failed(message: String, cx: &mut App) {
    if let Some(nav) = cx
        .try_global::<ShellServices>()
        .and_then(|s| s.nav.upgrade())
    {
        let toast = Toast::new("Couldn't drop the files", Tone::Bad).body(message);
        nav.update(cx, |n, cx| n.show_toast(toast, cx));
    }
}

pub(super) fn fresh(gesture: Instant) -> bool {
    #[cfg(feature = "test-support")]
    if HOLD_USER_GESTURE.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    gesture.elapsed() < USER_GESTURE
}
