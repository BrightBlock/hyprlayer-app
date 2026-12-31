use std::fmt;

use crate::check::{Check, Config, Model, Rule};
use crate::kit::{Seq, Set};

const CALLS: usize = 4;
const MOST_HOOKS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Engine {
    Claude,
    CodexOverServer,
    CodexEmbedded,
    Opencode,
}

#[derive(Clone, Copy, Debug)]
pub struct Consts {
    engine: Engine,
    tools: &'static [Call],
    sub_agent_tools: &'static [Call],
    hooks_in_any_order: bool,
    parallel_calls: bool,
    claude_startup_prompt: bool,
    codex_startup_dialog: bool,
    spawner_answers: bool,
    codex_goes_on_after_decline: bool,
    guardian_reviews: bool,
    draws_dialog_after_hook: bool,
    resumes_thread: bool,
    remote_may_miss_requests: bool,
    has_first_prompt: bool,
    max_turns: u8,
    max_pipe: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Call {
    FirstTool,
    SecondTool,
    SubAgentTool,
    Question,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Calls(Set);

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Requests([Set; CALLS]);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Hook {
    #[default]
    SessionStart,
    UserPromptSubmit,
    PreToolUse(Call),
    PostToolUse(Call),
    PermissionRequest(Call),
    PermissionNotice,
    IdleNotice,
    Stop,
    Interrupt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    ComposerBeforeDialog,
    StartupDialog,
    Boot,
    InputBox,
    Turn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Status {
    Starting,
    Idle,
    Working,
    AwaitingPermission,
    AwaitingQuestion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Settle {
    Off,
    Armed,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FirstPrompt {
    Owed,
    Sent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Completion {
    Heard,
    OfThisTurn,
    OfAnEarlierTurn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum EndTimer {
    Off,
    OnThisTurn,
    OnAnEarlierTurn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ThreadLoad {
    Awaited,
    Over,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Screened {
    status: Status,
    startup_covers: Option<Status>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PtyAskFold {
    phase: Phase,
    started: bool,
    running: Calls,
    reviewing: Calls,
    open: Calls,
    undrawn: Calls,
    asked: Calls,
    allowed: Calls,
    status: Status,
    asks: Calls,
    deferred: Calls,
    ask_number: u8,
    startup_covers: Option<Status>,
    signalled: bool,
    settle: Settle,
    pipe: Seq<Hook, MOST_HOOKS>,
    first_prompt: FirstPrompt,
    answering: Option<u8>,
    delivered: Calls,
    remote_holds: Requests,
    resolving: Requests,
    turns: u8,
    idle_noted: bool,
    completion: Completion,
    end_timer: EndTimer,
    plugin_waits: bool,
    thread_load: ThreadLoad,
    remote_listens: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answerer {
    Person,
    Spawner,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Deliver { place: usize },
    RemoteTurnEnded,
    SettleWake,
    StartupPoll,
    WatchPoll,
    PromoteDeferred,
    ThreadLoaded,
    ThreadLoadUnseen,
    SendFirst,
    AnswerLands,
    RequestSeen(Call),
    RequestMissed(Call),
    ResolvedLands { call: Call, ask: u8 },
    RemoteHears,
    PluginIdle,
    CodexDraws,
    DialogDrawn(Call),
    PersonTrust,
    SpawnerTrust,
    Boot,
    PersonPrompt,
    ToolStart(Call),
    AskQuestion,
    AskPermission { call: Call, notice: bool },
    AskGuardian(Call),
    GuardianSettles { call: Call, approves: bool },
    GuardianHandsOver(Call),
    PersonAllow(Call),
    SpawnerAnswersQuestion,
    SpawnerAnswersHeld { call: Call, allows: bool },
    ToolEnd(Call),
    Decline { call: Call, by: Answerer },
    DeclineAndGoOn(Call),
    TurnEnds,
    Interrupt,
    IdleNotice,
    Rest,
}

fn when(guard: bool) -> Option<()> {
    guard.then_some(())
}

impl Engine {
    fn is_codex(self) -> bool {
        matches!(self, Self::CodexOverServer | Self::CodexEmbedded)
    }

    fn asks_questions(self) -> bool {
        matches!(self, Self::Claude | Self::Opencode)
    }

    fn has_a_screen_to_read(self) -> bool {
        matches!(self, Self::Claude | Self::CodexEmbedded)
    }
}

impl Consts {
    fn permission_calls(&self) -> impl Iterator<Item = Call> {
        self.tools.iter().chain(self.sub_agent_tools).copied()
    }

    fn calls(&self) -> impl Iterator<Item = Call> {
        let question = self.engine.asks_questions().then_some(Call::Question);
        self.permission_calls().chain(question)
    }

    fn codex_defers_asks(&self) -> bool {
        self.engine == Engine::CodexEmbedded && self.guardian_reviews
    }
}

impl Call {
    const ALL: [Self; CALLS] = [
        Self::FirstTool,
        Self::SecondTool,
        Self::SubAgentTool,
        Self::Question,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::FirstTool => "the first tool call",
            Self::SecondTool => "the second tool call",
            Self::SubAgentTool => "the sub-agent's tool call",
            Self::Question => "the question",
        }
    }
}

impl Calls {
    const NONE: Self = Self(Set::EMPTY);

    fn has(self, call: Call) -> bool {
        self.0.has(call as u8)
    }

    fn with(self, call: Call) -> Self {
        Self(self.0.with(call as u8))
    }

    fn without(self, call: Call) -> Self {
        Self(self.0.without(call as u8))
    }

    fn or(self, other: Self) -> Self {
        Self(self.0.or(other.0))
    }

    fn within(self, other: Self) -> bool {
        self.0.within(other.0)
    }

    fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    fn len(self) -> usize {
        self.0.len()
    }

    fn iter(self) -> impl Iterator<Item = Call> {
        Call::ALL.into_iter().filter(move |call| self.has(*call))
    }
}

impl FromIterator<Call> for Calls {
    fn from_iter<I: IntoIterator<Item = Call>>(calls: I) -> Self {
        calls.into_iter().fold(Self::NONE, Self::with)
    }
}

impl fmt::Debug for Calls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl Requests {
    fn asks_of(&self, call: Call) -> Set {
        self.0[call as usize]
    }

    fn add(&mut self, call: Call, asks: Set) {
        let mine = &mut self.0[call as usize];
        *mine = mine.or(asks);
    }

    fn remove(&mut self, call: Call, ask: u8) {
        self.0[call as usize].remove(ask);
    }

    fn take(&mut self, call: Call) -> Set {
        std::mem::take(&mut self.0[call as usize])
    }

    fn any_in(&self, ask: u8) -> bool {
        self.0.iter().any(|asks| asks.has(ask))
    }

    fn is_empty(&self) -> bool {
        self.0.iter().all(|asks| asks.is_empty())
    }

    fn iter(&self) -> impl Iterator<Item = (Call, u8)> {
        Call::ALL
            .into_iter()
            .flat_map(|call| self.asks_of(call).iter().map(move |ask| (call, ask)))
    }
}

impl fmt::Debug for Requests {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl Hook {
    fn raises_ask(self, consts: &Consts) -> bool {
        match self {
            Self::PermissionRequest(_) => !(consts.engine.is_codex() && consts.guardian_reviews),
            Self::PreToolUse(call) => call == Call::Question,
            _ => false,
        }
    }
}

impl Status {
    fn is_asking(self) -> bool {
        matches!(self, Self::AwaitingPermission | Self::AwaitingQuestion)
    }

    fn is_mid_turn(self) -> bool {
        self == Self::Working || self.is_asking()
    }

    fn settles(self, consts: &Consts) -> bool {
        consts.engine.has_a_screen_to_read() && self.is_mid_turn()
    }
}

impl PtyAskFold {
    fn screened(&self) -> Screened {
        Screened {
            status: self.status,
            startup_covers: self.startup_covers,
        }
    }

    fn unprompted(&self) -> Status {
        match self.startup_covers {
            Some(covered) if self.status == Status::AwaitingPermission => covered,
            _ => self.status,
        }
    }

    fn closed_ask(&self) -> Status {
        if self.startup_covers.is_some() {
            self.unprompted()
        } else {
            Status::Working
        }
    }

    fn show(&mut self, status: Status) {
        self.ask_number += u8::from(status.is_asking() && !self.status.is_asking());
        self.status = status;
    }

    fn close_ask(&mut self) {
        let status = self.closed_ask();
        if self.startup_covers.take().is_none() {
            self.asks = Calls::NONE;
        }
        self.show(status);
    }

    fn has_open_approval(&self, ask: u8) -> bool {
        self.remote_holds.any_in(ask) || self.resolving.any_in(ask)
    }

    fn fold(&self, consts: &Consts, hook: Hook) -> (Status, Calls) {
        let (status, asks) = (self.unprompted(), self.asks);
        let asking = status.is_asking();
        let (status, asks) = match hook {
            Hook::SessionStart if status == Status::Starting => (Status::Idle, asks),
            Hook::SessionStart => (status, asks),
            Hook::PreToolUse(Call::Question) => {
                (Status::AwaitingQuestion, asks.with(Call::Question))
            }
            Hook::PostToolUse(call) if asking && asks.or(self.deferred).has(call) => {
                let rest = asks.without(call);
                let request_open = consts.engine == Engine::CodexOverServer
                    && self.has_open_approval(self.ask_number);
                let keep_asking = request_open || self.another_deferred_shows(call);
                if rest.is_empty() && !keep_asking {
                    (Status::Working, rest)
                } else {
                    (status, rest)
                }
            }
            Hook::PreToolUse(_)
            | Hook::PostToolUse(_)
            | Hook::PermissionNotice
            | Hook::IdleNotice
                if asking =>
            {
                (status, asks)
            }
            Hook::UserPromptSubmit | Hook::PreToolUse(_) | Hook::PostToolUse(_) => {
                (Status::Working, asks)
            }
            Hook::PermissionRequest(_) if consts.engine.is_codex() && consts.guardian_reviews => {
                (if asking { status } else { Status::Working }, asks)
            }
            Hook::PermissionRequest(call) if consts.engine == Engine::Opencode => {
                (Status::AwaitingPermission, asks.with(call))
            }
            Hook::PermissionRequest(call) => (
                Status::AwaitingPermission,
                asks.without(Call::Question).with(call),
            ),
            Hook::PermissionNotice => (Status::AwaitingPermission, asks),
            Hook::IdleNotice | Hook::Stop | Hook::Interrupt => (Status::Idle, asks),
        };
        let asks = if status.is_asking() {
            asks
        } else {
            Calls::NONE
        };
        (status, asks)
    }

    fn another_deferred_shows(&self, ended: Call) -> bool {
        !self.deferred.without(ended).is_empty() && self.dialog_shown()
    }

    fn defer(&self, hook: Hook, status: Status) -> Calls {
        match hook {
            _ if !status.is_mid_turn() => Calls::NONE,
            Hook::PermissionRequest(call) => self.deferred.with(call),
            Hook::PostToolUse(call) => self.deferred.without(call),
            _ => self.deferred,
        }
    }

    fn start_turn_on_record(&mut self) {
        if self.end_timer == EndTimer::OnThisTurn {
            self.end_timer = EndTimer::OnAnEarlierTurn;
        }
        if self.completion == Completion::OfThisTurn {
            self.completion = Completion::OfAnEarlierTurn;
        }
    }

    fn apply(&mut self, consts: &Consts, hook: Hook) {
        let (status, asks) = self.fold(consts, hook);
        let leaves_ask_open =
            self.status.is_asking() && status.is_asking() && !hook.raises_ask(consts);
        if consts.codex_defers_asks() {
            self.deferred = self.defer(hook, status);
        }
        if hook == Hook::UserPromptSubmit || (!self.status.is_mid_turn() && status.is_mid_turn()) {
            self.start_turn_on_record();
        }
        self.show(status);
        self.asks = asks;
        self.startup_covers = None;
        self.signalled = true;
        if self.settle == Settle::Armed && !leaves_ask_open {
            self.settle = Settle::Stale;
        }
    }

    fn note_input(&mut self, consts: &Consts) {
        if self.status.settles(consts) {
            self.settle = Settle::Armed;
        }
    }

    fn ask_on_screen(&self) -> bool {
        !self.open.within(self.undrawn)
    }

    fn shows_input_box(&self, consts: &Consts) -> bool {
        !self.ask_on_screen()
            && match consts.engine {
                Engine::Claude => self.phase == Phase::InputBox,
                _ => self.phase != Phase::StartupDialog,
            }
    }

    fn settle_wake(&mut self, consts: &Consts) -> Option<()> {
        when(self.settle != Settle::Off)?;
        let armed = self.settle == Settle::Armed && self.status.settles(consts);
        let quiet = self.phase != Phase::Turn || self.ask_on_screen();
        if armed && self.status.is_asking() && !quiet {
            self.close_ask();
            return Some(());
        }
        self.settle = Settle::Off;
        if armed && quiet && self.shows_input_box(consts) {
            self.status = Status::Idle;
            self.asks = Calls::NONE;
            self.deferred = Calls::NONE;
        }
        Some(())
    }

    fn dialog_shown(&self) -> bool {
        self.phase == Phase::StartupDialog || self.ask_on_screen()
    }

    fn composer_shown(&self) -> bool {
        !self.ask_on_screen()
            && matches!(
                self.phase,
                Phase::ComposerBeforeDialog | Phase::InputBox | Phase::Turn
            )
    }

    fn after_startup_prompt(&self, showing: bool) -> Screened {
        let may_cover =
            self.status == Status::Starting || (self.status == Status::Idle && !self.signalled);
        match (showing, self.startup_covers) {
            (true, None) if may_cover => Screened {
                status: Status::AwaitingPermission,
                startup_covers: Some(self.status),
            },
            (true, _) | (false, None) => self.screened(),
            (false, Some(_)) => Screened {
                status: self.unprompted(),
                startup_covers: None,
            },
        }
    }

    fn after_codex_screen(&self, consts: &Consts) -> Screened {
        if self.dialog_shown() {
            return self.after_startup_prompt(true);
        }
        if !self.composer_shown() {
            return self.screened();
        }
        let read = self.after_startup_prompt(false);
        if read.status == Status::Starting && !consts.resumes_thread {
            Screened {
                status: Status::Idle,
                startup_covers: None,
            }
        } else {
            read
        }
    }

    fn startup_poll(&self) -> Option<Screened> {
        when(self.first_prompt == FirstPrompt::Owed)?;
        let read = self.after_startup_prompt(self.dialog_shown());
        (read != self.screened()).then_some(read)
    }

    fn watch_poll(&self, consts: &Consts) -> Option<Screened> {
        let read = match consts.engine {
            Engine::Claude if self.first_prompt == FirstPrompt::Sent => {
                self.after_startup_prompt(self.dialog_shown())
            }
            Engine::CodexOverServer | Engine::CodexEmbedded => self.after_codex_screen(consts),
            Engine::Claude | Engine::Opencode => return None,
        };
        let at_rest = matches!(self.status, Status::Starting | Status::Idle);
        when(!self.signalled && (self.startup_covers.is_some() || at_rest))?;
        (read != self.screened()).then_some(read)
    }

    fn take_screened(&mut self, read: Screened) {
        self.show(read.status);
        self.startup_covers = read.startup_covers;
    }

    fn promotes_deferred(&self, consts: &Consts) -> bool {
        consts.codex_defers_asks()
            && !self.deferred.is_empty()
            && self.status == Status::Working
            && self.ask_on_screen()
    }

    fn emit(&mut self, consts: &Consts, hooks: &[Hook]) -> Option<()> {
        when(self.pipe.len() + hooks.len() <= consts.max_pipe)?;
        self.pipe.extend(hooks.iter().copied());
        Some(())
    }

    fn can_paste(&self, consts: &Consts) -> bool {
        self.phase == Phase::InputBox
            && self.open.is_empty()
            && (self.status == Status::Idle
                || (consts.engine.is_codex() && self.status == Status::Starting))
    }

    fn pastes_first_prompt(&self, consts: &Consts) -> bool {
        self.first_prompt == FirstPrompt::Owed
            && self.can_paste(consts)
            && self.turns < consts.max_turns
    }

    fn start_turn(&mut self, consts: &Consts) -> Option<()> {
        let starts_session = match consts.engine {
            Engine::Claude => false,
            Engine::CodexOverServer | Engine::CodexEmbedded => !self.started,
            Engine::Opencode => self.turns == 0,
        };
        if starts_session {
            self.emit(consts, &[Hook::SessionStart, Hook::UserPromptSubmit])?;
        } else {
            self.emit(consts, &[Hook::UserPromptSubmit])?;
        }
        self.phase = Phase::Turn;
        self.started = true;
        self.asked = Calls::NONE;
        self.turns += 1;
        self.plugin_waits = consts.engine == Engine::Opencode;
        Some(())
    }

    fn answer_lands(&mut self, consts: &Consts) -> Option<()> {
        let answered = self.answering.take()?;
        if self.ask_number == answered && self.status.is_asking() && self.asks.len() <= 1 {
            self.close_ask();
        }
        self.note_input(consts);
        Some(())
    }

    fn request_seen(&mut self, call: Call) -> Option<()> {
        when(self.open.has(call) && !self.delivered.has(call))?;
        self.delivered = self.delivered.with(call);
        if !self.status.is_asking() {
            self.show(Status::AwaitingPermission);
        }
        let ask = Set::EMPTY.with(self.ask_number);
        self.remote_holds.add(call, ask);
        self.remote_listens = true;
        Some(())
    }

    fn request_missed(&mut self, call: Call) -> Option<()> {
        when(!self.remote_listens && self.open.has(call) && !self.delivered.has(call))?;
        self.delivered = self.delivered.with(call);
        Some(())
    }

    fn resolved_lands(&mut self, call: Call, ask: u8) {
        self.resolving.remove(call, ask);
        if self.status.is_asking() && self.ask_number == ask && !self.has_open_approval(ask) {
            self.close_ask();
        }
    }

    fn remote_turn_ended(&mut self, consts: &Consts) -> Option<()> {
        when(self.end_timer != EndTimer::Off)?;
        if self.end_timer == EndTimer::OnThisTurn && self.status != Status::Idle {
            self.apply(consts, Hook::Interrupt);
        }
        self.end_timer = EndTimer::Off;
        Some(())
    }

    fn can_start(&self, consts: &Consts, call: Call) -> bool {
        let nothing_waits = self.open.is_empty() && self.reviewing.is_empty();
        self.phase == Phase::Turn
            && !self.running.has(call)
            && !self.asked.has(call)
            && (nothing_waits || (consts.sub_agent_tools.contains(&call) && consts.parallel_calls))
            && (consts.parallel_calls || self.running.is_empty())
    }

    fn may_ask(&self, call: Call) -> bool {
        self.running.has(call) && !self.asked.has(call)
    }

    fn is_shown(&self, consts: &Consts, call: Call) -> bool {
        self.open.has(call)
            && self.undrawn.is_empty()
            && (consts.engine != Engine::CodexOverServer || self.delivered.has(call))
    }

    fn resolve(&mut self, calls: Calls) {
        for call in calls.iter() {
            let asks = self.remote_holds.take(call);
            self.resolving.add(call, asks);
            self.delivered = self.delivered.without(call);
        }
    }

    fn allow(&mut self, call: Call) {
        self.open = self.open.without(call);
        self.allowed = self.allowed.with(call);
        self.resolve(Calls::NONE.with(call));
    }

    fn go_on_without(&mut self, call: Call) {
        self.open = self.open.without(call);
        self.running = self.running.without(call);
        self.resolve(Calls::NONE.with(call));
    }

    fn complete_turn(&mut self, consts: &Consts) {
        self.phase = Phase::InputBox;
        if consts.engine == Engine::CodexOverServer {
            self.completion = Completion::OfThisTurn;
        }
    }

    fn cut_turn(&mut self, consts: &Consts) {
        self.complete_turn(consts);
        self.running = Calls::NONE;
        self.reviewing = Calls::NONE;
        self.open = Calls::NONE;
        self.undrawn = Calls::NONE;
        self.allowed = Calls::NONE;
        self.resolve(Call::ALL.into_iter().collect());
    }

    fn emit_decline(&mut self, consts: &Consts, call: Call) -> Option<()> {
        match consts.engine {
            Engine::Claude => Some(()),
            Engine::CodexOverServer | Engine::CodexEmbedded => {
                self.emit(consts, &[Hook::Interrupt])
            }
            Engine::Opencode => self.emit(
                consts,
                &[
                    Hook::PostToolUse(call),
                    Hook::PostToolUse(call),
                    Hook::Interrupt,
                ],
            ),
        }
    }

    fn emit_opencode_reply(&mut self, consts: &Consts, call: Call) -> Option<()> {
        match consts.engine {
            Engine::Opencode => self.emit(consts, &[Hook::PostToolUse(call)]),
            _ => Some(()),
        }
    }

    fn is_held(&self, consts: &Consts, call: Call) -> bool {
        call != Call::Question
            && self.status.is_asking()
            && match consts.engine {
                Engine::CodexOverServer => self.remote_holds.asks_of(call).has(self.ask_number),
                Engine::Claude | Engine::Opencode => self.asks.has(call),
                Engine::CodexEmbedded => false,
            }
    }

    fn spawner_may_answer(&self, consts: &Consts) -> bool {
        consts.spawner_answers && self.status.is_asking() && self.answering.is_none()
    }

    fn spawner_answers_held(&mut self, consts: &Consts, call: Call, allows: bool) -> Option<()> {
        let ask = self.ask_number;
        let others_open =
            match consts.engine {
                Engine::CodexOverServer => Call::ALL
                    .into_iter()
                    .filter(|other| *other != call)
                    .any(|other| {
                        self.remote_holds.asks_of(other).has(ask)
                            || self.resolving.asks_of(other).has(ask)
                    }),
                _ => self.asks.len() > 1,
            };
        if !others_open {
            self.status = Status::Working;
            self.asks = Calls::NONE;
        }
        match (allows, consts.engine) {
            (true, _) => {
                self.emit_opencode_reply(consts, call)?;
                self.allow(call);
            }
            (false, Engine::Opencode) => {
                self.emit_decline(consts, call)?;
                self.cut_turn(consts);
            }
            (false, _) => self.go_on_without(call),
        }
        Some(())
    }

    fn server_actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        let deliverable = if consts.hooks_in_any_order {
            self.pipe.len()
        } else {
            self.pipe.len().min(1)
        };
        out.extend((0..deliverable).map(|place| Action::Deliver { place }));
        out.extend(
            self.resolving
                .iter()
                .map(|(call, ask)| Action::ResolvedLands { call, ask }),
        );
        out.extend([
            Action::SettleWake,
            Action::StartupPoll,
            Action::WatchPoll,
            Action::PromoteDeferred,
            Action::ThreadLoaded,
            Action::ThreadLoadUnseen,
            Action::AnswerLands,
            Action::RemoteHears,
            Action::RemoteTurnEnded,
            Action::PluginIdle,
            Action::CodexDraws,
            Action::Rest,
        ]);
    }

    fn call_actions(&self, consts: &Consts, call: Call, out: &mut Vec<Action>) {
        if self.is_shown(consts, call) {
            out.extend([Action::PersonAllow(call), Action::DeclineAndGoOn(call)]);
            out.extend(
                [Answerer::Person, Answerer::Spawner].map(|by| Action::Decline { call, by }),
            );
        }
        if self.is_held(consts, call) {
            out.extend([true, false].map(|allows| Action::SpawnerAnswersHeld { call, allows }));
        }
        if self.undrawn.has(call) {
            out.push(Action::DialogDrawn(call));
        }
        if self.reviewing.has(call) {
            out.push(Action::GuardianHandsOver(call));
            out.extend([true, false].map(|approves| Action::GuardianSettles { call, approves }));
        }
        if consts.engine == Engine::CodexOverServer {
            out.extend([Action::RequestSeen(call), Action::RequestMissed(call)]);
        }
        out.push(Action::ToolEnd(call));
    }

    fn agent_actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        for call in consts.calls() {
            self.call_actions(consts, call, out);
        }
        for call in consts.permission_calls() {
            out.push(Action::ToolStart(call));
            if self.may_ask(call) {
                out.push(Action::AskPermission {
                    call,
                    notice: false,
                });
                if consts.engine == Engine::Claude {
                    out.push(Action::AskPermission { call, notice: true });
                }
                if consts.engine.is_codex() && consts.guardian_reviews {
                    out.push(Action::AskGuardian(call));
                }
            }
        }
        if consts.engine.asks_questions() {
            out.extend([Action::AskQuestion, Action::SpawnerAnswersQuestion]);
        }
        out.extend([
            Action::SendFirst,
            Action::PersonTrust,
            Action::SpawnerTrust,
            Action::Boot,
            Action::PersonPrompt,
            Action::TurnEnds,
            Action::Interrupt,
            Action::IdleNotice,
        ]);
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::Deliver { place } => {
                let hook = *self.pipe.as_slice().get(place)?;
                self.pipe.remove(place);
                self.apply(consts, hook);
            }
            Action::RemoteTurnEnded => self.remote_turn_ended(consts)?,
            Action::SettleWake => self.settle_wake(consts)?,
            Action::StartupPoll => {
                let read = self.startup_poll()?;
                self.take_screened(read);
            }
            Action::WatchPoll => {
                let read = self.watch_poll(consts)?;
                self.take_screened(read);
                if !read.status.is_asking() {
                    self.asks = Calls::NONE;
                }
            }
            Action::PromoteDeferred => {
                when(self.promotes_deferred(consts))?;
                self.show(Status::AwaitingPermission);
            }
            Action::ThreadLoaded => {
                when(self.thread_load == ThreadLoad::Awaited)?;
                self.apply(consts, Hook::SessionStart);
                self.thread_load = ThreadLoad::Over;
            }
            Action::ThreadLoadUnseen => {
                when(self.thread_load == ThreadLoad::Awaited)?;
                self.thread_load = ThreadLoad::Over;
            }
            Action::SendFirst => {
                when(self.pastes_first_prompt(consts))?;
                self.start_turn(consts)?;
                self.first_prompt = FirstPrompt::Sent;
            }
            Action::AnswerLands => self.answer_lands(consts)?,
            Action::RequestSeen(call) => self.request_seen(call)?,
            Action::RequestMissed(call) => self.request_missed(call)?,
            Action::ResolvedLands { call, ask } => self.resolved_lands(call, ask),
            Action::RemoteHears => {
                when(self.end_timer == EndTimer::Off)?;
                self.end_timer = match self.completion {
                    Completion::Heard => return None,
                    Completion::OfThisTurn => EndTimer::OnThisTurn,
                    Completion::OfAnEarlierTurn => EndTimer::OnAnEarlierTurn,
                };
                self.completion = Completion::Heard;
                self.remote_listens = true;
            }
            Action::PluginIdle => {
                when(self.plugin_waits && self.phase == Phase::InputBox)?;
                self.emit(consts, &[Hook::Stop])?;
                self.plugin_waits = false;
            }
            Action::CodexDraws => {
                when(self.phase == Phase::ComposerBeforeDialog)?;
                self.phase = Phase::StartupDialog;
            }
            Action::DialogDrawn(call) => {
                when(self.undrawn.has(call))?;
                self.undrawn = self.undrawn.without(call);
            }
            Action::PersonTrust => {
                when(self.phase == Phase::StartupDialog)?;
                self.phase = if consts.engine.is_codex() {
                    Phase::InputBox
                } else {
                    Phase::Boot
                };
                self.note_input(consts);
            }
            Action::SpawnerTrust => {
                when(!consts.engine.is_codex() && self.phase == Phase::StartupDialog)?;
                when(self.spawner_may_answer(consts))?;
                self.phase = Phase::Boot;
                self.answering = Some(self.ask_number);
            }
            Action::Boot => {
                when(self.phase == Phase::Boot)?;
                self.emit(consts, &[Hook::SessionStart])?;
                self.phase = Phase::InputBox;
                self.started = true;
            }
            Action::PersonPrompt => {
                when(self.phase == Phase::InputBox && self.open.is_empty())?;
                when(self.turns < consts.max_turns)?;
                when(self.started || consts.engine.is_codex())?;
                self.start_turn(consts)?;
                self.note_input(consts);
            }
            Action::ToolStart(call) => {
                when(self.can_start(consts, call))?;
                self.emit(consts, &[Hook::PreToolUse(call)])?;
                self.running = self.running.with(call);
            }
            Action::AskQuestion => {
                when(self.can_start(consts, Call::Question))?;
                self.emit(consts, &[Hook::PreToolUse(Call::Question)])?;
                self.running = self.running.with(Call::Question);
                self.open = self.open.with(Call::Question);
                self.asked = self.asked.with(Call::Question);
            }
            Action::AskPermission { call, notice } => {
                self.emit(consts, &[Hook::PermissionRequest(call)])?;
                if notice {
                    self.emit(consts, &[Hook::PermissionNotice])?;
                }
                self.asked = self.asked.with(call);
                self.open = self.open.with(call);
                if consts.draws_dialog_after_hook {
                    self.undrawn = self.undrawn.with(call);
                }
            }
            Action::AskGuardian(call) => {
                self.emit(consts, &[Hook::PermissionRequest(call)])?;
                self.asked = self.asked.with(call);
                self.reviewing = self.reviewing.with(call);
            }
            Action::GuardianSettles { call, approves } => {
                self.reviewing = self.reviewing.without(call);
                if approves {
                    self.allowed = self.allowed.with(call);
                } else {
                    self.running = self.running.without(call);
                }
            }
            Action::GuardianHandsOver(call) => {
                self.reviewing = self.reviewing.without(call);
                self.open = self.open.with(call);
            }
            Action::PersonAllow(call) => {
                self.emit_opencode_reply(consts, call)?;
                self.allow(call);
                self.note_input(consts);
            }
            Action::SpawnerAnswersQuestion => {
                when(consts.engine == Engine::Claude && self.open.has(Call::Question))?;
                when(self.spawner_may_answer(consts))?;
                self.allow(Call::Question);
                self.answering = Some(self.ask_number);
            }
            Action::SpawnerAnswersHeld { call, allows } => {
                when(self.open.has(call) && self.spawner_may_answer(consts))?;
                self.spawner_answers_held(consts, call, allows)?;
            }
            Action::ToolEnd(call) => {
                when(self.running.has(call) && !self.open.has(call) && !self.reviewing.has(call))?;
                self.emit(consts, &[Hook::PostToolUse(call)])?;
                self.running = self.running.without(call);
                self.allowed = self.allowed.without(call);
            }
            Action::Decline { call, by } => {
                match by {
                    Answerer::Person => self.note_input(consts),
                    Answerer::Spawner => {
                        when(consts.engine == Engine::Claude && call == Call::Question)?;
                        when(self.spawner_may_answer(consts))?;
                        self.answering = Some(self.ask_number);
                    }
                }
                self.emit_decline(consts, call)?;
                self.cut_turn(consts);
            }
            Action::DeclineAndGoOn(call) => {
                when(consts.engine.is_codex() && consts.codex_goes_on_after_decline)?;
                self.go_on_without(call);
                self.note_input(consts);
            }
            Action::TurnEnds => {
                when(self.phase == Phase::Turn && self.running.is_empty())?;
                when(self.reviewing.is_empty() && self.open.is_empty())?;
                self.emit(consts, &[Hook::Stop])?;
                self.complete_turn(consts);
            }
            Action::Interrupt => {
                when(self.phase == Phase::Turn)?;
                if consts.engine != Engine::Claude {
                    self.emit(consts, &[Hook::Interrupt])?;
                }
                self.cut_turn(consts);
                self.note_input(consts);
            }
            Action::IdleNotice => {
                when(consts.engine == Engine::Claude && self.phase == Phase::InputBox)?;
                when(self.started && !self.idle_noted && self.settle == Settle::Off)?;
                self.emit(consts, &[Hook::IdleNotice])?;
                self.idle_noted = true;
            }
            Action::Rest => {
                when(self.turns == consts.max_turns && self.phase == Phase::InputBox)?;
                when(self.is_quiescent(consts))?;
            }
        }
        Some(())
    }

    fn is_quiescent(&self, consts: &Consts) -> bool {
        self.pipe.is_empty()
            && self.settle == Settle::Off
            && self.answering.is_none()
            && self.resolving.is_empty()
            && self.allowed.is_empty()
            && self.reviewing.is_empty()
            && self.undrawn.is_empty()
            && self.thread_load == ThreadLoad::Over
            && (consts.engine != Engine::CodexOverServer || self.open.within(self.delivered))
            && !self.promotes_deferred(consts)
            && self.startup_poll().is_none()
            && !self.pastes_first_prompt(consts)
            && self.watch_poll(consts).is_none()
    }
}

impl Model for PtyAskFold {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                let every: Calls = c.calls().collect();
                let permission: Calls = c.permission_calls().collect();
                s.pipe.len() <= c.max_pipe
                    && [s.running, s.open, s.asked, s.allowed, s.asks, s.delivered]
                        .into_iter()
                        .all(|calls| calls.within(every))
                    && s.reviewing.within(permission)
                    && s.deferred.within(permission)
                    && matches!(
                        s.startup_covers,
                        None | Some(Status::Starting | Status::Idle)
                    )
            },
        },
        Rule {
            name: "PersonAskShown",
            means: "Once every hook has landed, an ask waiting for a person, from the main thread or a sub-agent, asked at once or handed over late, is always shown.",
            holds: |s, c| !s.is_quiescent(c) || s.open.is_empty() || s.status.is_asking(),
        },
        Rule {
            name: "AutoReviewSilent",
            means: "While Guardian reviews a call and no ask waits for a person, with nothing left to fold, the agent never shows asking.",
            holds: |s, _| {
                let only_guardian = s.open.is_empty() && !s.reviewing.is_empty();
                let landed = s.pipe.is_empty()
                    && s.settle == Settle::Off
                    && s.answering.is_none()
                    && s.resolving.is_empty();
                !(landed && only_guardian && s.status.is_asking())
            },
        },
        Rule {
            name: "AskingIffAsk",
            means: "Once every hook has landed, the agent shows asking exactly while one of its calls has an ask open.",
            holds: |s, c| {
                !matches!(s.phase, Phase::InputBox | Phase::Turn)
                    || s.status.is_asking() != s.open.is_empty()
                    || !s.is_quiescent(c)
            },
        },
        Rule {
            name: "IdleAfterStop",
            means: "At its input box with no turn running, the agent reads Idle, never Working or asking.",
            holds: |s, c| {
                s.phase != Phase::InputBox
                    || !s.started
                    || s.status == Status::Idle
                    || !s.is_quiescent(c)
            },
        },
        Rule {
            name: "BusyWhileTurn",
            means: "While a turn runs the agent never reads Idle.",
            holds: |s, c| s.phase != Phase::Turn || s.status.is_mid_turn() || !s.is_quiescent(c),
        },
        Rule {
            name: "FirstPromptLands",
            means: "A launch's first prompt is pasted once the agent is at its input box.",
            holds: |s, c| {
                s.phase != Phase::InputBox
                    || s.turns >= c.max_turns
                    || s.first_prompt == FirstPrompt::Sent
                    || !s.is_quiescent(c)
            },
        },
        Rule {
            name: "AnsweredNotAsking",
            means: "Once a call's ask was allowed and the call runs on, with nothing left to fold, the agent doesn't read asking, though the call's PostToolUse comes only when it ends.",
            holds: |s, _| {
                let landed = s.pipe.is_empty()
                    && s.settle == Settle::Off
                    && s.answering.is_none()
                    && s.resolving.is_empty();
                let runs_on = s.phase == Phase::Turn && s.open.is_empty() && !s.allowed.is_empty();
                !(landed && runs_on && s.status.is_asking())
            },
        },
        Rule {
            name: "StartupDialogAsks",
            means: "Once settled, a startup dialog on screen reads asking: the person must answer it.",
            holds: |s, c| {
                s.phase != Phase::StartupDialog
                    || s.status == Status::AwaitingPermission
                    || !s.is_quiescent(c)
            },
        },
        Rule {
            name: "AnsweredDialogIdles",
            means: "A codex back at its composer before its first turn, any startup dialog answered, reads Idle.",
            holds: |s, c| {
                let at_composer = c.engine.is_codex()
                    && s.turns == 0
                    && matches!(s.phase, Phase::ComposerBeforeDialog | Phase::InputBox);
                !at_composer
                    || (s.status == Status::Idle && s.startup_covers.is_none())
                    || !s.is_quiescent(c)
            },
        },
        Rule {
            name: "NeverAnswered",
            means: "Not a rule: it must fail, which shows an ask is raised, allowed and folded away in a settled state, so AskingIffAsk does not pass for want of one.",
            holds: |s, c| {
                !(s.phase == Phase::Turn
                    && s.ask_number > 0
                    && s.open.is_empty()
                    && s.status == Status::Working
                    && s.is_quiescent(c))
            },
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        assert!(consts.max_pipe <= MOST_HOOKS, "the pipe has too few places");
        let phase = match consts.engine {
            Engine::Claude if consts.claude_startup_prompt => Phase::StartupDialog,
            Engine::CodexOverServer | Engine::CodexEmbedded if consts.codex_startup_dialog => {
                Phase::ComposerBeforeDialog
            }
            Engine::CodexOverServer | Engine::CodexEmbedded => Phase::InputBox,
            Engine::Claude | Engine::Opencode => Phase::Boot,
        };
        vec![Self {
            phase,
            started: false,
            running: Calls::NONE,
            reviewing: Calls::NONE,
            open: Calls::NONE,
            undrawn: Calls::NONE,
            asked: Calls::NONE,
            allowed: Calls::NONE,
            status: Status::Starting,
            asks: Calls::NONE,
            deferred: Calls::NONE,
            ask_number: 0,
            startup_covers: None,
            signalled: false,
            settle: Settle::Off,
            pipe: Seq::default(),
            first_prompt: if consts.has_first_prompt {
                FirstPrompt::Owed
            } else {
                FirstPrompt::Sent
            },
            answering: None,
            delivered: Calls::NONE,
            remote_holds: Requests::default(),
            resolving: Requests::default(),
            turns: 0,
            idle_noted: false,
            completion: Completion::Heard,
            end_timer: EndTimer::Off,
            plugin_waits: false,
            thread_load: if consts.resumes_thread {
                ThreadLoad::Awaited
            } else {
                ThreadLoad::Over
            },
            remote_listens: !consts.remote_may_miss_requests,
        }]
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        self.server_actions(consts, out);
        let agent_is_free = consts.hooks_in_any_order || self.pipe.is_empty();
        if agent_is_free {
            self.agent_actions(consts, out);
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn say(action: &Action) -> String {
        let by_spawner = |allows: bool| if allows { "allows" } else { "denies" };
        match action {
            Action::Deliver { place: 0 } => "the server folds the oldest hook".into(),
            Action::Deliver { .. } => "the server folds a hook ahead of an older one".into(),
            Action::RemoteTurnEnded => {
                "5 s after codex's turn completed, the server checks that its hooks ended it".into()
            }
            Action::SettleWake => "the settle after your last input wakes".into(),
            Action::StartupPoll => "the first prompt's loop reads the screen".into(),
            Action::WatchPoll => "the server's startup watch reads the screen".into(),
            Action::PromoteDeferred => {
                "the server sees an approval on screen and shows the ask it had put off".into()
            }
            Action::ThreadLoaded => "codex's app-server says the resumed thread is loaded".into(),
            Action::ThreadLoadUnseen => {
                "the server gives up waiting for the resumed thread to load".into()
            }
            Action::SendFirst => "the server pastes the first prompt".into(),
            Action::AnswerLands => "the server records the spawner's answer".into(),
            Action::RequestSeen(call) => {
                format!(
                    "codex's app-server tells the server that {} asks",
                    call.name()
                )
            }
            Action::RequestMissed(call) => {
                format!(
                    "codex's app-server sends {}'s ask before the server listens to its thread",
                    call.name()
                )
            }
            Action::ResolvedLands { call, .. } => {
                format!("codex's app-server says {}'s ask was answered", call.name())
            }
            Action::RemoteHears => "codex's app-server says the turn completed".into(),
            Action::PluginIdle => "opencode's plugin reports the session idle".into(),
            Action::CodexDraws => "codex draws its startup dialog over the composer".into(),
            Action::DialogDrawn(call) => {
                format!("codex draws the approval dialog for {}", call.name())
            }
            Action::PersonTrust => "you answer the startup dialog".into(),
            Action::SpawnerTrust => "the spawner answers the startup prompt".into(),
            Action::Boot => "the agent starts its session".into(),
            Action::PersonPrompt => "you send a prompt".into(),
            Action::ToolStart(call) => format!("the agent starts {}", call.name()),
            Action::AskQuestion => "the agent asks you a question".into(),
            Action::AskPermission { call, .. } => {
                format!("the agent asks permission for {}", call.name())
            }
            Action::AskGuardian(call) => {
                format!("the agent sends {} to Guardian for review", call.name())
            }
            Action::GuardianSettles { call, approves } => {
                let verdict = if *approves { "approves" } else { "denies" };
                format!("Guardian {verdict} {}", call.name())
            }
            Action::GuardianHandsOver(call) => format!("Guardian hands {} to you", call.name()),
            Action::PersonAllow(call) => format!("you allow or answer {}", call.name()),
            Action::SpawnerAnswersQuestion => "the spawner answers the question on screen".into(),
            Action::SpawnerAnswersHeld { call, allows } => {
                format!("the spawner {} {}", by_spawner(*allows), call.name())
            }
            Action::ToolEnd(call) => format!("{} ends", call.name()),
            Action::Decline { call, by } => match by {
                Answerer::Person => format!("you decline {}", call.name()),
                Answerer::Spawner => format!("the spawner declines {}", call.name()),
            },
            Action::DeclineAndGoOn(call) => {
                format!(
                    "you decline {} and codex goes on with the turn",
                    call.name()
                )
            }
            Action::TurnEnds => "the agent's turn ends".into(),
            Action::Interrupt => "you press Esc mid-turn".into(),
            Action::IdleNotice => "claude notes it has sat at its input box for a minute".into(),
            Action::Rest => "nothing more happens".into(),
        }
    }

    fn scene(&self) -> String {
        let doing = match (self.phase, self.open.is_empty()) {
            (Phase::ComposerBeforeDialog, _) => "codex shows its composer, a dialog coming",
            (Phase::StartupDialog, _) => "a startup dialog waits for you",
            (Phase::Boot, _) => "the agent boots",
            (Phase::InputBox, _) => "the agent is at its input box",
            (Phase::Turn, true) => "a turn runs",
            (Phase::Turn, false) => "a turn waits for an answer",
        };
        let reads = match self.status {
            Status::Starting => "starting",
            Status::Idle => "idle",
            Status::Working => "working",
            Status::AwaitingPermission => "asking permission",
            Status::AwaitingQuestion => "asking a question",
        };
        format!(
            "{doing}, the tab reads {reads}, {} hooks in flight",
            self.pipe.len()
        )
    }
}

const RULES: &[&str] = &[
    "TypeOK",
    "AskingIffAsk",
    "IdleAfterStop",
    "BusyWhileTurn",
    "FirstPromptLands",
    "AnsweredNotAsking",
    "NeverAnswered",
];

const CLAUDE_DIALOG_RULES: &[&str] = &[
    "TypeOK",
    "AskingIffAsk",
    "IdleAfterStop",
    "BusyWhileTurn",
    "FirstPromptLands",
    "AnsweredNotAsking",
    "NeverAnswered",
    "StartupDialogAsks",
];

const CODEX_DIALOG_RULES: &[&str] = &[
    "TypeOK",
    "AskingIffAsk",
    "IdleAfterStop",
    "BusyWhileTurn",
    "FirstPromptLands",
    "AnsweredNotAsking",
    "StartupDialogAsks",
    "AnsweredDialogIdles",
    "NeverAnswered",
];

const REVIEW_RULES: &[&str] = &[
    "TypeOK",
    "PersonAskShown",
    "AutoReviewSilent",
    "AskingIffAsk",
    "IdleAfterStop",
    "BusyWhileTurn",
    "FirstPromptLands",
    "AnsweredNotAsking",
    "NeverAnswered",
];

const LATE_DIALOG_RULES: &[&str] = &[
    "TypeOK",
    "PersonAskShown",
    "AskingIffAsk",
    "IdleAfterStop",
    "BusyWhileTurn",
    "FirstPromptLands",
    "AnsweredNotAsking",
    "NeverAnswered",
];

fn launch(engine: Engine) -> Consts {
    Consts {
        engine,
        tools: &[Call::FirstTool, Call::SecondTool],
        sub_agent_tools: &[],
        hooks_in_any_order: false,
        parallel_calls: false,
        claude_startup_prompt: false,
        codex_startup_dialog: false,
        spawner_answers: false,
        codex_goes_on_after_decline: false,
        guardian_reviews: false,
        draws_dialog_after_hook: false,
        resumes_thread: false,
        remote_may_miss_requests: false,
        has_first_prompt: true,
        max_turns: 2,
        max_pipe: 2,
    }
}

fn any_order(engine: Engine) -> Consts {
    Consts {
        hooks_in_any_order: true,
        parallel_calls: true,
        ..launch(engine)
    }
}

fn check(name: &'static str, consts: Consts, rules: &'static [&'static str]) -> Box<dyn Check> {
    Box::new(Config::<PtyAskFold> {
        name,
        consts,
        rules,
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    let claude = Consts {
        claude_startup_prompt: true,
        ..launch(Engine::Claude)
    };
    let codex = launch(Engine::CodexOverServer);
    let embedded = launch(Engine::CodexEmbedded);
    let opencode = Consts {
        parallel_calls: true,
        max_pipe: 3,
        ..launch(Engine::Opencode)
    };
    let dialog = |codex: Consts, has_first_prompt: bool| Consts {
        codex_startup_dialog: true,
        has_first_prompt,
        ..codex
    };
    vec![
        check(
            "PtyAskFold-claude",
            Consts {
                spawner_answers: true,
                ..claude
            },
            RULES,
        ),
        check(
            "PtyAskFold-claude-trust",
            Consts {
                has_first_prompt: false,
                ..claude
            },
            CLAUDE_DIALOG_RULES,
        ),
        check("PtyAskFold-claude-async", any_order(Engine::Claude), RULES),
        check("PtyAskFold-codex", codex, RULES),
        check(
            "PtyAskFold-codex-decline",
            Consts {
                codex_goes_on_after_decline: true,
                ..codex
            },
            RULES,
        ),
        check("PtyAskFold-codex-embedded", embedded, RULES),
        check(
            "PtyAskFold-codex-dialog",
            dialog(codex, false),
            CODEX_DIALOG_RULES,
        ),
        check(
            "PtyAskFold-codex-dialog-embedded",
            dialog(embedded, false),
            CODEX_DIALOG_RULES,
        ),
        check(
            "PtyAskFold-codex-dialog-prompt",
            dialog(embedded, true),
            CODEX_DIALOG_RULES,
        ),
        check(
            "PtyAskFold-codex-autoreview",
            Consts {
                tools: &[Call::FirstTool],
                sub_agent_tools: &[Call::SubAgentTool],
                parallel_calls: true,
                spawner_answers: true,
                guardian_reviews: true,
                max_turns: 1,
                max_pipe: 3,
                ..codex
            },
            REVIEW_RULES,
        ),
        check(
            "PtyAskFold-codex-async",
            any_order(Engine::CodexOverServer),
            RULES,
        ),
        check("PtyAskFold-opencode", opencode, RULES),
        check(
            "PtyAskFold-opencode-async",
            Consts {
                hooks_in_any_order: true,
                ..opencode
            },
            RULES,
        ),
        check(
            "PtyAskFold-codex-embedded-parallel",
            Consts {
                parallel_calls: true,
                ..embedded
            },
            RULES,
        ),
        check(
            "PtyAskFold-codex-embedded-late-dialog",
            Consts {
                parallel_calls: true,
                draws_dialog_after_hook: true,
                ..embedded
            },
            LATE_DIALOG_RULES,
        ),
        check(
            "PtyAskFold-codex-embedded-autoreview",
            Consts {
                guardian_reviews: true,
                ..embedded
            },
            REVIEW_RULES,
        ),
        check(
            "PtyAskFold-codex-embedded-autoreview-parallel",
            Consts {
                tools: &[Call::FirstTool],
                sub_agent_tools: &[Call::SubAgentTool],
                parallel_calls: true,
                guardian_reviews: true,
                ..embedded
            },
            REVIEW_RULES,
        ),
        check(
            "PtyAskFold-codex-missed-request",
            Consts {
                remote_may_miss_requests: true,
                ..codex
            },
            RULES,
        ),
        check(
            "PtyAskFold-codex-resume",
            Consts {
                resumes_thread: true,
                ..codex
            },
            RULES,
        ),
        check(
            "PtyAskFold-opencode-spawner",
            Consts {
                spawner_answers: true,
                ..opencode
            },
            RULES,
        ),
    ]
}
