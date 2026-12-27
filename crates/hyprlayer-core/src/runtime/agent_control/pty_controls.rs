//! Changes a hooked claude PTY's model, effort and mode from the status bar, session-only, by
//! driving its TUI as a person would (recipe observed on claude 2.1.322 to 2.1.345). A digit or
//! Enter in a picker, and a typed `/model <x>` or `/effort <x>`, each save a default (the model one
//! on the user's claude account), so none is ever sent. A codex over its own app-server goes
//! through the API instead.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use hyprlayer_models::{PtyAgentState, PtyAgentStatus, PtyControlOutcome};
use regex::Regex;
use tokio::sync::OwnedMutexGuard;
use tokio::time::Instant;

use super::codex_remote::CodexRemote;
use super::pty_agents::{PtyAgents, asking};
use crate::error::{CoreError, Result};
use crate::runtime::HyprlayerRuntime;
use crate::terminal::PtySession;
use crate::terminal::screen::Screen;

const TYPE_GAP: Duration = Duration::from_millis(20);
const BEFORE_ENTER: Duration = Duration::from_millis(400);
const PICKER_OPEN: Duration = Duration::from_secs(3);
// WHY: a busy TUI reads its keys late but in order, so the wait for a typed command lasts while its line still changes.
const ECHO_LIMIT: Duration = Duration::from_secs(15);
/// How long a read waits for a screen it knows, or a key for what it moved: a loaded machine
/// paints late, and a read mid-repaint sees no picker at all.
pub(super) const SCREEN_WAIT: Duration = Duration::from_secs(5);
const CONFIRM: Duration = Duration::from_secs(5);
const DIALOG_CONFIRM: Duration = Duration::from_secs(3);
const PLAN_CONFIRM: Duration = Duration::from_secs(2);
pub(super) const POLL: Duration = Duration::from_millis(50);
const MAX_PRESSES: usize = 6;
/// Keys one `/model` route may press: every row of an expanded list and its scroll, both ways.
const MAX_ROUTE: usize = 48;

/// A picker footer's hint for `s`, the only part the driver relies on: 2.1.330 reorders the rest
/// and renames Enter's action to "save". The second is `/effort`'s before 2.1.330. The leading
/// space keeps a note like `Set model to opus for this session only` from reading as one.
const SESSION_HINTS: [&str; 2] = [" s to use this session only", " s for this session only"];
/// The `/model` picker's footer while "More models" is highlighted, folded and unfolded.
const MORE_FOOTERS: [&str; 2] = [
    "Enter to expand · Esc to cancel",
    "Enter to collapse · Esc to cancel",
];
/// The most rows a footer wraps onto: 2.1.345's `/effort` footer takes three at 34 columns.
const FOOTER_ROWS: usize = 3;
const MODEL_TITLE: &str = "Select model";
const EFFORT_TITLE: &str = "Effort";
const SWITCH_DIALOG: &str = "Switch model?";
const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

const UP: &[u8] = b"\x1b[A";
const DOWN: &[u8] = b"\x1b[B";
const LEFT: &[u8] = b"\x1b[D";
const RIGHT: &[u8] = b"\x1b[C";
const SHIFT_TAB: &[u8] = b"\x1b[Z";
const ESC: &[u8] = b"\x1b";
const ENTER: &[u8] = b"\r";
const BACKSPACE: &[u8] = b"\x7f";
const SESSION_ONLY: &[u8] = b"s";

static MODEL_ROW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:❯\s+)?\d+\.\s+(?P<label>\S.*?)(?:\s+✔)?\s{2,}(?P<hint>\S.*)$")
        .expect("model row regex")
});
static FOOTER_MODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:⏸|⏵⏵) (manual mode|accept edits|plan mode|auto mode|bypass permissions) on")
        .expect("footer mode regex")
});
/// Each footer phrase and the mode key claude's hooks use for it.
const FOOTER_MODES: [(&str, &str); 5] = [
    ("manual mode", "default"),
    ("accept edits", "acceptEdits"),
    ("plan mode", "plan"),
    ("auto mode", "auto"),
    ("bypass permissions", "bypassPermissions"),
];
static DATE_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-\d{8}(-v\d+)?$").expect("date suffix regex"));

pub struct PtyControlService<'a> {
    runtime: &'a HyprlayerRuntime,
}

impl HyprlayerRuntime {
    pub fn pty_controls(&self) -> PtyControlService<'_> {
        PtyControlService { runtime: self }
    }
}

impl PtyControlService<'_> {
    /// `/model`, the row, then `s`; `Relaunch` when claude never confirmed it and sits idle.
    pub async fn set_model(&self, terminal_id: &str, model: &str) -> Result<PtyControlOutcome> {
        if let Some(remote) = self.remote(terminal_id) {
            remote.set_model(model).await?;
            return Ok(PtyControlOutcome::Applied);
        }
        let label = display_name(model)
            .ok_or_else(|| failed(format!("claude's /model list has no name for {model}")))?;
        let drive = self.begin(terminal_id).await?;
        if drive.reported(|s| s.model.as_deref() == Some(model)) {
            return Ok(PtyControlOutcome::Applied);
        }
        // Confirmation reads the name, so it must differ from the model's now (`[1m]` shares it).
        if drive.reported(|s| on_model(s, &label)) {
            return Err(failed(format!(
                "{model} shows as {label} in claude's /model list, like the model it runs now"
            )));
        }
        drive.command("/model").await?;
        let picked = async {
            if !drive
                .until(PICKER_OPEN, |rows| model_picker(rows).is_some())
                .await?
            {
                return Err(failed("claude's /model picker didn't open"));
            }
            if !drive.highlight(&label).await? {
                return Ok(Picked::Unlisted);
            }
            // An earlier switch's note for this model would confirm this one before claude acts.
            let screen_confirms = !switch_noted(&drive.rows()?, &label);
            let _pending = PendingSwitch::arm(&drive.agents, terminal_id);
            drive
                .key_soon(
                    |rows| highlighted(rows).as_deref() == Some(label.as_str()),
                    SESSION_ONLY,
                )
                .await?;
            Ok(match drive.confirm_model(&label, screen_confirms).await? {
                true => Picked::Confirmed,
                false => Picked::Unconfirmed,
            })
        }
        .await;
        let missed = match picked {
            Ok(Picked::Confirmed) => {
                drive.picker_closed().await;
                return Ok(PtyControlOutcome::Applied);
            }
            Ok(missed) => missed,
            Err(e) => {
                drive.dismiss().await;
                return Err(e);
            }
        };
        drive.dismiss().await;
        // `--model` takes what the picker doesn't list, as the picker itself says.
        match self.runtime.pty_agents.snapshot(terminal_id) {
            Some(now)
                if now.agent.state == PtyAgentState::Idle
                    && now.agent.provider_session_id.is_some() =>
            {
                Ok(PtyControlOutcome::Relaunch)
            }
            _ => Err(failed(match missed {
                Picked::Unlisted => format!(
                    "{label} isn't in claude's /model list, and claude is busy, so it can't restart on it"
                ),
                _ => format!("claude didn't confirm the switch to {label}"),
            })),
        }
    }

    /// `/effort`, the slider, then `s`; confirmed by the statusLine's `effort.level`.
    pub async fn set_effort(&self, terminal_id: &str, effort: &str) -> Result<()> {
        if let Some(remote) = self.remote(terminal_id) {
            return remote.set_effort(effort).await;
        }
        if !EFFORT_LEVELS.contains(&effort) {
            return Err(failed(format!("claude's /effort has no {effort} level")));
        }
        let drive = self.begin(terminal_id).await?;
        if drive.reported(|s| s.effort.as_deref() == Some(effort)) {
            return Ok(());
        }
        drive.command("/effort").await?;
        let set = async {
            if !drive
                .until(PICKER_OPEN, |rows| effort_slider(rows).is_some())
                .await?
            {
                return Err(failed("claude's /effort picker didn't open"));
            }
            drive.slide_to(effort).await?;
            drive
                .key_soon(
                    |rows| effort_slider(rows).is_some_and(|s| s.selected() == effort),
                    SESSION_ONLY,
                )
                .await?;
            Ok(drive
                .until_reported(CONFIRM, |s| s.effort.as_deref() == Some(effort))
                .await)
        }
        .await;
        match set {
            Ok(true) => {
                drive.picker_closed().await;
                Ok(())
            }
            Ok(false) => {
                drive.dismiss().await;
                Err(failed(format!("claude didn't confirm effort {effort}")))
            }
            Err(e) => {
                drive.dismiss().await;
                Err(e)
            }
        }
    }

    /// `mode` is claude's own key, `auto` included; `/plan` for plan, else shift+tab round its ring.
    pub async fn set_permission_mode(&self, terminal_id: &str, mode: &str) -> Result<()> {
        if let Some(remote) = self.remote(terminal_id) {
            return remote.set_permission_mode(mode).await;
        }
        let want = FOOTER_MODES
            .iter()
            .map(|(_, key)| *key)
            .find(|key| *key == mode)
            .ok_or_else(|| failed(format!("claude has no {mode} permission mode")))?;
        let drive = self.begin(terminal_id).await?;
        let start = drive
            .settled_some(footer_mode)
            .await?
            .ok_or_else(|| failed("claude's footer shows no permission mode"))?;
        let reached = if start == want {
            Ok(true)
        } else if want == "plan" {
            drive.command("/plan").await?;
            drive
                .until(PLAN_CONFIRM, |rows| footer_mode(rows) == Some(want))
                .await
        } else {
            drive.cycle_to(start, want).await
        };
        // Every mode shift+tab passed through took effect, so the bar shows where it stopped,
        // a cycle cut short included.
        if let Ok(Some(now)) = drive.settled_some(footer_mode).await {
            self.runtime
                .pty_agents
                .set_permission_mode(terminal_id, now);
        }
        match reached? {
            true => Ok(()),
            false => Err(failed(format!(
                "claude's shift+tab cycle never reached {want} in this session"
            ))),
        }
    }

    /// No keystroke reaches a remote codex's TUI, so neither its input lock nor an ask stops a change.
    fn remote(&self, terminal_id: &str) -> Option<Arc<CodexRemote>> {
        self.runtime
            .pty_agents
            .snapshot(terminal_id)
            .and_then(|s| s.remote)
    }

    /// Holds the terminal's input lock, then refuses an asking agent or a screen that isn't its input box.
    async fn begin(&self, terminal_id: &str) -> Result<Drive> {
        let agents = self.runtime.pty_agents.clone();
        let gone = || failed("that agent is no longer running");
        let target = agents.snapshot(terminal_id).ok_or_else(gone)?;
        let screen = target
            .screen
            .ok_or_else(|| failed("only a hooked claude terminal can be changed from the bar"))?;
        let input = target
            .input
            .try_lock_owned()
            .map_err(|_| failed("that agent is taking another change or a message; try again"))?;
        // Read under the lock: a message that held it may have moved the agent on.
        let state = agents.snapshot(terminal_id).ok_or_else(gone)?.agent.state;
        if asking(state) {
            return Err(failed(
                "that agent is asking you something; answer it first",
            ));
        }
        let drive = Drive {
            agents,
            pty: target.session,
            screen,
            terminal_id: terminal_id.to_string(),
            _input: input,
        };
        drive
            .until(SCREEN_WAIT, |rows| ready(rows) || covered(rows))
            .await?;
        if drive.settled_some(|rows| painted(rows, ready)).await? != Some(true) {
            return Err(failed("the agent is showing a prompt"));
        }
        // `command` types onto the input line, so a person's draft would be sent or wiped.
        let (rows, bright) = drive.rows_and_bright()?;
        if has_draft(&rows, &bright) {
            return Err(failed(
                "the agent's input holds a draft; clear your draft first",
            ));
        }
        Ok(drive)
    }
}

struct Drive {
    agents: Arc<PtyAgents>,
    pty: Arc<PtySession>,
    screen: Arc<Screen>,
    terminal_id: String,
    _input: OwnedMutexGuard<()>,
}

impl Drive {
    fn rows(&self) -> Result<Vec<String>> {
        self.screen
            .rows()
            .ok_or_else(|| failed("the agent's screen can't be read"))
    }

    fn rows_and_bright(&self) -> Result<(Vec<String>, Vec<String>)> {
        self.screen
            .rows_and_bright()
            .ok_or_else(|| failed("the agent's screen can't be read"))
    }

    /// Straight to the PTY: no hop reset and no settle arming, since no person typed it.
    fn key(&self, bytes: &[u8]) -> Result<()> {
        self.pty.write_input(bytes)?;
        Ok(())
    }

    /// `bytes` once `on` holds for the screen, within `SCREEN_WAIT`, while the agent isn't asking: a
    /// prompt can open between any two keys.
    async fn key_soon(&self, on: impl Fn(&[String]) -> bool, bytes: &[u8]) -> Result<()> {
        when_shown(|| self.read_unless_asking(), on).await?;
        self.key(bytes)
    }

    /// The screen, or `None` while the agent asks.
    fn read_unless_asking(&self) -> Result<Option<Vec<String>>> {
        if self.asking() {
            return Ok(None);
        }
        self.rows().map(Some)
    }

    fn asking(&self) -> bool {
        self.agents
            .snapshot(&self.terminal_id)
            .is_none_or(|s| asking(s.agent.state))
    }

    fn reported(&self, check: impl Fn(&PtyAgentStatus) -> bool) -> bool {
        self.agents
            .snapshot(&self.terminal_id)
            .is_some_and(|s| check(&s.agent.status))
    }

    async fn until(&self, within: Duration, check: impl Fn(&[String]) -> bool) -> Result<bool> {
        let deadline = Instant::now() + within;
        loop {
            if check(&self.rows()?) {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(POLL).await;
        }
    }

    // WHY: claude can report a change before it repaints. No Esc here: it would land on the input box and stop the turn.
    async fn picker_closed(&self) {
        let closed = |rows: &[String]| !showing_picker(rows) && (ready(rows) || covered(rows));
        if !matches!(self.until(SCREEN_WAIT, closed).await, Ok(true)) {
            tracing::warn!(
                "claude's picker on terminal {} is still open after the change it made",
                self.terminal_id
            );
        }
    }

    async fn until_reported(
        &self,
        within: Duration,
        check: impl Fn(&PtyAgentStatus) -> bool,
    ) -> bool {
        let deadline = Instant::now() + within;
        loop {
            if self.reported(&check) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// `read` once it shows something and two polls agree, or `None` after `SCREEN_WAIT`: a
    /// picker read mid-repaint is gone for a moment, not closed.
    async fn settled_some<T: PartialEq>(
        &self,
        read: impl Fn(&[String]) -> Option<T>,
    ) -> Result<Option<T>> {
        self.settled(|| Ok(read(&self.rows()?))).await
    }

    async fn settled<T: PartialEq>(
        &self,
        read: impl Fn() -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let deadline = Instant::now() + SCREEN_WAIT;
        let mut last = None;
        loop {
            let now = read()?;
            if now.is_some() && now == last {
                return Ok(now);
            }
            if Instant::now() >= deadline {
                return Ok(now.or(last));
            }
            last = now;
            tokio::time::sleep(POLL).await;
        }
    }

    /// One key once `on` holds, then the new value `read` settles on. A screen that hasn't moved
    /// within `SCREEN_WAIT` is an error, never a cue to press again: the key may only be late, and
    /// a second one would land past the target, where the route's next Enter or key would pick
    /// whatever it reaches.
    async fn press<T: PartialEq>(
        &self,
        key: &[u8],
        on: impl Fn(&[String]) -> bool,
        read: impl Fn(&[String]) -> Option<T>,
    ) -> Result<Option<T>> {
        let before = self.settled_some(&read).await?;
        self.key_soon(on, key).await?;
        let deadline = Instant::now() + SCREEN_WAIT;
        loop {
            tokio::time::sleep(POLL).await;
            let now = read(&self.rows()?);
            if now.is_some() && now != before {
                return self.settled_some(&read).await;
            }
            if Instant::now() >= deadline {
                return Err(failed(
                    "claude didn't show a key's effect in time, so the change stopped there",
                ));
            }
        }
    }

    fn typed(&self) -> Result<Option<String>> {
        let (rows, bright) = self.rows_and_bright()?;
        Ok(typed_text(&rows, &bright).map(str::to_string))
    }

    async fn until_typed(&self, text: &str) -> Result<bool> {
        let limit = Instant::now() + ECHO_LIMIT;
        let mut stalled = Instant::now() + SCREEN_WAIT;
        let mut last = None;
        loop {
            let now = self.typed()?;
            if now.as_deref() == Some(text) {
                return Ok(true);
            }
            if now.is_some() && now != last {
                stalled = Instant::now() + SCREEN_WAIT;
                last = now;
            }
            if Instant::now() >= stalled.min(limit) {
                return Ok(false);
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Types a bare slash command onto the empty input line and submits it only once the line
    /// reads exactly that.
    async fn command(&self, command: &str) -> Result<()> {
        for (at, ch) in command.char_indices() {
            if let Err(e) = self.key_soon(ready, ch.to_string().as_bytes()).await {
                self.erase(&command[..at]).await;
                return Err(e);
            }
            tokio::time::sleep(TYPE_GAP).await;
        }
        tokio::time::sleep(BEFORE_ENTER).await;
        let shows = |rows: &[String]| shows_line(rows, command);
        let typed = self.until_typed(command).await?
            && self.settled_some(|rows| painted(rows, shows)).await? == Some(true);
        if typed {
            return self.key_soon(shows, ENTER).await;
        }
        Err(failed(if self.erase(command).await {
            format!("the agent's input didn't take {command}, so nothing was sent")
        } else {
            format!(
                "the agent's input didn't take {command}, so nothing was sent; it may still hold part of it"
            )
        }))
    }

    // WHY: an Enter on anything else could submit a draft or pick a row. The line started empty and the TUI reads keys
    // in order, so while it shows only a start of `typed`, that many backspaces remove just that, late keys included.
    async fn erase(&self, typed: &str) -> bool {
        if typed.is_empty() {
            return true;
        }
        let Ok(Some(line)) = self.settled(|| self.typed()).await else {
            return false;
        };
        if !typed.starts_with(&line) {
            return false;
        }
        for _ in typed.chars() {
            if self.key_soon(ready, BACKSPACE).await.is_err() {
                return false;
            }
        }
        !line.is_empty() && matches!(self.until_typed("").await, Ok(true))
    }

    /// Walks the highlight to `label` as `step` reads each screen; false when the list doesn't
    /// hold it. Enter goes only on a lit, folded "More models".
    async fn highlight(&self, label: &str) -> Result<bool> {
        let lit = |rows: &[String]| model_picker(rows).and_then(|p| p.lit().cloned());
        let mut scan = DOWN;
        for _ in 0..MAX_ROUTE {
            let picker = self
                .settled_some(|rows| model_picker(rows).filter(|p| p.highlighted.is_some()))
                .await?
                .ok_or_else(|| failed("claude's /model picker closed"))?;
            match step(&picker, label, &mut scan) {
                Step::Here => return Ok(true),
                Step::Missing => return Ok(false),
                Step::Unfold => {
                    let on_fold =
                        |rows: &[String]| model_picker(rows).is_some_and(|p| p.lit_folded());
                    self.key_soon(on_fold, ENTER).await?;
                    let unfolded =
                        |rows: &[String]| model_picker(rows).is_some_and(|p| p.unfolded());
                    if !self.until(SCREEN_WAIT, unfolded).await? {
                        return Err(failed("claude's /model picker didn't open More models"));
                    }
                }
                Step::Key(key) => {
                    self.press(key, |rows| model_picker(rows).is_some(), lit)
                        .await?;
                }
            }
        }
        Err(failed(format!(
            "claude's /model picker didn't reach {label}"
        )))
    }

    /// Waits for claude's `PostModelSwitch`, its statusLine or (with `screen_confirms`) its note to
    /// name the model; answers a "Switch model?" dialog the hook didn't skip.
    async fn confirm_model(&self, label: &str, screen_confirms: bool) -> Result<bool> {
        let mut deadline = Instant::now() + CONFIRM;
        let mut answered = false;
        loop {
            let switched = self
                .agents
                .switched_to(&self.terminal_id)
                .and_then(|id| display_name(&id));
            let rows = self.rows()?;
            if switched.as_deref() == Some(label)
                || self.reported(|s| on_model(s, label))
                || (screen_confirms && switch_noted(&rows, label))
            {
                return Ok(true);
            }
            if !answered && switch_dialog_for(&rows, label) {
                self.key_soon(|rows| switch_dialog_for(rows, label), ENTER)
                    .await?;
                answered = true;
                deadline = deadline.max(Instant::now() + DIALOG_CONFIRM);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// ←/→ one level a press, each read back before the next.
    async fn slide_to(&self, effort: &str) -> Result<()> {
        let on = |rows: &[String]| effort_slider(rows).is_some();
        let at = |rows: &[String]| effort_slider(rows).map(|s| s.selected().to_string());
        let closed = || failed("claude's /effort picker closed");
        let missing = || failed(format!("this model has no {effort} effort"));
        let target = effort_rank(effort).ok_or_else(missing)?;
        let mut direction: Option<&[u8]> = None;
        for _ in 0..EFFORT_LEVELS.len() {
            let slider = self.settled_some(effort_slider).await?.ok_or_else(closed)?;
            if !slider.may_have(effort) {
                return Err(missing());
            }
            let now = slider.selected();
            if now == effort {
                return Ok(());
            }
            let rank = effort_rank(now).ok_or_else(closed)?;
            let key = if rank > target { LEFT } else { RIGHT };
            // Crossing the target means this model skips it (compact form shows one level at a time).
            if direction.is_some_and(|prev| prev != key) || !slider.can_step(key) {
                return Err(missing());
            }
            direction = Some(key);
            match self.press(key, on, at).await? {
                Some(moved) if moved != now => {}
                _ => break,
            }
        }
        if self.settled_some(at).await?.as_deref() == Some(effort) {
            return Ok(());
        }
        Err(failed(format!(
            "claude's /effort slider didn't reach {effort}"
        )))
    }

    /// shift+tab one press at a time; back at the start means the ring doesn't hold `want`.
    async fn cycle_to(&self, start: &str, want: &str) -> Result<bool> {
        for _ in 0..MAX_PRESSES {
            let on = |rows: &[String]| ready(rows) && footer_mode(rows).is_some();
            match self.press(SHIFT_TAB, on, footer_mode).await? {
                Some(now) if now == want => return Ok(true),
                Some(now) if now != start => {}
                _ => return Ok(false),
            }
        }
        Ok(false)
    }

    /// One Esc per picker or dialog seen on screen, the next only once that one has gone: an Esc
    /// anywhere else interrupts the turn. A dialog's Esc returns to the picker, so two at most.
    /// A screen mid-repaint shows neither the input box nor a picker, so each read waits for one.
    async fn dismiss(&self) {
        for _ in 0..2 {
            let Ok(Some(Shown::Picker { dialog })) = self.settled_some(shown).await else {
                return;
            };
            if self.key(ESC).is_err() {
                return;
            }
            let gone = self
                .until(DIALOG_CONFIRM, |rows| match shown(rows) {
                    Some(Shown::Input) => true,
                    Some(Shown::Picker { dialog: now }) => now != dialog,
                    None => false,
                })
                .await;
            if !matches!(gone, Ok(true)) {
                break;
            }
        }
        if self.screen.rows().is_some_and(|rows| showing_picker(&rows)) {
            tracing::warn!(
                "claude's picker on terminal {} is still open after Esc",
                self.terminal_id
            );
        }
    }
}

/// Polls `read` until `on` holds, within `SCREEN_WAIT`; `read` gives `None` while the agent asks.
/// The key goes on the read that passed: a second could land mid-repaint and see no screen at all.
async fn when_shown(
    mut read: impl FnMut() -> Result<Option<Vec<String>>>,
    on: impl Fn(&[String]) -> bool,
) -> Result<()> {
    let deadline = Instant::now() + SCREEN_WAIT;
    loop {
        let Some(rows) = read()? else {
            return Err(failed(
                "the agent started asking you something, so the change stopped",
            ));
        };
        if on(&rows) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(failed(
                "claude's screen never showed what the change waits for, so it stopped",
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// While armed, the `PreModelSwitch` hook tells claude to skip its "Switch model?" dialog.
struct PendingSwitch<'a> {
    agents: &'a PtyAgents,
    terminal_id: &'a str,
}

impl<'a> PendingSwitch<'a> {
    fn arm(agents: &'a PtyAgents, terminal_id: &'a str) -> Self {
        agents.set_switch_pending(terminal_id, true);
        Self {
            agents,
            terminal_id,
        }
    }
}

impl Drop for PendingSwitch<'_> {
    fn drop(&mut self) {
        self.agents.set_switch_pending(self.terminal_id, false);
    }
}

enum Picked {
    Confirmed,
    Unconfirmed,
    Unlisted,
}

#[derive(Clone, Debug, PartialEq)]
enum PickerRow {
    /// The model the row picks, as `display_name` names it.
    Model(String),
    /// "More models", folded (`▸`) or not (`▾`); unfolded, its models follow it.
    More { open: bool },
}

#[derive(Debug, PartialEq)]
struct ModelPicker {
    /// The rows the screen shows, in arrow order.
    rows: Vec<PickerRow>,
    highlighted: Option<usize>,
    /// "↑ N more" or "↓ N more": a long list scrolled, with rows off screen that way.
    above: bool,
    below: bool,
}

impl ModelPicker {
    fn position(&self, label: &str) -> Option<usize> {
        (self.rows.iter()).position(|r| matches!(r, PickerRow::Model(l) if l == label))
    }

    fn folded(&self) -> Option<usize> {
        (self.rows.iter()).position(|r| *r == PickerRow::More { open: false })
    }

    fn unfolded(&self) -> bool {
        self.rows.contains(&PickerRow::More { open: true })
    }

    fn lit(&self) -> Option<&PickerRow> {
        self.rows.get(self.highlighted?)
    }

    fn lit_folded(&self) -> bool {
        self.lit() == Some(&PickerRow::More { open: false })
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    Here,
    Key(&'static [u8]),
    /// Enter on the lit, folded "More models".
    Unfold,
    Missing,
}

/// The next move toward `label`, one arrow at a time and never round the wrap: to its row, else
/// to a folded "More models" to open it, else down a clipped list to its end and then back up.
/// `scan` holds that last direction across reads.
fn step(picker: &ModelPicker, label: &str, scan: &mut &'static [u8]) -> Step {
    let Some(at) = picker.highlighted else {
        return Step::Missing;
    };
    let toward = |to: usize| Step::Key(if to > at { DOWN } else { UP });
    match (picker.position(label), picker.folded()) {
        (Some(target), _) if target == at => Step::Here,
        (Some(target), _) => toward(target),
        (None, Some(more)) if more == at => Step::Unfold,
        (None, Some(more)) => toward(more),
        (None, None) if *scan == DOWN && picker.below => Step::Key(DOWN),
        (None, None) if picker.above => {
            *scan = UP;
            Step::Key(UP)
        }
        (None, None) => Step::Missing,
    }
}

fn model_picker(rows: &[String]) -> Option<ModelPicker> {
    if input_line(rows).is_some() {
        return None;
    }
    let more_footer = MORE_FOOTERS
        .iter()
        .filter_map(|footer| rfind_wrapped(rows, footer))
        .max();
    let footer = session_footer(rows).max(more_footer)?;
    // Neither footer is this picker's alone: 2.1.330's `/effort` offers the same `s`.
    let top = rows[..footer]
        .iter()
        .rposition(|r| r.trim() == MODEL_TITLE)?
        + 1;
    let mut picker = ModelPicker {
        rows: Vec::new(),
        highlighted: None,
        above: false,
        below: false,
    };
    for row in &rows[top..footer] {
        let lit = row.trim_start().starts_with('❯');
        let bare = row.trim_start().trim_start_matches('❯').trim();
        let read = match MODEL_ROW.captures(row) {
            Some(caps) => Some(PickerRow::Model(row_model(&caps["label"], &caps["hint"]))),
            None if row.contains("More models") => Some(PickerRow::More {
                open: bare.starts_with('▾'),
            }),
            None => {
                picker.above |= bare.starts_with("↑ ") && bare.ends_with(" more");
                picker.below |= bare.starts_with("↓ ") && bare.ends_with(" more");
                None
            }
        };
        if let Some(read) = read {
            if lit {
                picker.highlighted = Some(picker.rows.len());
            }
            picker.rows.push(read);
        }
    }
    picker
        .rows
        .iter()
        .any(|r| matches!(r, PickerRow::Model(_)))
        .then_some(picker)
}

/// A row's label, or its hint's leading name where the label is only that name's family: logged-out
/// 2.1.326 and 2.1.330 show `Opus   Opus 5.5 · …`.
fn row_model(label: &str, hint: &str) -> String {
    let lead = hint.split(" · ").next().unwrap_or(hint);
    match lead.strip_prefix(label) {
        Some(version) if version.starts_with(' ') => lead.to_string(),
        _ => label.to_string(),
    }
}

#[derive(PartialEq)]
enum EffortSlider {
    /// Wide slider: each level with its column on the labels row, and `▲` on the row above.
    Wide {
        levels: Vec<(String, usize)>,
        marker: usize,
    },
    /// Narrow terminal (~34 cols): `‹ medium ›`, with `‹`/`›` omitted at the ends.
    Compact {
        level: String,
        can_left: bool,
        can_right: bool,
    },
}

impl EffortSlider {
    fn selected(&self) -> &str {
        match self {
            Self::Wide { levels, marker } => (0..levels.len())
                .min_by_key(|&i| {
                    let (level, col) = &levels[i];
                    (col + level.len() / 2).abs_diff(*marker)
                })
                .map(|i| levels[i].0.as_str())
                .unwrap_or(""),
            Self::Compact { level, .. } => level.as_str(),
        }
    }

    fn may_have(&self, effort: &str) -> bool {
        match self {
            Self::Wide { levels, .. } => levels.iter().any(|(level, _)| level == effort),
            Self::Compact { .. } => true,
        }
    }

    fn can_step(&self, key: &[u8]) -> bool {
        match self {
            Self::Wide { .. } => true,
            Self::Compact {
                can_left,
                can_right,
                ..
            } => (key == LEFT && *can_left) || (key == RIGHT && *can_right),
        }
    }
}

fn effort_rank(level: &str) -> Option<usize> {
    EFFORT_LEVELS.iter().position(|&l| l == level)
}

fn effort_slider(rows: &[String]) -> Option<EffortSlider> {
    if input_line(rows).is_some() {
        return None;
    }
    let footer = session_footer(rows)?;
    wide_effort(&rows[..footer]).or_else(|| compact_effort(&rows[..footer]))
}

fn wide_effort(rows: &[String]) -> Option<EffortSlider> {
    let (at, levels) = rows
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, row)| level_row(row).map(|levels| (i, levels)))?;
    let marker = at
        .checked_sub(1)
        .and_then(|i| rows[i].chars().position(|c| c == '▲'))?;
    Some(EffortSlider::Wide { levels, marker })
}

fn compact_effort(rows: &[String]) -> Option<EffortSlider> {
    let top = rows.iter().rposition(|r| r.trim() == EFFORT_TITLE)? + 1;
    rows[top..].iter().find_map(|row| compact_level_row(row))
}

/// `‹ medium ›`, or `low ›` / `‹ max` at the ends.
fn compact_level_row(row: &str) -> Option<EffortSlider> {
    let trimmed = row.trim();
    let (rest, can_left) = match trimmed.strip_prefix('‹') {
        Some(rest) => (rest, true),
        None => (trimmed, false),
    };
    let (rest, can_right) = match rest.strip_suffix('›') {
        Some(rest) => (rest, true),
        None => (rest, false),
    };
    if !can_left && !can_right {
        return None;
    }
    let level = rest.trim();
    EFFORT_LEVELS
        .contains(&level)
        .then(|| EffortSlider::Compact {
            level: level.to_string(),
            can_left,
            can_right,
        })
}

/// `low     medium     high     xhigh      max      Tab to toggle`: the levels before "Tab", which
/// 2.1.345 lowercases.
fn level_row(row: &str) -> Option<Vec<(String, usize)>> {
    let chars: Vec<char> = row.chars().collect();
    let mut levels = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        let word: String = chars[start..i].iter().collect();
        if word.eq_ignore_ascii_case("tab") {
            break;
        }
        if !EFFORT_LEVELS.contains(&word.as_str()) {
            return None;
        }
        levels.push((word, start));
    }
    (levels.len() >= 2).then_some(levels)
}

/// claude's input box: a `❯` line between two rules, with no picker or dialog anywhere.
pub(super) fn ready(rows: &[String]) -> bool {
    !covered(rows) && input_line(rows).is_some()
}

/// codex's composer: the lowest `›` row, unless it is a dialog's numbered choice. An approval or
/// any other dialog replaces the composer, and its choices sit below every past prompt. codex
/// (0.174) rules the composer off only when the terminal leaves its background unknown; given
/// one, as a desktop's theme answers, it shades the box instead.
pub(super) fn codex_ready(rows: &[String]) -> bool {
    !codex_open_elsewhere(rows) && codex_lowest_marker(rows).is_some_and(|choice| !choice)
}

/// A dialog in the composer's place, its highlighted choice the lowest `›` row: codex's
/// folder-trust prompt, its hook review, its update prompt. At launch (0.174) codex draws its
/// composer first and the dialog over it a moment later.
pub(super) fn codex_dialog(rows: &[String]) -> bool {
    codex_lowest_marker(rows).is_some_and(|choice| choice)
}

/// Whether the lowest `›` row is a numbered choice; `None` with no `›` row.
fn codex_lowest_marker(rows: &[String]) -> Option<bool> {
    rows.iter()
        .rev()
        .find_map(|row| row.strip_prefix('›'))
        .map(|rest| rest.trim_start().starts_with(|c: char| c.is_ascii_digit()))
}

/// codex's panel for a thread another process holds, over the transcript and its past `›`
/// prompts; `r` retries the load (0.174).
pub(super) fn codex_open_elsewhere(rows: &[String]) -> bool {
    rows.iter()
        .any(|row| row.contains("This conversation is open in another app"))
}

/// `ready` for a box a multi-line paste may have grown: a `❯` line under a rule, nothing over it.
pub(super) fn composing(rows: &[String]) -> bool {
    !covered(rows)
        && rows
            .windows(2)
            .any(|w| is_rule(&w[0]) && w[1].starts_with('❯'))
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Paste {
    Lands,
    Refused(&'static str),
    // WHY: a read mid-repaint shows neither the input box nor a prompt; a moment later it shows one.
    Unpainted,
}

pub(super) fn paste_check(screen: &Screen) -> Paste {
    let Some((rows, bright)) = screen.rows_and_bright() else {
        return Paste::Refused("the agent's screen can't be read");
    };
    if covered(&rows) {
        Paste::Refused("the agent is showing a prompt")
    } else if input_line(&rows).is_none() {
        Paste::Unpainted
    } else if has_draft(&rows, &bright) {
        Paste::Refused("the agent's input holds a person's draft, which a message would send")
    } else {
        Paste::Lands
    }
}

/// `check` for the input box or a prompt over it; `None` for a screen mid-repaint, which shows neither.
fn painted(rows: &[String], check: impl Fn(&[String]) -> bool) -> Option<bool> {
    (ready(rows) || covered(rows)).then(|| check(rows))
}

/// The option that trusts the folder: claude's and Antigravity's, then codex's.
const TRUST_YES: [&str; 2] = ["Yes, I trust this folder", "1. Trust and continue"];
/// A highlighted option's marker: claude's, Antigravity's, codex's.
const HIGHLIGHT: [char; 3] = ['❯', '>', '›'];

/// codex's note that a yes trusts the main checkout: a linked worktree resolves to its repository.
const REPO_ROOT_NOTE: &str = "Trusting will apply to the repository root";

/// A folder-trust prompt on screen, and the folder it names; codex shortens its path, so names none.
#[derive(Debug, PartialEq)]
pub(super) struct TrustPrompt {
    pub folder: Option<String>,
    /// A yes would trust the repository root, which hyprlayer didn't make.
    pub repo_root: bool,
}

impl TrustPrompt {
    /// Whether answering yes trusts only `folders`, the launch's own worktree as given and resolved.
    pub fn names(&self, folders: &[String]) -> bool {
        !self.repo_root
            && !folders.is_empty()
            && self.folder.as_ref().is_none_or(|f| folders.contains(f))
    }
}

/// claude's or Antigravity's prompt under "Accessing workspace:", its path wrapped at the
/// terminal's width; codex's under "Folder access".
pub(super) fn folder_trust(rows: &[String]) -> Option<TrustPrompt> {
    if !rows
        .iter()
        .any(|r| TRUST_YES.iter().any(|yes| r.contains(yes)))
    {
        return None;
    }
    if rows.iter().any(|r| r.trim() == "Folder access") {
        // The note wraps at the terminal's width.
        let text = rows.iter().map(|r| r.trim()).collect::<Vec<_>>().join(" ");
        return Some(TrustPrompt {
            folder: None,
            repo_root: text.contains(REPO_ROOT_NOTE),
        });
    }
    let at = rows
        .iter()
        .position(|r| r.contains("Accessing workspace:"))?;
    let folder: String = rows[at + 1..]
        .iter()
        .map(|r| r.trim())
        .skip_while(|r| r.is_empty())
        .take_while(|r| !r.is_empty())
        .collect();
    Some(TrustPrompt {
        folder: Some(folder),
        repo_root: false,
    })
}

fn trust_highlighted(rows: &[String]) -> bool {
    rows.iter().any(|r| {
        let r = r.trim_start();
        r.starts_with(HIGHLIGHT) && TRUST_YES.iter().any(|yes| r.contains(yes))
    })
}

/// Moves a trust prompt to its yes and confirms it; `false` when yes never highlighted. claude
/// defaults to "No, exit", so Enter goes only on a screen that shows yes highlighted. Returns once
/// the prompt is gone, so the next screen read doesn't count it as a person's prompt.
pub(super) async fn accept_folder_trust(screen: &Screen, pty: &PtySession) -> Result<bool> {
    let shows_yes = || trust_highlighted(&screen.rows().unwrap_or_default());
    for _ in 0..MAX_PRESSES {
        if shows_yes() {
            pty.write_input(ENTER)?;
            let shown = || {
                screen
                    .rows()
                    .is_none_or(|rows| folder_trust(&rows).is_some())
            };
            let deadline = Instant::now() + SCREEN_WAIT;
            while shown() && Instant::now() < deadline {
                tokio::time::sleep(POLL).await;
            }
            return Ok(true);
        }
        pty.write_input(DOWN)?;
        let deadline = Instant::now() + SCREEN_WAIT;
        while !shows_yes() && Instant::now() < deadline {
            tokio::time::sleep(POLL).await;
        }
    }
    Ok(false)
}

static OPTION_ROW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(❯)?\s*(\d+)\.\s+(\S.*?)\s*$").expect("a valid option pattern")
});

/// A numbered prompt over claude's input box, as a person sees it.
#[derive(Debug, PartialEq)]
pub(super) struct NumberedPrompt {
    pub text: String,
    pub options: Vec<(u32, String)>,
    pub highlighted: Option<u32>,
}

impl NumberedPrompt {
    /// Names the prompt across repaints and highlight moves, never across a different prompt.
    pub fn id(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        (&self.text, &self.options).hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }
}

struct OptionRow {
    number: u32,
    label: String,
    highlighted: bool,
}

fn option_row(row: &str) -> Option<OptionRow> {
    let caps = OPTION_ROW.captures(row)?;
    Some(OptionRow {
        number: caps[2].parse().ok()?,
        label: caps[3].to_string(),
        highlighted: caps.get(1).is_some(),
    })
}

/// The newest `1.`-led run of options over a cancel footer, and the text above it up to a rule.
pub(super) fn numbered_prompt(rows: &[String]) -> Option<NumberedPrompt> {
    if !covered(rows) || input_line(rows).is_some() {
        return None;
    }
    let start = rows
        .iter()
        .rposition(|r| option_row(r).is_some_and(|o| o.number == 1))?;
    // A label too long for the row wraps onto the indented rows under it.
    let (options, highlighted) = rows[start..]
        .iter()
        .map(|r| r.trim())
        .take_while(|r| !r.is_empty())
        .fold(
            (Vec::<(u32, String)>::new(), None),
            |(mut options, lit), row| match (option_row(row), options.last_mut()) {
                (Some(o), _) => {
                    let lit = lit.or(o.highlighted.then_some(o.number));
                    options.push((o.number, o.label));
                    (options, lit)
                }
                (None, Some((_, label))) => {
                    label.push(' ');
                    label.push_str(row);
                    (options, lit)
                }
                (None, None) => (options, lit),
            },
        );
    let top = rows[..start]
        .iter()
        .rposition(|r| is_rule(r))
        .map_or(0, |at| at + 1);
    let lines: Vec<&str> = rows[top..start].iter().map(|r| r.trim()).collect();
    let first = lines.iter().position(|l| !l.is_empty())?;
    let last = lines.iter().rposition(|l| !l.is_empty())?;
    Some(NumberedPrompt {
        text: lines[first..=last].join("\n"),
        options,
        highlighted,
    })
}

/// Moves the highlight of the prompt `prompt_id` names to `option` and presses Enter, checking the
/// screen before every key; returns once the prompt is gone.
pub(super) async fn choose_with(
    screen: &Screen,
    pty: &PtySession,
    prompt_id: &str,
    option: u32,
    parse: impl Fn(&[String]) -> Option<NumberedPrompt>,
) -> Result<()> {
    let current = || {
        screen
            .rows()
            .and_then(|rows| parse(&rows))
            .filter(|p| p.id() == prompt_id)
    };
    for _ in 0..MAX_PRESSES * 2 {
        let shown = current().ok_or_else(answered_elsewhere)?;
        let Some(at) = shown.highlighted else {
            return Err(failed("the prompt shows no highlighted option"));
        };
        if at == option {
            pty.write_input(ENTER)?;
            let deadline = Instant::now() + SCREEN_WAIT;
            while current().is_some() && Instant::now() < deadline {
                tokio::time::sleep(POLL).await;
            }
            return match current() {
                None => Ok(()),
                Some(_) => Err(failed("the prompt was still showing after Enter")),
            };
        }
        pty.write_input(if at < option { DOWN } else { UP })?;
        let deadline = Instant::now() + SCREEN_WAIT;
        while current().is_some_and(|p| p.highlighted == Some(at)) && Instant::now() < deadline {
            tokio::time::sleep(POLL).await;
        }
    }
    Err(failed(format!(
        "the highlight never reached option {option}"
    )))
}

fn answered_elsewhere() -> CoreError {
    CoreError::PromptAnswered {
        detail: "the prompt you read is no longer showing: it was answered or withdrawn".into(),
    }
}

/// A prompt's or picker's key hints, on its footer: the last non-blank rows, so a reply quoting
/// them above the input box doesn't count.
pub(super) fn covered(rows: &[String]) -> bool {
    let footer = footer_rows(rows);
    ["Enter to confirm", "Esc to cancel"]
        .iter()
        .any(|hint| rfind_wrapped(footer, hint).is_some())
}

/// The rows from the last `FOOTER_ROWS` non-blank one down.
fn footer_rows(rows: &[String]) -> &[String] {
    let start = (rows.iter().enumerate().rev())
        .filter(|(_, r)| !r.trim().is_empty())
        .nth(FOOTER_ROWS - 1)
        .map_or(0, |(at, _)| at);
    &rows[start..]
}

fn is_rule(row: &str) -> bool {
    row.starts_with("────")
}

fn input_row(rows: &[String]) -> Option<usize> {
    rows.windows(3)
        .rposition(|w| is_rule(&w[0]) && w[1].starts_with('❯') && is_rule(&w[2]))
        .map(|at| at + 1)
}

fn input_line(rows: &[String]) -> Option<&str> {
    input_row(rows).map(|at| rows[at].as_str())
}

fn shows_line(rows: &[String], text: &str) -> bool {
    ready(rows) && input_line(rows).map(input_text) == Some(text)
}

fn typed_text<'a>(rows: &'a [String], bright: &[String]) -> Option<&'a str> {
    let line = input_line(rows).filter(|_| ready(rows))?;
    Some(match has_draft(rows, bright) {
        true => input_text(line),
        false => "",
    })
}

/// Text on the input line in `bright`, the same screen without its dim cells.
fn has_draft(rows: &[String], bright: &[String]) -> bool {
    input_row(rows)
        .and_then(|at| bright.get(at))
        .is_some_and(|line| !input_text(line).is_empty())
}

/// The model row the `/model` picker highlights while its footer offers `s`; `None` on "More models".
fn highlighted(rows: &[String]) -> Option<String> {
    session_footer(rows)?;
    match model_picker(rows)?.lit()? {
        PickerRow::Model(label) => Some(label.clone()),
        PickerRow::More { .. } => None,
    }
}

/// The prompt's own `❯` and the no-break space after it are not input.
fn input_text(line: &str) -> &str {
    line.trim_start_matches('❯').trim()
}

#[derive(PartialEq)]
enum Shown {
    Input,
    Picker { dialog: bool },
}

/// The input box, a picker or dialog over it, or `None` for a screen mid-repaint.
fn shown(rows: &[String]) -> Option<Shown> {
    if input_line(rows).is_some() {
        Some(Shown::Input)
    } else if showing_picker(rows) {
        Some(Shown::Picker {
            dialog: rows.iter().any(|r| r.contains(SWITCH_DIALOG)),
        })
    } else {
        None
    }
}

/// A picker or dialog replaces the input box, so the same words in the conversation don't count.
fn showing_picker(rows: &[String]) -> bool {
    input_line(rows).is_none()
        && (model_picker(rows).is_some()
            || session_footer(rows).is_some()
            || rfind_wrapped(rows, SWITCH_DIALOG).is_some())
}

/// The newest row a footer offering `s` for this session only starts on.
fn session_footer(rows: &[String]) -> Option<usize> {
    SESSION_HINTS
        .iter()
        .filter_map(|hint| rfind_wrapped(rows, hint))
        .max()
}

/// The newest row `text` starts on, in any case: 2.1.345 lowercases its key hints ("esc to
/// cancel"), 2.1.326 capitalizes them. A narrow terminal wraps a footer at words onto up to three
/// rows, indenting the rest.
fn rfind_wrapped(rows: &[String], text: &str) -> Option<usize> {
    let text = text.to_lowercase();
    (0..rows.len()).rev().find(|&i| {
        let mut joined = rows[i].trim_end().to_lowercase();
        joined.contains(&text)
            || rows[i + 1..].iter().take(2).any(|next| {
                joined.push(' ');
                joined.push_str(&next.trim().to_lowercase());
                joined.contains(&text)
            })
    })
}

/// claude's `Set model to <name> for this session only` below the newest `❯ /model`; notes from
/// earlier switches stay on screen above it.
fn switch_noted(rows: &[String], label: &str) -> bool {
    let note = format!("Set model to {label} for this session only");
    rows.iter()
        .rposition(|r| r.starts_with('❯') && input_text(r) == "/model")
        .is_some_and(|at| rows[at + 1..].iter().any(|r| r.contains(&note)))
}

/// Enter is safe only on the dialog's "Yes" for this model, with no picker footer under it.
fn switch_dialog_for(rows: &[String], label: &str) -> bool {
    let yes = format!("❯ 1. Yes, switch to {label}");
    input_line(rows).is_none()
        && rows.iter().any(|r| r.contains(SWITCH_DIALOG))
        && rows
            .iter()
            .any(|r| r.split_whitespace().collect::<Vec<_>>().join(" ") == yes)
        && session_footer(rows).is_none()
}

/// The newest footer among the last four lines.
pub(super) fn footer_mode(rows: &[String]) -> Option<&'static str> {
    rows.iter()
        .rev()
        .filter(|r| !r.trim().is_empty())
        .take(4)
        .find_map(|r| FOOTER_MODE.captures(r))
        .and_then(|caps| {
            FOOTER_MODES
                .iter()
                .find(|(phrase, _)| *phrase == &caps[1])
                .map(|(_, key)| *key)
        })
}

fn on_model(status: &PtyAgentStatus, label: &str) -> bool {
    status.model.as_deref().and_then(display_name).as_deref() == Some(label)
}

/// The label claude's picker shows for a model id, named as the desktop names it: `claude-sonnet-5-5[1m]` → `Sonnet 5.5`.
fn display_name(id: &str) -> Option<String> {
    let bare = id.split('[').next()?;
    let bare = bare.trim_prefix("claude-");
    let bare = DATE_SUFFIX.replace(bare, "");
    let mut parts = bare.split('-');
    let family = parts.next()?;
    if family.is_empty() || !family.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    let version: Vec<&str> = parts.collect();
    if !version
        .iter()
        .all(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let mut name = family[..1].to_ascii_uppercase();
    name.push_str(&family[1..]);
    if !version.is_empty() {
        name.push(' ');
        name.push_str(&version.join("."));
    }
    Some(name)
}

fn failed(detail: impl Into<String>) -> CoreError {
    CoreError::PtyControlFailed {
        detail: detail.into(),
    }
}
