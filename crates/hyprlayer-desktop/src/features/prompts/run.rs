//! `runPrompt.ts`, `PromptArgsDialog.tsx`, `usePromptHotkeys.ts` and `runPromptTextInWorkstream`:
//! a custom prompt asks for its inputs, resolves against its workstream, then goes to the focused
//! live session or starts a general one. The shell runs it, so a run outlives the palette.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::Focusable as _;
use gpui::{
    App, AppContext as _, Context, Entity, Global, InteractiveElement as _, KeyDownEvent,
    KeystrokeEvent, ParentElement as _, Styled as _, Window, div,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_models::Stage;
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::{PromptContext as Resolved, WorkstreamView};
use hyprlayer_server::streams::{SessionEvents, StreamRequest, StreamResponse, StreamStartOpts};
use hyprlayer_ui::dialog::{Size, sized};
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::PromptContext;
use super::chord;
use super::model::{PromptInput, RunPlan, is_runnable};
use crate::features::goals::Launch;
use crate::features::terminal::ActionAgent;
use crate::navigation::Navigation;
use crate::tabs::kinds::TabPlace;
use crate::tabs::tree::{SESSION, TabSpec};
use hyprlayer_ui::button::Btn;
use hyprlayer_ui::field::text_input;

/// How the last run ended, for the drive bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Sent,
    /// Waiting on its session's launch.
    Queued,
    Started,
    Cancelled,
    /// A start for this workstream was already in flight.
    Skipped,
    Failed,
}

impl Outcome {
    fn key(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Queued => "queued",
            Self::Started => "started",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }
}

struct Ask {
    id: u64,
    name: String,
    fields: Vec<(PromptInput, Entity<InputState>)>,
}

/// A resolved run on its way to a session.
struct Delivery {
    name: String,
    text: String,
    title: String,
}

/// The runs in flight; one per app, as `promptStartsInFlight` and the args store are.
#[derive(Default)]
struct Runs {
    starting: HashSet<String>,
    /// Sessions this desktop started that aren't live until their launch returns, with the runs
    /// sent to them meanwhile.
    launching: HashMap<String, Vec<Delivery>>,
    asking: Option<Ask>,
    asks: u64,
    runs: u64,
    last: Option<(String, Outcome)>,
}

impl Global for Runs {}

fn runs(cx: &mut App) -> &mut Runs {
    cx.default_global::<Runs>()
}

/// The drive bridge's view of the runs.
pub fn dump(cx: &App) -> Value {
    let Some(r) = cx.try_global::<Runs>() else {
        return json!({ "asking": null, "starting": 0, "runs": 0, "last": null });
    };
    json!({
        "asking": r.asking.as_ref().map(|a| json!({
            "name": a.name,
            "fields": a.fields.iter().map(|(i, input)| json!({
                "label": i.shown_label(),
                "value": input.read(cx).value(),
            })).collect::<Vec<_>>(),
        })),
        "starting": r.starting.len(),
        "runs": r.runs,
        "last": r.last.as_ref().map(|(title, o)| json!({ "title": title, "outcome": o.key() })),
    })
}

/// The dialog closed without Run.
fn cancel_ask(id: u64, cx: &mut App) {
    if let Some(ask) = runs(cx).asking.take_if(|a| a.id == id) {
        runs(cx).last = Some((ask.name, Outcome::Cancelled));
    }
}

/// Takes the answers and closes the dialog; `None` once that ask was answered or replaced.
fn take_args(id: u64, window: &mut Window, cx: &mut App) -> Option<HashMap<String, String>> {
    let ask = runs(cx).asking.take_if(|a| a.id == id)?;
    let args = ask
        .fields
        .iter()
        .map(|(i, input)| (i.token.clone(), input.read(cx).value().to_string()))
        .collect();
    window.close_dialog(cx);
    Some(args)
}

impl Navigation {
    /// `runCustomPrompt` from the palette or a chord, in `context`'s workstream.
    pub fn run_prompt(
        &mut self,
        id: &str,
        context: &PromptContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = context.workstream.clone() else {
            return;
        };
        let Some(settings) = self.services.settings.read(cx).view() else {
            return;
        };
        let Some(prompt) = settings.prompts.custom.iter().find(|p| p.id == id) else {
            return;
        };
        let plan = RunPlan::new(prompt, Some(&view.item.project_path), "");
        runs(cx).runs += 1;
        if plan.asks() {
            self.ask_prompt_args(plan, view, window, cx);
        } else {
            let args = plan.seed();
            self.resolve_prompt(plan, view, args, window, cx);
        }
    }

    /// `askPromptArgs` + `PromptArgsDialog`: a newer ask cancels the open one.
    fn ask_prompt_args(
        &mut self,
        plan: RunPlan,
        view: WorkstreamView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(open) = runs(cx).asking.take() {
            runs(cx).last = Some((open.name, Outcome::Cancelled));
            window.close_dialog(cx);
        }
        let seed = plan.seed();
        let fields: Vec<(PromptInput, Entity<InputState>)> = plan
            .inputs
            .iter()
            .map(|i| {
                let value = seed.get(&i.token).cloned().unwrap_or_default();
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
                (i.clone(), input)
            })
            .collect();
        let id = {
            let r = runs(cx);
            r.asks += 1;
            r.asks
        };
        let subscriptions: Vec<_> = fields
            .iter()
            .map(|(_, input)| {
                let (plan, view) = (plan.clone(), view.clone());
                cx.subscribe_in(
                    input,
                    window,
                    move |this, _, event: &InputEvent, window, cx| {
                        if !matches!(event, InputEvent::PressEnter { .. }) {
                            return;
                        }
                        if let Some(args) = take_args(id, window, cx) {
                            this.resolve_prompt(plan.clone(), view.clone(), args, window, cx);
                        }
                    },
                )
            })
            .collect();
        let run = {
            let (nav, plan, view) = (cx.entity(), plan.clone(), view.clone());
            move |window: &mut Window, cx: &mut App| {
                if let Some(args) = take_args(id, window, cx) {
                    nav.update(cx, |n, cx| {
                        n.resolve_prompt(plan.clone(), view.clone(), args, window, cx)
                    });
                }
            }
        };
        let run = Rc::new(run);
        let focus = fields.first().map(|(_, input)| input.clone());
        runs(cx).asking = Some(Ask {
            id,
            name: plan.name.clone(),
            fields: fields.clone(),
        });
        let first = Rc::new(Cell::new(true));
        let subscriptions = Rc::new(subscriptions);
        let name = plan.name.clone();
        let shell = cx.entity().downgrade();
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            let _keep = &subscriptions;
            if first.replace(false)
                && let Some(input) = &focus
            {
                input.read(cx).focus_handle(cx).focus(window, cx);
            }
            let t = tokens(cx);
            let rows = fields.iter().enumerate().map(|(n, (i, input))| {
                let field = format!("prompt-args:field:{n}");
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .child(
                        div()
                            .typed(Type::Label)
                            .text_color(t.ink_dim)
                            .child(i.shown_label().to_uppercase()),
                    )
                    .child(tracked(
                        field,
                        div().relative().w_full().child(text_input(input, cx)),
                    ))
            });
            let run = run.clone();
            sized(dialog, Size::Sm, window)
                .close_button(false)
                .title(
                    div()
                        .typed(Type::Body)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(
                            div()
                                .text_color(t.accent)
                                .child(icon(Key::Prompt, IconSize::Md)),
                        )
                        .child(div().min_w_0().truncate().child(name.clone())),
                )
                .on_close(move |_, _, cx| cancel_ask(id, cx))
                .child(tracked(
                    "prompt-args",
                    div()
                        // Its chord's repeats land here once the first press has opened it.
                        .capture_key_down({
                            let shell = shell.clone();
                            move |e: &KeyDownEvent, _, cx| {
                                let _ = shell.update(cx, |n, _| n.key_held = e.is_held);
                            }
                        })
                        .relative()
                        .flex()
                        .flex_col()
                        .gap(zpx(12.0))
                        .children(rows),
                ))
                .footer(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .gap(zpx(8.0))
                        .child(Btn::new("prompt-args:cancel", "Cancel").render(
                            move |_, w, cx| {
                                cancel_ask(id, cx);
                                w.close_dialog(cx);
                            },
                            cx,
                        ))
                        .child(
                            Btn::new("prompt-args:run", "Run")
                                .primary()
                                .render(move |_, w, cx| run(w, cx), cx),
                        ),
                )
        });
    }

    /// Fills the workstream's variables when the body uses any, then delivers.
    fn resolve_prompt(
        &mut self,
        plan: RunPlan,
        view: WorkstreamView,
        args: HashMap<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !plan.needs_context() {
            let (text, title) = plan.resolve(None, &args);
            return self.deliver_prompt(view, plan.name, text, title, window, cx);
        }
        let id = view.item.id.clone();
        self.rpc(
            move |c| async move { c.workstream_prompt_context(id).await },
            move |this, result: Result<Resolved, _>, window, cx| match result {
                Ok(ctx) => {
                    let (text, title) = plan.resolve(Some(&ctx), &args);
                    this.deliver_prompt(view, plan.name, text, title, window, cx);
                }
                Err(e) => this.prompt_failed(&plan.name, &e, cx),
            },
            window,
            cx,
        );
    }

    fn prompt_failed(&mut self, name: &str, error: &crate::error::UiError, cx: &mut Context<Self>) {
        runs(cx).last = Some((name.to_string(), Outcome::Failed));
        let shown = crate::error::UiError {
            message: format!("Couldn't run {name}: {}", error.message),
            ..error.clone()
        };
        self.fail(&shown, cx);
    }

    fn focused_tab(&self, view: &WorkstreamView) -> TabPlace {
        let tab = self
            .state
            .tabs
            .get(&view.item.id)
            .and_then(|t| t.active_tab());
        TabPlace {
            workstream: view.item.id.clone(),
            project: view.item.project_path.clone(),
            tab: tab.map_or(0, |t| t.id),
            spec: tab.map_or_else(|| TabSpec::agent(""), |t| t.spec.clone()),
        }
    }

    /// `runPromptTextInWorkstream`: into the focused live session, else a new general session in
    /// the empty agent tab or a new tab; one start in flight per workstream.
    fn deliver_prompt(
        &mut self,
        view: WorkstreamView,
        name: String,
        text: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text.trim().is_empty() {
            return;
        }
        let place = self.focused_tab(&view);
        let run = Delivery { name, text, title };
        let key = (place.spec.kind == SESSION)
            .then(|| place.spec.key.clone())
            .flatten();
        let Some(session) = key else {
            return self.start_prompt_session(place, run, window, cx);
        };
        if let Some(waiting) = runs(cx).launching.get_mut(&session) {
            let title = run.title.clone();
            waiting.push(run);
            runs(cx).last = Some((title, Outcome::Queued));
            return;
        }
        if let Some(model) = self.session_model(&session, cx) {
            let live = (model.read(cx).entry()).is_some_and(|e| !is_terminal(e.view.state));
            return if live {
                self.send_prompts(session, vec![run].into_iter(), window, cx)
            } else {
                self.start_prompt_session(place, run, window, cx)
            };
        }
        // The desktop's list lags a session it just launched.
        self.rpc(
            |c| async move { c.list_active_sessions().await },
            move |this, result, window, cx| match result {
                Ok(active)
                    if active
                        .iter()
                        .any(|a| a.session.id == session && !is_terminal(a.session.state)) =>
                {
                    this.send_prompts(session, vec![run].into_iter(), window, cx)
                }
                Ok(_) => this.start_prompt_session(place, run, window, cx),
                Err(e) => this.prompt_failed(&run.name, &e, cx),
            },
            window,
            cx,
        );
    }

    /// Sends each run in turn, so the runs that waited on a launch land in the order made.
    fn send_prompts(
        &mut self,
        session: String,
        mut queue: std::vec::IntoIter<Delivery>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Delivery { name, text, title }) = queue.next() else {
            return;
        };
        // An open tab's store sends it, so that tab's transcript and queue hold the run.
        if let Some(model) = self.session_model(&session, cx) {
            let named = Some(title.clone());
            model.update(cx, |m, cx| m.send_message(text, Vec::new(), named, cx));
            runs(cx).last = Some((title, Outcome::Sent));
            return self.send_prompts(session, queue, window, cx);
        }
        let (id, named) = (session.clone(), title.clone());
        self.rpc(
            move |c| async move {
                c.send_desktop_message(id, text, Vec::new(), Some(named), None, None)
                    .await
            },
            move |this, result, window, cx| {
                match result {
                    Ok(_) => runs(cx).last = Some((title, Outcome::Sent)),
                    Err(e) => this.prompt_failed(&name, &e, cx),
                }
                this.send_prompts(session, queue, window, cx);
            },
            window,
            cx,
        );
    }

    fn start_prompt_session(
        &mut self,
        place: TabPlace,
        run: Delivery,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Delivery { name, text, title } = run;
        let ws = place.workstream.clone();
        if !runs(cx).starting.insert(ws.clone()) {
            runs(cx).last = Some((title, Outcome::Skipped));
            return;
        }
        let action = ActionAgent::new(Stage::General, &title).input(text.clone());
        if let Some(launched) = self.launch_action_in_cli(&ws, action, cx) {
            cx.spawn(async move |_, cx| {
                let outcome = match launched.wait().await {
                    true => Outcome::Started,
                    false => Outcome::Failed,
                };
                cx.update(|cx| {
                    runs(cx).starting.remove(&ws);
                    runs(cx).last = Some((title, outcome));
                });
            })
            .detach();
            return;
        }
        let features = self
            .services
            .connection
            .read(cx)
            .server_features()
            .unwrap_or_default();
        let launch =
            Launch::from_settings(self.services.settings.read(cx).view().as_ref(), &features);
        let (named, workstream) = (title.clone(), ws.clone());
        self.rpc(
            move |c| async move {
                let request = StreamRequest::StartStageSession {
                    workstream_id: workstream,
                    stage: Stage::General,
                    input: text,
                    attached_docs: Vec::new(),
                    opts: StreamStartOpts {
                        harness: Some(launch.harness),
                        model: launch.model,
                        effort: launch.effort,
                        permission_mode: launch.permission,
                        prompt_name: Some(named),
                        ..StreamStartOpts::default()
                    },
                    echo_user_messages: false,
                    with_meta: false,
                    all_partials: false,
                };
                let (response, stream_id, events) = c.open_session_stream(request).await?;
                let StreamResponse::StartStageSession { session, .. } = response else {
                    let _ = c.cancel_stream(stream_id).await;
                    return Err(WireError::protocol(
                        "start_stage_session was answered with another command's response",
                    ));
                };
                Ok((session.id, stream_id, events))
            },
            move |this, result, window, cx| {
                runs(cx).starting.remove(&ws);
                match result {
                    Ok((session, stream_id, events)) => {
                        runs(cx).last = Some((title.clone(), Outcome::Started));
                        if place.spec.kind == SESSION && place.spec.key.is_none() {
                            this.bind_session_tab(&place, &session, &title, cx);
                        } else {
                            this.select_agent_tab(&place.workstream, &session, &title, cx);
                        }
                        this.launch_prompt_session(name, session, stream_id, events, window, cx);
                    }
                    Err(e) => this.prompt_failed(&name, &e, cx),
                }
            },
            window,
            cx,
        );
    }

    fn launch_prompt_session(
        &mut self,
        name: String,
        session: String,
        stream_id: u64,
        events: SessionEvents,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        runs(cx).launching.insert(session.clone(), Vec::new());
        let id = session.clone();
        self.rpc(
            move |c| async move {
                // The session lives on in the server; this client never reads its stream.
                let launched = c.launch_and_converse(id).await;
                let _ = c.cancel_stream(stream_id).await;
                drop(events);
                launched
            },
            move |this, result, window, cx| {
                let waiting = runs(cx).launching.remove(&session).unwrap_or_default();
                match result {
                    Ok(()) => this.send_prompts(session, waiting.into_iter(), window, cx),
                    Err(e) => {
                        this.prompt_failed(&name, &e, cx);
                        for run in waiting {
                            this.prompt_failed(&run.name, &e, cx);
                        }
                    }
                }
            },
            window,
            cx,
        );
    }

    /// `usePromptHotkeys`: a custom prompt's chord, unless a command claims it or it is typing.
    pub fn on_prompt_chord(
        &mut self,
        event: &KeystrokeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.action.is_some() {
            return;
        }
        let mac = cfg!(target_os = "macos");
        let Some(pressed) = chord::from_keystroke(&event.keystroke, mac) else {
            return;
        };
        let Some(settings) = self.services.settings.read(cx).view() else {
            return;
        };
        if settings.prompts.custom.iter().all(|p| p.chord.is_none()) {
            return;
        }
        let reviewing = crate::features::review::shown(self);
        if chord::bound(&settings.keybindings.overrides, reviewing, mac).contains(&pressed) {
            return;
        }
        let typing = event.context_stack.iter().any(|c| c.contains("Input"));
        if typing && !chord::has_primary_modifier(&pressed) {
            return;
        }
        let Some(prompt) = settings.prompts.custom.iter().find(|p| {
            p.chord.as_deref().map(chord::normalize).as_deref() == Some(pressed.as_str())
        }) else {
            return;
        };
        let context = self.prompt_context(cx);
        let Some(view) = &context.workstream else {
            return;
        };
        if !is_runnable(prompt, Some(&view.item.project_path)) {
            return;
        }
        let id = prompt.id.clone();
        self.run_prompt(&id, &context, window, cx);
    }
}
