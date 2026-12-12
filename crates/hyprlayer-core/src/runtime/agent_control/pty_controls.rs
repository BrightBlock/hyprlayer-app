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
use super::pty_agents::{asking, PtyAgents};
use crate::error::{CoreError, Result};
use crate::runtime::HyprlayerRuntime;
use crate::terminal::screen::Screen;
use crate::terminal::PtySession;

const TYPE_GAP: Duration = Duration::from_millis(20);
const BEFORE_ENTER: Duration = Duration::from_millis(400);
const PICKER_OPEN: Duration = Duration::from_secs(3);
/// A TUI busy running a statusLine reads its input late; the Enter waits for the echo.
const ECHO_WAIT: Duration = Duration::from_secs(2);
/// How long a read waits for a screen it knows, or a key for what it moved: a loaded machine
/// paints late, and a read mid-repaint sees no picker at all.
const SCREEN_WAIT: Duration = Duration::from_secs(5);
const CONFIRM: Duration = Duration::from_secs(5);
const DIALOG_CONFIRM: Duration = Duration::from_secs(3);
const PLAN_CONFIRM: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(50);
const MAX_PRESSES: usize = 6;
/// Keys one `/model` route may press: every row of an expanded list and its scroll, both ways.
const MAX_ROUTE: usize = 48;

/// A picker footer's hint for `s`, the only part the driver relies on: 2.1.330 reorders the rest
/// and renames Enter's action to "save". The second is `/effort`'s before 2.1.330. The leading
/// space keeps a note like `Set model to opus for this session only` from reading as one.
const SESSION_HINTS: [&str; 2] = [" s to use this session only", " s for this session only"];
/// The `/model` picker's footer while "More models" is highlighted, folded and unfolded; 2.1.345
/// lowercases it.
const MORE_FOOTERS: [&str; 4] = [
    "Enter to expand · Esc to cancel",
    "enter to expand · esc to cancel",
    "Enter to collapse · Esc to cancel",
    "enter to collapse · esc to cancel",
];
const MODEL_TITLE: &str = "Select model";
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
            Ok(Picked::Confirmed) => return Ok(PtyControlOutcome::Applied),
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
                    |rows| {
                        effort_slider(rows).and_then(|s| s.selected()).as_deref() == Some(effort)
                    },
                    SESSION_ONLY,
                )
                .await?;
            Ok(drive
                .until_reported(CONFIRM, |s| s.effort.as_deref() == Some(effort))
                .await)
        }
        .await;
        match set {
            Ok(true) => Ok(()),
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
        let deadline = Instant::now() + SCREEN_WAIT;
        let mut last = None;
        loop {
            let now = read(&self.rows()?);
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
        let typed = self.until(ECHO_WAIT, shows).await?
            && self.settled_some(|rows| painted(rows, shows)).await? == Some(true);
        if typed {
            return self.key_soon(shows, ENTER).await;
        }
        Err(failed(if self.erase(command).await {
            format!("the agent's input didn't take {command}, so nothing was sent")
        } else {
            format!("the agent's input didn't take {command}, so nothing was sent; it may still hold part of it")
        }))
    }

    /// An Enter on anything else could submit a draft or pick a row. The line started empty, so
    /// once it shows exactly `typed`, that many backspaces remove only what was typed.
    async fn erase(&self, typed: &str) -> bool {
        if typed.is_empty() {
            return true;
        }
        if !matches!(
            self.until(ECHO_WAIT, |rows| shows_line(rows, typed)).await,
            Ok(true)
        ) {
            return false;
        }
        for _ in typed.chars() {
            if self.key_soon(ready, BACKSPACE).await.is_err() {
                return false;
            }
        }
        true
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
        let at = |rows: &[String]| effort_slider(rows).and_then(|s| s.selected_index());
        let on = |rows: &[String]| effort_slider(rows).is_some();
        let closed = || failed("claude's /effort picker closed");
        let slider = self.settled_some(effort_slider).await?.ok_or_else(closed)?;
        let target = slider
            .levels
            .iter()
            .position(|(level, _)| level == effort)
            .ok_or_else(|| failed(format!("this model has no {effort} effort")))?;
        let mut now = self.settled_some(at).await?.ok_or_else(closed)?;
        for _ in 0..slider.levels.len() {
            if now == target {
                return Ok(());
            }
            let key = if now > target { LEFT } else { RIGHT };
            match self.press(key, on, at).await? {
                Some(moved) if moved != now => now = moved,
                _ => break,
            }
        }
        if now == target {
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

    #[cfg(test)]
    fn labels(&self) -> Vec<&str> {
        (self.rows.iter())
            .filter_map(|r| match r {
                PickerRow::Model(l) => Some(l.as_str()),
                PickerRow::More { .. } => None,
            })
            .collect()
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
struct EffortSlider {
    /// Each level with its column on the labels row.
    levels: Vec<(String, usize)>,
    /// The `▲` column on the row above.
    marker: Option<usize>,
}

impl EffortSlider {
    fn selected_index(&self) -> Option<usize> {
        let marker = self.marker?;
        (0..self.levels.len()).min_by_key(|&i| {
            let (level, col) = &self.levels[i];
            (col + level.len() / 2).abs_diff(marker)
        })
    }

    fn selected(&self) -> Option<String> {
        Some(self.levels[self.selected_index()?].0.clone())
    }
}

fn effort_slider(rows: &[String]) -> Option<EffortSlider> {
    if input_line(rows).is_some() {
        return None;
    }
    let footer = session_footer(rows)?;
    let (at, levels) = rows[..footer]
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, row)| level_row(row).map(|levels| (i, levels)))?;
    let marker = at
        .checked_sub(1)
        .and_then(|i| rows[i].chars().position(|c| c == '▲'));
    Some(EffortSlider { levels, marker })
}

/// `low     medium     high     xhigh      max      Tab to toggle`: the levels before "Tab".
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
        if word == "Tab" {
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

/// codex's composer: a `›` row under a rule. An approval or any other dialog takes the whole
/// bottom pane, its rules too, and a past prompt's `›` row in the transcript sits under none.
pub(super) fn codex_ready(rows: &[String]) -> bool {
    rows.windows(2).any(|w| {
        is_rule(&w[0])
            && w[1]
                .strip_prefix('›')
                .is_some_and(|rest| !rest.trim_start().starts_with(|c: char| c.is_ascii_digit()))
    })
}

/// `ready` for a box a multi-line paste may have grown: a `❯` line under a rule, nothing over it.
pub(super) fn composing(rows: &[String]) -> bool {
    !covered(rows)
        && rows
            .windows(2)
            .any(|w| is_rule(&w[0]) && w[1].starts_with('❯'))
}

/// Why a paste into claude's input box would land wrong; `None` when it would land as a message.
pub(super) fn paste_refusal(screen: &Screen) -> Option<&'static str> {
    let Some((rows, bright)) = screen.rows_and_bright() else {
        return Some("the agent's screen can't be read");
    };
    if !ready(&rows) {
        Some("the agent is showing a prompt")
    } else if has_draft(&rows, &bright) {
        Some("the agent's input holds a person's draft, which a message would send")
    } else {
        None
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

pub(super) fn covered(rows: &[String]) -> bool {
    rows.iter().any(|r| r.contains("Enter to confirm"))
        || rfind_wrapped(rows, "Esc to cancel").is_some()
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

/// The newest row `text` starts on; a narrow terminal wraps a footer at words onto up to three rows,
/// indenting the rest.
fn rfind_wrapped(rows: &[String], text: &str) -> Option<usize> {
    (0..rows.len()).rev().find(|&i| {
        let mut joined = rows[i].trim_end().to_string();
        joined.contains(text)
            || rows[i + 1..].iter().take(2).any(|next| {
                joined.push(' ');
                joined.push_str(next.trim());
                joined.contains(text)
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
    let bare = bare.strip_prefix("claude-").unwrap_or(bare);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::screen::spawn_theme;

    /// Logged-out captures from `capture.py`, so their rows are the API-billing layout.
    const CAPTURES: [&str; 4] = [
        "2.1.326-120x40",
        "2.1.326-68x30",
        "2.1.330-120x40",
        "2.1.330-68x30",
    ];

    /// A capture's screen as `Screen::rows` reads it, at the size it was recorded.
    fn screen(name: &str) -> Vec<String> {
        let path = format!(
            "{}/tests/fixtures/claude_tui/{name}.bin",
            env!("CARGO_MANIFEST_DIR")
        );
        let bytes = std::fs::read(&path).expect("read the capture");
        let (cols, rows) = name
            .rsplit_once('-')
            .and_then(|(_, size)| size.split_once('x'))
            .expect("a <cols>x<rows> suffix");
        let (replies, _) = std::sync::mpsc::channel();
        let screen = Screen::new(
            (rows.parse().unwrap(), cols.parse().unwrap()),
            spawn_theme(&[]),
            replies,
        )
        .expect("a screen");
        screen.feed(&bytes);
        screen.rows().expect("the screen reads")
    }

    fn report(failures: Vec<String>) {
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    /// The input box as a TUI paints it, and the same screen cleared for its next repaint.
    fn input_box() -> Vec<String> {
        let rule = "─".repeat(40);
        vec![rule.clone(), "❯\u{a0}".into(), rule]
    }

    #[tokio::test(start_paused = true)]
    async fn a_repaint_after_the_read_that_passed_doesnt_stop_the_key() {
        let mut reads = vec![input_box(), vec![String::new(); 3]].into_iter();
        let outcome = when_shown(|| Ok(Some(reads.next().unwrap_or_default())), ready).await;
        assert!(outcome.is_ok(), "{outcome:?}");
    }

    #[test]
    fn a_screen_mid_repaint_reads_as_neither_ready_nor_a_prompt() {
        assert_eq!(painted(&vec![String::new(); 3], ready), None);
        assert_eq!(painted(&input_box(), ready), Some(true));
        let prompt = vec![" Do you want to proceed?".into(), " Esc to cancel".into()];
        assert_eq!(painted(&prompt, ready), Some(false));
    }

    #[tokio::test(start_paused = true)]
    async fn a_screen_that_never_shows_stops_the_key() {
        let outcome = when_shown(|| Ok(Some(vec![String::new(); 3])), ready).await;
        assert!(outcome.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_that_asks_stops_the_key() {
        let outcome = when_shown(|| Ok(None), ready).await;
        assert!(outcome.is_err());
    }

    #[test]
    fn each_claudes_model_picker_routes_to_session_only() {
        let mut failures = Vec::new();
        for capture in CAPTURES {
            let rows = screen(&format!("model-{capture}"));
            let mut fail = |what: &str| failures.push(format!("{capture}: {what}"));
            match model_picker(&rows) {
                None => fail("no /model picker read"),
                Some(picker) => {
                    if picker.labels()
                        != [
                            "Default (recommended)",
                            "Opus 5.5",
                            "Fable 5.2",
                            "Sonnet 5.5",
                            "Haiku 5.5",
                        ]
                    {
                        fail(&format!("rows read as {:?}", picker.labels()));
                    }
                    if picker.folded().is_some() || picker.unfolded() {
                        fail("a More models row read where none shows");
                    }
                }
            }
            if highlighted(&rows).as_deref() != Some("Opus 5.5") {
                fail("`s` would not pick the lit Opus 5.5 row");
            }
            if !showing_picker(&rows) {
                fail("dismiss would leave it open");
            }
            if ready(&rows) || effort_slider(&rows).is_some() {
                fail("read as the input box or the effort slider");
            }
            if switch_dialog_for(&rows, "Opus 5.5") {
                fail("Enter allowed while the picker shows");
            }
        }
        report(failures);
    }

    /// A logged-in 2.1.345's `/model` screen, as `tmux capture-pane` printed it.
    fn text_screen(name: &str) -> Vec<String> {
        let path = format!(
            "{}/tests/fixtures/claude_tui/model-2.1.345-{name}.txt",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(&path).expect("read the capture");
        text.lines().map(str::to_string).collect()
    }

    const BASE: [&str; 5] = [
        "Default (recommended)",
        "Opus 5.5",
        "Fable 5.2",
        "Sonnet 5.5",
        "Haiku 5.5",
    ];
    const MORE: [&str; 9] = [
        "Fable 5.1",
        "Haiku 4.5",
        "Sonnet 5",
        "Opus 5",
        "Fable 5",
        "Opus 4.8",
        "Opus 4.7",
        "Opus 4.6",
        "Sonnet 4.6",
    ];

    #[test]
    fn claude_2_1_345_reads_its_folded_and_unfolded_model_list() {
        let mut failures = Vec::new();
        for size in ["120x45", "68x30"] {
            let mut fail = |what: String| failures.push(format!("{size}: {what}"));
            let read = |state: &str| {
                let rows = text_screen(&format!("{state}-{size}"));
                (
                    model_picker(&rows),
                    highlighted(&rows),
                    showing_picker(&rows),
                )
            };
            match read("row1") {
                (Some(p), Some(lit), true) if p.labels() == BASE && p.folded() == Some(5) => {
                    if lit != BASE[0] {
                        fail(format!("row1 lit {lit}"));
                    }
                }
                (p, lit, shown) => fail(format!("row1 read {p:?} {lit:?} {shown}")),
            }
            match read("more") {
                (Some(p), None, true) if p.lit_folded() => {}
                (p, lit, shown) => fail(format!("more read {p:?} {lit:?} {shown}")),
            }
            match read("open-more") {
                (Some(p), None, true)
                    if p.unfolded() && p.lit() == Some(&PickerRow::More { open: true }) => {}
                (p, lit, shown) => fail(format!("open-more read {p:?} {lit:?} {shown}")),
            }
            for (state, want) in [("open-row6", "Fable 5.1"), ("open-row14", "Sonnet 4.6")] {
                match read(state) {
                    (Some(p), Some(lit), true) if lit == want && p.unfolded() => {}
                    (p, lit, shown) => fail(format!("{state} read {p:?} {lit:?} {shown}")),
                }
            }
            let clips = |state: &str| {
                model_picker(&text_screen(&format!("{state}-{size}"))).map(|p| (p.above, p.below))
            };
            let narrow = size == "68x30";
            for (state, want) in [
                ("open-row6", (false, narrow)),
                ("open-row14", (narrow, false)),
            ] {
                if clips(state) != Some(want) {
                    fail(format!("{state} clipped {:?}, not {want:?}", clips(state)));
                }
            }
        }
        report(failures);
    }

    /// claude's `/model` list as it behaves: arrows wrap, Enter on "More models" folds or unfolds
    /// it, and a list longer than `view` rows scrolls to keep the lit row shown.
    struct Picker {
        open: bool,
        cursor: usize,
        top: usize,
        view: usize,
    }

    impl Picker {
        fn list(&self) -> Vec<PickerRow> {
            let model = |l: &&str| PickerRow::Model(l.to_string());
            (BASE.iter().map(model))
                .chain([PickerRow::More { open: self.open }])
                .chain(MORE.iter().filter(|_| self.open).map(model))
                .collect()
        }

        fn shown(&self) -> ModelPicker {
            let list = self.list();
            let end = (self.top + self.view).min(list.len());
            ModelPicker {
                rows: list[self.top..end].to_vec(),
                highlighted: Some(self.cursor - self.top),
                above: self.top > 0,
                below: end < list.len(),
            }
        }

        fn key(&mut self, key: &[u8]) {
            let len = self.list().len();
            self.cursor = match key {
                DOWN => {
                    assert!(self.cursor + 1 < len, "pressed down round the wrap");
                    self.cursor + 1
                }
                UP => {
                    assert!(self.cursor > 0, "pressed up round the wrap");
                    self.cursor - 1
                }
                _ => unreachable!(),
            };
            self.top = self
                .top
                .min(self.cursor)
                .max((self.cursor + 1).saturating_sub(self.view));
        }

        fn route(&mut self, label: &str) -> Option<String> {
            let mut scan = DOWN;
            for _ in 0..MAX_ROUTE {
                match step(&self.shown(), label, &mut scan) {
                    Step::Here => {
                        return Some(format!("{:?}", self.list()[self.cursor]));
                    }
                    Step::Missing => return None,
                    Step::Unfold => {
                        assert_eq!(self.list()[self.cursor], PickerRow::More { open: false });
                        self.open = true;
                    }
                    Step::Key(key) => self.key(key),
                }
            }
            panic!("no route to {label} within {MAX_ROUTE} keys");
        }
    }

    /// Haiku 4.5 sits under a folded "More models" on 2.1.345; the route opens it and reaches it
    /// from any row, in a tall terminal or a scrolling one, and says when a model isn't listed.
    #[test]
    fn the_model_route_reaches_every_listed_model_and_misses_the_rest() {
        for view in [20, 8] {
            for open in [false, true] {
                let len = Picker {
                    open,
                    cursor: 0,
                    top: 0,
                    view,
                }
                .list()
                .len();
                for start in 0..len {
                    for label in BASE.iter().chain(&MORE) {
                        let mut picker = Picker {
                            open,
                            cursor: start,
                            top: start.saturating_sub(view - 1),
                            view,
                        };
                        assert_eq!(
                            picker.route(label),
                            Some(format!("{:?}", PickerRow::Model(label.to_string()))),
                            "view {view}, open {open}, from row {start}"
                        );
                    }
                    let mut picker = Picker {
                        open,
                        cursor: start,
                        top: start.saturating_sub(view - 1),
                        view,
                    };
                    assert_eq!(picker.route("Opus 4.1"), None);
                }
            }
        }
    }

    /// `highlight` against `fake_model_picker.py`, a 2.1.345 `/model` list that takes each key
    /// after the matching stall in `stalls` (seconds) and logs every Enter and wrap-round.
    #[cfg(unix)]
    async fn highlight_on_fake_picker(stalls: &str, start: usize, label: &str) -> (bool, String) {
        use super::super::pty_agents::{PtyLaunchEntry, CLAUDE_ENGINE};
        use crate::terminal::SpawnTerminal;
        use hyprlayer_models::PtyAgent;

        let dir = tempfile::tempdir().unwrap();
        let rt = super::super::test_runtime(dir.path()).await;
        let log = dir.path().join("keys.log");
        let script = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/claude_tui/fake_model_picker.py"
        );
        let pty = PtySession::spawn(SpawnTerminal {
            shell: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                format!("exec python3 {script} {} '{stalls}' {start}", log.display()),
            ],
            cwd: dir.path().to_path_buf(),
            cols: 120,
            rows: 45,
            env: Vec::new(),
            workstream_id: "ws".into(),
        })
        .unwrap();
        rt.pty_agents.register(PtyLaunchEntry {
            agent: PtyAgent {
                terminal_id: "t-model".into(),
                workstream_id: "ws".into(),
                engine_id: CLAUDE_ENGINE.into(),
                state: PtyAgentState::Idle,
                provider_session_id: Some("p1".into()),
                activity: None,
                last_reply: None,
                last_reply_stale: false,
                spawned_by: None,
                hooked: true,
                title: None,
                status: Default::default(),
                turn_started_at: None,
                tasks: None,
            },
            session: pty.clone(),
            token: None,
            remote: None,
            record: None,
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: Default::default(),
            claude_tasks: None,
        });
        let target = rt.pty_agents.snapshot("t-model").unwrap();
        let drive = Drive {
            agents: rt.pty_agents.clone(),
            pty: target.session,
            screen: target.screen.unwrap(),
            terminal_id: "t-model".into(),
            _input: target.input.try_lock_owned().unwrap(),
        };
        assert!(
            drive
                .until(SCREEN_WAIT, |rows| model_picker(rows).is_some())
                .await
                .unwrap(),
            "the fake picker never painted: {:?}",
            drive.rows()
        );
        let reached = matches!(drive.highlight(label).await, Ok(true));
        tokio::time::sleep(Duration::from_secs(2)).await;
        pty.kill();
        (reached, std::fs::read_to_string(&log).unwrap_or_default())
    }

    /// The control: a picker that keeps up gets one Enter, on "More models", and no wrap.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_route_unfolds_more_models_on_a_picker_that_keeps_up() {
        let (reached, keys) = highlight_on_fake_picker("", 4, "Haiku 4.5").await;
        assert!(reached, "never reached Haiku 4.5; keys {keys:?}");
        assert_eq!(keys, "ENTER on <more>\n");
    }

    /// claude reads input late while busy (see `ECHO_WAIT`). A down arrow it holds past
    /// `SCREEN_WAIT` makes `press` give up and `highlight` press again from the stale screen; the
    /// first lands on a folded "More models", the Enter for it goes out, and claude takes the
    /// second arrow first: round the wrap onto Default, then Enter saves it as the account default.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_late_arrow_never_turns_the_unfold_enter_into_a_saved_default() {
        let (_, keys) = highlight_on_fake_picker("5.5,1.0", 4, "Haiku 4.5").await;
        let wrong: Vec<&str> = keys
            .lines()
            .filter(|l| {
                l.starts_with("WRAP") || (l.starts_with("ENTER") && *l != "ENTER on <more>")
            })
            .collect();
        assert!(
            wrong.is_empty(),
            "claude took {wrong:?}; every key: {keys:?}"
        );
    }

    #[test]
    fn each_claudes_effort_slider_reads_its_level() {
        let mut failures = Vec::new();
        for capture in CAPTURES {
            let rows = screen(&format!("effort-{capture}"));
            let mut fail = |what: &str| failures.push(format!("{capture}: {what}"));
            match effort_slider(&rows) {
                None => fail("no /effort slider read"),
                Some(slider) if slider.selected().as_deref() != Some("medium") => {
                    fail(&format!("selected {:?}, not medium", slider.selected()))
                }
                Some(_) => {}
            }
            if !showing_picker(&rows) {
                fail("dismiss would leave it open");
            }
            if model_picker(&rows).is_some() || ready(&rows) {
                fail("read as the /model picker or the input box");
            }
        }
        report(failures);
    }

    #[test]
    fn claude_2_1_330_notes_a_session_only_switch() {
        let rows = screen("session-2.1.330-68x30");
        assert!(ready(&rows) && !showing_picker(&rows));
        assert!(switch_noted(&rows, "Opus 5.5"));
    }
}
