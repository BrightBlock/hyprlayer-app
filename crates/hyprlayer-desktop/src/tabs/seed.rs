//! A workstream's first tabs: `initialTabState`. Tab state is the client's own, so a workstream
//! this client has not used yet also adopts the sessions and PTY agents already running in it.

use std::collections::HashSet;

use gpui::{App, Context};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::settings::{AppSettings, MultiplexerSettings};
use hyprlayer_models::PtyAgent;
use hyprlayer_proto::WireError;

use crate::features::terminal::{agent_tab, attached_tab, TERMINAL};
use crate::navigation::Navigation;
use crate::tabs::tree::{TabSpec, WsTabs, SESSION};

#[derive(Default)]
pub struct Seeds {
    done: HashSet<String>,
    reading: HashSet<String>,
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

/// Live sessions newest first, then PTY agents; with none, the multiplexer's action engine, except
/// in a workstream an agent created, whose creator starts its first agent (`blankTabState`).
fn first_tabs(
    running: Running,
    workstream: &str,
    child: bool,
    dismissed: &[String],
) -> Vec<TabSpec> {
    let open = |id: &String| !dismissed.contains(id);
    let mut sessions: Vec<_> = (running.sessions.into_iter())
        .filter(|a| a.workstream.id == workstream && a.session.archived_at.is_none())
        .filter(|a| open(&a.session.id))
        .map(|a| a.session)
        .collect();
    sessions.sort_by(|a, b| b.started_at.total_cmp(&a.started_at));
    let adopted: Vec<TabSpec> = sessions
        .into_iter()
        .map(|s| TabSpec {
            kind: SESSION.into(),
            key: Some(s.id),
            title: s.title.unwrap_or_else(|| "Agent".into()),
            adopted: true,
            origin: Some(s.origin),
            ..Default::default()
        })
        .chain(
            running
                .ptys
                .into_iter()
                .filter(|p| open(&p.terminal_id))
                .map(|p| {
                    let title = p.title.unwrap_or(p.engine_id);
                    attached_tab(&p.terminal_id, title)
                }),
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
    Ok(Running {
        settings: client.get_app_settings().await?,
        sessions: client.list_active_sessions().await?,
        ptys: client.list_pty_agents(Some(workstream)).await?,
    })
}

impl Navigation {
    pub fn new_tab_engine(&self, cx: &App) -> Option<String> {
        new_tab_engine(self.settings.read(cx).last())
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
                cx.notify();
            });
        })
        .detach();
        false
    }

    fn seed(&mut self, workstream: &str, running: Running, cx: &mut Context<Self>) {
        self.settings.update(cx, |q, cx| q.invalidate(cx));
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
}
