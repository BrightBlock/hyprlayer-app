use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, AppContext as _, Context, Entity};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::Harness;
use hyprlayer_core::antigravity::{AntigravityModel, AntigravityProbe};
use hyprlayer_core::claude::{ClaudeModel, ClaudeProbe};
use hyprlayer_core::codex::{CodexModel, CodexProbe};
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::process::binaries::{BinaryState, BinaryStatus};
use hyprlayer_core::settings::{LeadModelSettings, ProviderSettings};
use hyprlayer_proto::Features;

use super::{ModelOption, ProbeSnapshot, ProviderCatalog, Tier, build_catalog, build_catalogs};
use crate::connection::Connection;
use crate::events::Topic;
use crate::io::Io;
use crate::query::{Fetch, Query, fetch, sign_in_stale};
use crate::services::Services;

fn observed<T: 'static, V: Send + 'static>(
    topics: &'static [Topic],
    read: Fetch<(), V>,
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), V>> {
    let (connection, io) = (connection.clone(), io.clone());
    let query = cx.new(|cx| Query::new((), topics, read, connection, io, cx));
    cx.observe(&query, |_, _, cx| cx.notify()).detach();
    query
}

pub(super) fn claude_probe<T: 'static>(
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), ClaudeProbe>> {
    if let Some(services) = cx.try_global::<Services>().cloned() {
        let probe = services.claude_probe(cx);
        cx.observe(&probe, |_, _, cx| cx.notify()).detach();
        return probe;
    }
    let read = fetch(|c: Arc<RpcClient>, ()| async move { c.claude_probe().await });
    let probe = observed(&[Topic::Binaries], read, connection, io, cx);
    probe.update(cx, |q, cx| {
        q.reread_on_focus(|p: &ClaudeProbe| sign_in_stale(!p.models.is_empty()), cx)
    });
    probe
}

pub(super) fn codex_probe<T: 'static>(
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), CodexProbe>> {
    if let Some(services) = cx.try_global::<Services>().cloned() {
        let probe = services.codex_probe(cx);
        cx.observe(&probe, |_, _, cx| cx.notify()).detach();
        return probe;
    }
    let read = fetch(|c: Arc<RpcClient>, ()| async move { c.codex_probe().await });
    let probe = observed(&[], read, connection, io, cx);
    probe.update(cx, |q, cx| q.reread_on_focus(super::codex::codex_stale, cx));
    probe
}

pub(super) fn antigravity_probe<T: 'static>(
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), AntigravityProbe>> {
    if let Some(services) = cx.try_global::<Services>().cloned() {
        // server-compat: gated on antigravity_harness
        let probe = services.antigravity_probe(cx);
        cx.observe(&probe, |_, _, cx| cx.notify()).detach();
        return probe;
    }
    let read = fetch(|c: Arc<RpcClient>, ()| async move {
        if !c.server_features().antigravity_harness {
            return Ok(AntigravityProbe::default());
        }
        // server-compat: gated on antigravity_harness
        c.antigravity_probe().await
    });
    let probe = observed(&[], read, connection, io, cx);
    probe.update(cx, |q, cx| {
        q.reread_on_focus(super::antigravity::antigravity_stale, cx)
    });
    probe
}

pub(super) fn opencode_catalog<T: 'static>(
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), OpencodeCatalog>> {
    if let Some(services) = cx.try_global::<Services>().cloned() {
        let catalog = services.opencode_catalog(cx);
        cx.observe(&catalog, |_, _, cx| cx.notify()).detach();
        return catalog;
    }
    let read = fetch(|c: Arc<RpcClient>, ()| async move { c.opencode_catalog(false).await });
    observed(&[], read, connection, io, cx)
}

struct CachedQuery<V, P> {
    query: Entity<Query<(), V>>,
    cached: Rc<RefCell<Option<Arc<P>>>>,
}

impl<V: Send + 'static, P: 'static> CachedQuery<V, P> {
    fn observe<T: 'static>(query: Entity<Query<(), V>>, cx: &mut Context<T>) -> Self {
        let cached = Rc::new(RefCell::new(None));
        let slot = Rc::clone(&cached);
        cx.observe(&query, move |_, _, cx| {
            *slot.borrow_mut() = None;
            cx.notify();
        })
        .detach();
        Self { query, cached }
    }

    fn loaded(&self, cx: &App) -> bool {
        self.query.read(cx).last().is_some()
    }

    fn answered(&self, cx: &App) -> bool {
        let r = self.query.read(cx);
        r.last().is_some() || r.error().is_some()
    }

    fn get(&self, cx: &App, parse: impl FnOnce(&V) -> P) -> Option<Arc<P>> {
        if let Some(arc) = self.cached.borrow().as_ref() {
            return Some(Arc::clone(arc));
        }
        let value = self.query.read(cx).last()?;
        let arc = Arc::new(parse(value));
        *self.cached.borrow_mut() = Some(Arc::clone(&arc));
        Some(arc)
    }
}

enum ProbeSlot {
    Claude(CachedQuery<ClaudeProbe, Vec<ModelOption>>),
    Codex(CachedQuery<CodexProbe, Vec<CodexModel>>),
    Antigravity(CachedQuery<AntigravityProbe, Vec<AntigravityModel>>),
    Opencode(CachedQuery<OpencodeCatalog, super::opencode::Index>),
}

impl ProbeSlot {
    fn loaded(&self, cx: &App) -> bool {
        match self {
            Self::Claude(q) => q.loaded(cx),
            Self::Codex(q) => q.loaded(cx),
            Self::Antigravity(q) => q.loaded(cx),
            Self::Opencode(q) => q.loaded(cx),
        }
    }

    fn answered(&self, cx: &App) -> bool {
        match self {
            Self::Claude(q) => q.answered(cx),
            Self::Codex(q) => q.answered(cx),
            Self::Antigravity(q) => q.answered(cx),
            Self::Opencode(q) => q.answered(cx),
        }
    }
}

fn binary_ok(harness: Harness, binaries: &[BinaryStatus]) -> bool {
    let kind = hyprlayer_core::agent::binary_kind(harness);
    binaries
        .iter()
        .any(|b| b.kind == kind && matches!(b.state, BinaryState::Ok))
}

fn open_probe<T: 'static>(
    harness: Harness,
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> ProbeSlot {
    match harness {
        Harness::Claude => {
            ProbeSlot::Claude(CachedQuery::observe(claude_probe(connection, io, cx), cx))
        }
        Harness::Codex => {
            ProbeSlot::Codex(CachedQuery::observe(codex_probe(connection, io, cx), cx))
        }
        Harness::Antigravity => ProbeSlot::Antigravity(CachedQuery::observe(
            antigravity_probe(connection, io, cx),
            cx,
        )),
        Harness::Opencode => ProbeSlot::Opencode(CachedQuery::observe(
            opencode_catalog(connection, io, cx),
            cx,
        )),
    }
}

#[derive(Default)]
pub struct CatalogProbes {
    slots: BTreeMap<Harness, ProbeSlot>,
}

impl CatalogProbes {
    pub fn for_lead<T: 'static>(
        connection: &Entity<Connection>,
        io: &Io,
        cx: &mut Context<T>,
    ) -> Self {
        Self {
            slots: BTreeMap::from([(
                Harness::Claude,
                open_probe(Harness::Claude, connection, io, cx),
            )]),
        }
    }

    pub fn for_agents<T: 'static>(services: &Services, cx: &mut Context<T>) -> Self {
        let claude = services.claude_probe(cx);
        let codex = services.codex_probe(cx);
        // server-compat: gated on antigravity_harness
        let antigravity = services.antigravity_probe(cx);
        Self {
            slots: BTreeMap::from([
                (
                    Harness::Claude,
                    ProbeSlot::Claude(CachedQuery::observe(claude, cx)),
                ),
                (
                    Harness::Codex,
                    ProbeSlot::Codex(CachedQuery::observe(codex, cx)),
                ),
                (
                    Harness::Antigravity,
                    ProbeSlot::Antigravity(CachedQuery::observe(antigravity, cx)),
                ),
            ]),
        }
    }

    pub fn ensure<T: 'static>(
        &mut self,
        harness: Harness,
        connection: &Entity<Connection>,
        io: &Io,
        cx: &mut Context<T>,
    ) {
        if self.slots.contains_key(&harness) || !harness.supports_lead() {
            return;
        }
        let supported = connection
            .read(cx)
            .server_features()
            .unwrap_or_default()
            .supports_harness(harness.as_str());
        if supported {
            self.slots
                .insert(harness, open_probe(harness, connection, io, cx));
        }
    }

    pub fn ensure_for_chat<T: 'static>(
        &mut self,
        providers: Option<&ProviderSettings>,
        binaries: &[BinaryStatus],
        features: &Features,
        connection: &Entity<Connection>,
        io: &Io,
        cx: &mut Context<T>,
    ) {
        for harness in Harness::ALL {
            if self.slots.contains_key(&harness) {
                continue;
            }
            let want = match harness {
                Harness::Claude => true,
                Harness::Codex | Harness::Antigravity => {
                    features.supports_harness(harness.as_str()) && binary_ok(harness, binaries)
                }
                Harness::Opencode => {
                    providers.is_some_and(|p| !p.opencode.selected_models.is_empty())
                }
            };
            if want {
                self.slots
                    .insert(harness, open_probe(harness, connection, io, cx));
            }
        }
    }

    pub fn ensure_for_pty<T: 'static>(
        &mut self,
        harness: Option<Harness>,
        connection: &Entity<Connection>,
        io: &Io,
        cx: &mut Context<T>,
    ) {
        let Some(harness) = harness else {
            return;
        };
        if !self.slots.contains_key(&harness) && matches!(harness, Harness::Claude | Harness::Codex)
        {
            self.slots
                .insert(harness, open_probe(harness, connection, io, cx));
        }
    }

    pub fn started(&self, harness: Harness) -> bool {
        self.slots.contains_key(&harness)
    }

    pub fn loaded(&self, harness: Harness, cx: &App) -> bool {
        self.slots.get(&harness).is_some_and(|s| s.loaded(cx))
    }

    pub fn claude_probe_models<'a>(&self, cx: &'a App) -> Option<&'a [ClaudeModel]> {
        match self.slots.get(&Harness::Claude) {
            Some(ProbeSlot::Claude(q)) => q.query.read(cx).last().map(|p| p.models.as_slice()),
            _ => None,
        }
    }

    pub fn snapshot(
        &self,
        providers: Option<&ProviderSettings>,
        cx: &App,
    ) -> Arc<BTreeMap<Harness, ProviderCatalog>> {
        let snap = self.probe_snapshot(cx);
        build_catalogs(&snap, providers)
    }

    pub fn catalog(
        &self,
        harness: Harness,
        providers: Option<&ProviderSettings>,
        cx: &App,
    ) -> ProviderCatalog {
        let snap = self.probe_snapshot(cx);
        build_catalog(harness, &snap, providers)
    }

    fn probe_snapshot(&self, cx: &App) -> ProbeSnapshot {
        let claude = match self.slots.get(&Harness::Claude) {
            Some(ProbeSlot::Claude(q)) => {
                q.get(cx, |p| super::claude::claude_models(Some(&p.models)))
            }
            _ => None,
        };
        let claude_answered = self
            .slots
            .get(&Harness::Claude)
            .is_some_and(|s| s.answered(cx));
        let codex = match self.slots.get(&Harness::Codex) {
            Some(ProbeSlot::Codex(q)) => q.get(cx, |p| p.models.clone()),
            _ => None,
        };
        let antigravity = match self.slots.get(&Harness::Antigravity) {
            Some(ProbeSlot::Antigravity(q)) => q.get(cx, |p| p.models.clone()),
            _ => None,
        };
        let opencode = match self.slots.get(&Harness::Opencode) {
            Some(ProbeSlot::Opencode(q)) => {
                q.get(cx, |c| super::opencode::Index::from_providers(&c.providers))
            }
            _ => None,
        };
        ProbeSnapshot {
            claude,
            claude_answered,
            codex,
            antigravity,
            opencode,
        }
    }

    pub fn lead_choices(
        &self,
        harness: Harness,
        configured: &LeadModelSettings,
        providers: &ProviderSettings,
        cx: &App,
    ) -> (Vec<(String, String)>, Vec<Tier>) {
        let saved = providers.saved(harness, hyprlayer_core::settings::OpencodeDefault::OwnOnly);
        self.catalog(harness, Some(providers), cx).lead_choices(
            configured,
            saved.preferred_model(),
            saved.selected,
        )
    }

    pub fn loaded_dump(&self, cx: &App) -> Vec<(String, bool)> {
        std::iter::once(("modelsLoaded".to_string(), self.loaded(Harness::Claude, cx)))
            .chain(
                Harness::lead_harnesses()
                    .filter(|h| hyprlayer_core::agent::lead_support(*h).has_dynamic_models)
                    .map(|h| (format!("{}Loaded", h.as_str()), self.loaded(h, cx))),
            )
            .collect()
    }
}
