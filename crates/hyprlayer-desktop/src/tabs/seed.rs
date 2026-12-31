//! A workstream's first tabs: `initialTabState`. Tab state is the client's own, so a workstream
//! this client has not used yet also adopts the agent-spawned sessions and PTY agents running in
//! it, as `adoptSpawned` would have; a session the user started opens only when asked for.

use std::collections::{HashMap, HashSet};

use gpui::{App, Context};
use hyprlayer_core::RuntimeEvent;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::settings::{AppSettings, MultiplexerSettings};
use hyprlayer_models::{PtyAgent, Session, SessionOrigin, Stage, UiRequest};
use hyprlayer_proto::WireError;

use crate::features::terminal::{TERMINAL, agent_tab, attached_tab, is_agent_tab};
use crate::format::{session_title, stage_label};
use crate::navigation::{Navigation, Route};
use crate::tabs::tree::{SESSION, TabSpec, WsTabs};

#[derive(Default)]
pub struct Seeds {
    done: HashSet<String>,
    reading: HashSet<String>,
    /// Spawned into while its read was out, so the read may predate them.
    missed: HashSet<String>,
    /// Wait for a settled read strictly newer than this `value_read()`, so reconciliation does not
    /// depend on whether `Query` or `Navigation` received `Connected`/`EventsMissed` first.
    reconcile_sessions_after: Option<u64>,
    reconcile_ptys_after: Option<u64>,
}

struct Running {
    settings: AppSettings,
    sessions: Vec<ActiveSession>,
    ptys: Vec<PtyAgent>,
}

/// The session or PTY a tab shows.
pub fn running(spec: &TabSpec) -> Option<&str> {
    let key = spec.key.as_deref()?;
    match spec.kind.as_str() {
        SESSION => Some(key),
        TERMINAL => key.split_once('@').map(|(_, terminal)| terminal),
        _ => None,
    }
}

/// An agent-spawned session's tab: running for whoever spawned it, so closing it detaches.
fn spawned_session(id: &str, session: Option<&Session>) -> TabSpec {
    TabSpec {
        origin: Some(SessionOrigin::Agent),
        adopted: true,
        untitled: session.is_none_or(|s| s.title.is_none()),
        ..TabSpec::keyed(
            SESSION,
            id,
            session.map_or_else(|| "Agent".into(), session_title),
        )
    }
}

/// `openSessionTab`'s tab for a listed session, titled as its row is.
pub fn session_tab(s: &Session) -> TabSpec {
    TabSpec {
        origin: Some(s.origin),
        untitled: s.title.is_none(),
        ..TabSpec::keyed(SESSION, &s.id, session_title(s))
    }
}

/// Whether the agent tab bound to `terminal` takes its agent's `title`. An action's tab keeps its
/// own; any other follows each title the agent gets, as a `/clear`'s new conversation gets one.
fn takes_pty_title(spec: &TabSpec, terminal: &str, title: &str) -> bool {
    is_agent_tab(spec)
        && spec.action.is_none()
        && running(spec) == Some(terminal)
        && spec.title != title
}

/// A PTY agent's tab, titled as the agent is, which then holds that title.
pub(crate) fn pty_tab(p: PtyAgent) -> TabSpec {
    TabSpec {
        title_locked: p.title.is_some(),
        ..attached_tab(&p.terminal_id, p.title.unwrap_or(p.engine_id))
    }
}

/// What a missed spawn leaves to adopt: live agent sessions, and every PTY agent, whose titles land
/// in their tabs once those spawned by an agent, ended or not, are adopted.
async fn spawned(
    client: &hyprlayer_client::client::RpcClient,
) -> Result<(Vec<ActiveSession>, Vec<PtyAgent>), WireError> {
    let (sessions, ptys) =
        tokio::try_join!(client.list_active_sessions(), client.list_pty_agents(None))?;
    Ok((
        (sessions.into_iter())
            .filter(|a| a.session.origin == SessionOrigin::Agent && a.session.archived_at.is_none())
            .collect(),
        ptys,
    ))
}

/// Nothing but the default tab, never opened on anything.
fn untouched(tabs: Option<&WsTabs>) -> bool {
    tabs.is_none_or(|t| {
        t.archived.is_empty()
            && matches!(t.tabs.as_slice(), [tab] if tab.spec.kind == SESSION && tab.spec.key.is_none())
    })
}

/// `newTabEngineId`: with the multiplexer on, a new agent tab runs its default engine.
pub fn new_tab_engine(settings: Option<&AppSettings>) -> Option<String> {
    let m = &settings?.multiplexer;
    MultiplexerSettings {
        actions_in_cli: true,
        ..m.clone()
    }
    .action_engine()
}

pub fn agent(engine: Option<&str>, title: String) -> TabSpec {
    match engine {
        Some(engine) => agent_tab(engine, title),
        None => TabSpec::agent(title),
    }
}

/// Live agent-spawned sessions newest first, then PTY agents; with none, the multiplexer's action
/// engine, except in a workstream an agent created, whose creator starts its first agent
/// (`blankTabState`).
fn first_tabs(
    running: Running,
    workstream: &str,
    child: bool,
    dismissed: &[String],
) -> Vec<TabSpec> {
    let open = |id: &String| !dismissed.contains(id);
    let mut sessions: Vec<_> = (running.sessions.into_iter())
        .filter(|a| a.workstream.id == workstream && a.session.archived_at.is_none())
        .filter(|a| a.session.origin == SessionOrigin::Agent && open(&a.session.id))
        .map(|a| a.session)
        .collect();
    sessions.sort_by(|a, b| b.started_at.total_cmp(&a.started_at));
    let adopted: Vec<TabSpec> = sessions
        .iter()
        .map(|s| TabSpec {
            adopted: true,
            ..session_tab(s)
        })
        .chain(
            running
                .ptys
                .into_iter()
                .filter(|p| open(&p.terminal_id))
                .map(pty_tab),
        )
        .collect();
    if !adopted.is_empty() || child {
        return adopted;
    }
    let engine = running.settings.multiplexer.action_engine();
    engine
        .map(|e| vec![agent_tab(&e, "Agent".into())])
        .unwrap_or_default()
}

async fn read(
    client: &hyprlayer_client::client::RpcClient,
    workstream: String,
) -> Result<Running, WireError> {
    let (settings, sessions, ptys) = tokio::try_join!(
        client.get_app_settings(),
        client.list_active_sessions(),
        client.list_pty_agents(Some(workstream)),
    )?;
    Ok(Running {
        settings,
        sessions,
        ptys,
    })
}

impl Navigation {
    pub fn new_tab_engine(&self, cx: &App) -> Option<String> {
        let settings = self.app_settings(cx);
        new_tab_engine(settings.as_ref())
    }

    /// Whether `workstream`'s first tabs are decided. Opening a tab starts its agent, so nothing
    /// renders until the reads land.
    pub fn seeded(&mut self, workstream: &str, cx: &mut Context<Self>) -> bool {
        if self.seeds.done.contains(workstream) {
            return true;
        }
        if !untouched(self.state.tabs.get(workstream)) {
            self.seeds.done.insert(workstream.to_string());
            return true;
        }
        if let Some(running) = self.listed(workstream, cx) {
            self.seeds.done.insert(workstream.to_string());
            self.seed(workstream, running, cx);
            return true;
        }
        let Some(client) = self.connection.read(cx).client() else {
            return false;
        };
        if !self.seeds.reading.insert(workstream.to_string()) {
            return false;
        }
        let ws = workstream.to_string();
        let reply = self.io.spawn(async move { read(&client, ws).await });
        let ws = workstream.to_string();
        cx.spawn(async move |this, cx| {
            let running = reply.await.ok().and_then(|r| {
                r.inspect_err(|e| log::warn!("reading {ws}'s running agents failed: {}", e.message))
                    .ok()
            });
            let _ = this.update(cx, |this, cx| {
                this.seeds.reading.remove(&ws);
                this.seeds.done.insert(ws.clone());
                if let Some(running) = running {
                    this.seed(&ws, running, cx);
                }
                if this.seeds.missed.remove(&ws) {
                    this.reconcile_spawned(cx);
                }
                cx.notify();
            });
        })
        .detach();
        false
    }

    fn listed(&mut self, workstream: &str, cx: &mut Context<Self>) -> Option<Running> {
        let settings = self.app_settings(cx)?;
        let sessions = self.sessions.read(cx);
        let sessions = sessions.current(cx).filter(|_| sessions.settled())?.clone();
        let shared = self.services.ptys.clone();
        let ptys = shared.read(cx);
        let read = ptys.value_read();
        let ptys = (ptys.current(cx).filter(|_| ptys.settled())?.iter())
            .filter(|p| p.workstream_id == workstream)
            .cloned()
            .collect();
        // WHY: an unhooked agent publishes no change, so this list can miss one an agent spawned.
        self.seeds.reconcile_ptys_after = Some(read);
        shared.update(cx, |q, cx| q.invalidate(cx));
        Some(Running {
            settings,
            sessions,
            ptys,
        })
    }

    fn seed(&mut self, workstream: &str, running: Running, cx: &mut Context<Self>) {
        if !untouched(self.state.tabs.get(workstream)) {
            return;
        }
        let child = self
            .workstream(workstream, cx)
            .is_some_and(|w| w.item.parent_workstream_id.is_some());
        let live: Vec<&str> = (running.sessions.iter())
            .map(|a| a.session.id.as_str())
            .chain(running.ptys.iter().map(|p| p.terminal_id.as_str()))
            .collect();
        // Only what still runs can be adopted again, so the rest is forgotten.
        let dismissed: Vec<String> = (self.tabs(workstream).dismissed.iter())
            .filter(|id| live.contains(&id.as_str()))
            .cloned()
            .collect();
        let specs = first_tabs(running, workstream, child, &dismissed);
        let tabs = self.tabs(workstream);
        // `blankTabState`: nothing runs in a spawned workstream yet, so no unstarted tab waits.
        if child && specs.is_empty() {
            *tabs = WsTabs::blank();
        }
        tabs.dismissed = dismissed;
        let Some((first, rest)) = specs.split_first() else {
            return self.save();
        };
        let id = tabs.tabs[0].id;
        tabs.tabs[0].spec = first.clone();
        rest.iter().for_each(|spec| {
            tabs.append(spec.clone());
        });
        tabs.focus_tab(id);
        self.save();
    }

    /// `onUiRequested`: an agent's spawn opens its tab here, in the background unless it asks.
    pub fn follow_spawn(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        let RuntimeEvent::UiRequested { request } = event else {
            return;
        };
        match request {
            UiRequest::OpenSessionTab {
                workstream_id,
                session_id,
                focus,
                ..
            } => {
                let listed = (self.sessions.read(cx).last())
                    .and_then(|rows| rows.iter().find(|a| a.session.id == *session_id))
                    .map(|a| spawned_session(session_id, Some(&a.session)));
                match listed {
                    Some(spec) => self.adopt_spawned(workstream_id, spec, *focus, cx),
                    None => self.read_spawned(workstream_id, session_id, *focus, cx),
                }
            }
            UiRequest::OpenTerminalTab {
                workstream_id,
                terminal_id,
                engine_id,
                ..
            } => {
                let spec = attached_tab(terminal_id, engine_id.clone());
                self.adopt_spawned(workstream_id, spec, false, cx)
            }
            _ => {}
        }
    }

    /// `openSpawned`: a session the active list doesn't hold yet is read, so its tab opens titled.
    fn read_spawned(
        &mut self,
        workstream: &str,
        session: &str,
        focus: bool,
        cx: &mut Context<Self>,
    ) {
        let (workstream, session) = (workstream.to_string(), session.to_string());
        let Some(client) = self.connection.read(cx).client() else {
            return self.adopt_spawned(&workstream, spawned_session(&session, None), focus, cx);
        };
        let ws = workstream.clone();
        let reply = self.io.spawn(async move { client.list_sessions(ws).await });
        cx.spawn(async move |this, cx| {
            let rows = reply.await.ok().and_then(|r| {
                r.inspect_err(|e| log::warn!("reading a spawned session failed: {}", e.message))
                    .ok()
            });
            let found = rows.iter().flatten().find(|s| s.id == session);
            let spec = spawned_session(&session, found);
            let _ = this.update(cx, |this, cx| {
                this.adopt_spawned(&workstream, spec, focus, cx)
            });
        })
        .detach();
    }

    fn adopt_spawned(
        &mut self,
        workstream: &str,
        spec: TabSpec,
        focus: bool,
        cx: &mut Context<Self>,
    ) {
        if self.adopt(workstream, spec, focus, cx) {
            self.save();
            cx.notify();
        } else if self.seeds.reading.contains(workstream) {
            self.seeds.missed.insert(workstream.to_string());
        }
    }

    /// Arms spawned-agent reconciliation to run once the shared `sessions` and `ptys` queries
    /// settle on a read strictly newer than what they currently hold (avoiding duplicate RPCs at
    /// boot/reconnect regardless of subscription order).
    pub fn arm_spawned_reconcile(&mut self, cx: &mut Context<Self>) {
        self.seeds.reconcile_sessions_after = Some(self.sessions.read(cx).value_read());
        self.seeds.reconcile_ptys_after = Some(self.services.ptys.read(cx).value_read());
    }

    pub fn reconcile_spawned_sessions(&mut self, cx: &mut Context<Self>) {
        let Some(after) = self.seeds.reconcile_sessions_after else {
            return;
        };
        let query = self.sessions.read(cx);
        if !query.settled() || query.value_read() <= after {
            return;
        }
        let Some(rows) = query.current(cx) else {
            return;
        };
        let specs: Vec<_> = rows
            .iter()
            .filter(|a| a.session.origin == SessionOrigin::Agent && a.session.archived_at.is_none())
            .map(|a| {
                let s = &a.session;
                (s.workstream_id.clone(), spawned_session(&s.id, Some(s)))
            })
            .collect();
        self.seeds.reconcile_sessions_after = None;
        let adopted = specs.into_iter().fold(false, |any, (ws, spec)| {
            self.adopt(&ws, spec, false, cx) || any
        });
        if adopted {
            self.save();
            cx.notify();
        }
    }

    pub fn reconcile_spawned_ptys(&mut self, cx: &mut Context<Self>) {
        let Some(after) = self.seeds.reconcile_ptys_after else {
            return;
        };
        let query = self.services.ptys.read(cx);
        if !query.settled() || query.value_read() <= after {
            return;
        }
        let Some(ptys) = query.current(cx) else {
            return;
        };
        let titles: Vec<_> = ptys
            .iter()
            .filter_map(|p| {
                Some((
                    p.workstream_id.clone(),
                    p.terminal_id.clone(),
                    p.title.clone()?,
                ))
            })
            .collect();
        let spawned: Vec<_> = ptys
            .iter()
            .filter(|p| p.spawned_by.is_some())
            .map(|p| (p.workstream_id.clone(), pty_tab(p.clone())))
            .collect();
        self.seeds.reconcile_ptys_after = None;
        let adopted = spawned.into_iter().fold(false, |any, (ws, spec)| {
            self.adopt(&ws, spec, false, cx) || any
        });
        let titled = titles.into_iter().fold(false, |any, (ws, t, title)| {
            self.adopt_pty_title(&ws, &t, &title) || any
        });
        if adopted || titled {
            self.save();
            cx.notify();
        }
    }

    /// `reconcileAgentTabs` and `reconcilePtyAgents`: fallback after a missed spawn mid-seed.
    pub fn reconcile_spawned(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        let reply = self.io.spawn(async move { spawned(&client).await });
        cx.spawn(async move |this, cx| {
            let Some((sessions, ptys)) = reply.await.ok().and_then(|r| {
                r.inspect_err(|e| log::warn!("reading spawned agents failed: {}", e.message))
                    .ok()
            }) else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let sessions = sessions.into_iter().map(|a| {
                    let s = a.session;
                    (s.workstream_id.clone(), spawned_session(&s.id, Some(&s)))
                });
                let titles: Vec<_> = (ptys.iter())
                    .filter_map(|p| {
                        Some((
                            p.workstream_id.clone(),
                            p.terminal_id.clone(),
                            p.title.clone()?,
                        ))
                    })
                    .collect();
                let spawned = (ptys.into_iter())
                    .filter(|p| p.spawned_by.is_some())
                    .map(|p| (p.workstream_id.clone(), pty_tab(p)));
                let adopted = (sessions.chain(spawned).collect::<Vec<_>>().into_iter())
                    .fold(false, |any, (ws, spec)| {
                        this.adopt(&ws, spec, false, cx) || any
                    });
                let titled = (titles.into_iter()).fold(false, |any, (ws, t, title)| {
                    this.adopt_pty_title(&ws, &t, &title) || any
                });
                if adopted || titled {
                    this.save();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// `adoptPtyTitle` from a PTY agent's report.
    pub fn follow_pty_title(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        let RuntimeEvent::PtyAgentChanged {
            workstream_id,
            terminal_id,
            title: Some(title),
            ..
        } = event
        else {
            return;
        };
        if self.adopt_pty_title(workstream_id, terminal_id, title) {
            self.save();
            cx.notify();
        }
    }

    /// `adoptServerTitles`: an untitled session tab takes its session's title once it lists.
    pub fn adopt_session_titles(&mut self, cx: &mut Context<Self>) {
        let titles: HashMap<String, String> = (self.sessions.read(cx).last().into_iter())
            .flatten()
            .filter_map(|a| Some((a.session.id.clone(), a.session.title.clone()?)))
            .collect();
        let adopted = (self.state.tabs.values_mut())
            .flat_map(|t| t.tabs.iter_mut().map(|t| &mut t.spec))
            .filter(|s| s.untitled && s.kind == SESSION)
            .filter_map(|s| Some((titles.get(s.key.as_deref()?)?, s)))
            .fold(false, |_, (title, spec)| {
                spec.title = title.clone();
                spec.untitled = false;
                true
            });
        if adopted {
            self.save();
        }
    }

    /// `openSessionTab`: focuses `session`'s tab, else opens one titled as its row is, alone in a
    pub fn open_session_tab(&mut self, session: &Session, cx: &mut Context<Self>) {
        let ws = &session.workstream_id;
        if session.lead {
            return self.show_lead(ws, Some(&session.id), cx);
        }
        (self.state.tabs.entry(ws.clone())).or_insert_with(WsTabs::blank);
        self.open_chat(ws, session_tab(session), cx);
    }

    pub fn open_session(&mut self, session: &Session, project: &str, cx: &mut Context<Self>) {
        if !self.is_lead_workstream(&session.workstream_id, cx) {
            self.go(Route::workstream(project, &session.workstream_id), cx);
        }
        self.open_session_tab(session, cx);
    }

    pub fn open_listed_session(
        &mut self,
        session: &Session,
        project: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.is_lead_workstream(&session.workstream_id, cx) {
            self.tabs(&session.workstream_id);
        }
        self.open_session(session, project, cx);
    }

    pub fn open_agent(&mut self, workstream: &str, session: Option<&str>, cx: &mut Context<Self>) {
        let Some(session) = session else {
            return self.open_workstream(workstream, cx);
        };
        let row = (self.sessions.read(cx).last().into_iter().flatten())
            .find(|a| a.session.id == session)
            .map(|a| (a.session.clone(), a.workstream.project_path.clone()));
        if let Some((row, project)) = row {
            return self.open_listed_session(&row, &project, cx);
        }
        if !self.is_lead_workstream(workstream, cx) {
            self.open_workstream(workstream, cx);
        }
        self.select_agent_tab(workstream, session, stage_label(Stage::General), cx);
    }

    /// `adoptPtyTitle`: into the agent tab bound to `terminal`, unless an action's.
    fn adopt_pty_title(&mut self, workstream: &str, terminal: &str, title: &str) -> bool {
        let Some(tabs) = self.state.tabs.get_mut(workstream) else {
            return false;
        };
        (tabs.tabs.iter_mut().map(|t| &mut t.spec))
            .filter(|s| takes_pty_title(s, terminal, title))
            .fold(false, |_, spec| {
                spec.title = title.to_string();
                spec.title_locked = true;
                true
            })
    }

    /// Once per desktop, as `agentTabSeen` is: a tab here, archived or closed here holds it. A
    /// workstream not yet seeded adopts it with its first tabs instead.
    fn adopt(&mut self, workstream: &str, spec: TabSpec, focus: bool, cx: &App) -> bool {
        let Some(id) = running(&spec).map(str::to_string) else {
            return false;
        };
        if self.is_lead_chat(workstream, &spec, cx) {
            return false;
        }
        let seeded = self.seeds.done.contains(workstream);
        let Some(tabs) =
            (self.state.tabs.get_mut(workstream)).filter(|t| seeded || !untouched(Some(t)))
        else {
            return false;
        };
        let held = |s: &TabSpec| running(s) == Some(id.as_str());
        let seen = tabs.tabs.iter().any(|t| held(&t.spec))
            || tabs.archived.iter().any(|a| held(&a.spec))
            || tabs.dismissed.contains(&id);
        match (seen, focus) {
            (true, false) => false,
            (_, true) => {
                tabs.open(spec);
                true
            }
            (false, false) => {
                tabs.append_background(spec);
                true
            }
        }
    }
}
