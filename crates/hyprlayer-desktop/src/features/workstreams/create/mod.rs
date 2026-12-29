//! `CreateWorkstreamDialog`: a title, then a new branch (its type and base) or an existing one
//! (where it checks out); a folder project takes only the title.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::Focusable as _;
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, FocusHandle, ParentElement as _, Styled as _,
    Subscription, WeakEntity, Window,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::branch_prefix::BranchPrefix;
use hyprlayer_core::gitops::local_name_for_remote;
use hyprlayer_core::runtime::workstreams::WorkstreamBases;
use hyprlayer_core::worktree::slug_stem;
use hyprlayer_models::{ProjectSource, Workstream, WorktreeMode};
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::{ArchivedWorkstreamView, ResolvedBranchPrefixes, WorkstreamView};
use hyprlayer_ui::dialog::{Size, sized, title};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use serde_json::{Value, json};

use crate::connection::Connection;
use crate::error::UiError;
use crate::io::Io;
use crate::navigation::Navigation;
use crate::query::{Query, fetch};
use hyprlayer_ui::button::Click;
use hyprlayer_ui::select::Menus;

mod view;

/// A read as react-query reports it; `Failed` keeps what an earlier read returned.
pub enum Read<T> {
    Loading,
    Ready(T),
    Failed(UiError, Option<T>),
}

impl<T: Clone + Send + 'static> Read<T> {
    fn of(query: &Query<String, T>) -> Self {
        match (query.error(), query.last()) {
            (Some(e), last) => Self::Failed(e.clone(), last.cloned()),
            (None, Some(value)) => Self::Ready(value.clone()),
            (None, None) => Self::Loading,
        }
    }
}

impl<T> Read<T> {
    fn data(&self) -> Option<&T> {
        match self {
            Self::Ready(value) | Self::Failed(_, Some(value)) => Some(value),
            _ => None,
        }
    }

    fn error(&self) -> Option<&UiError> {
        match self {
            Self::Failed(e, _) => Some(e),
            _ => None,
        }
    }

    fn loading(&self) -> bool {
        matches!(self, Self::Loading)
    }

    fn key(&self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Ready(_) => "ready",
            Self::Failed(..) => "failed",
        }
    }
}

/// `selectedBranch`: a new branch named from the title, or one that exists.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Pick {
    New,
    Branch(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Worktree,
    Here,
}

impl Place {
    fn key(self) -> &'static str {
        match self {
            Self::Worktree => "worktree",
            Self::Here => "here",
        }
    }
}

/// `typePrefix`: it follows the title's suggestion until the user picks one (`None` is General).
#[derive(Clone, Debug, PartialEq, Eq)]
enum TypePick {
    Suggested,
    Chosen(Option<String>),
}

/// The `createWorkstream` call a submit makes.
struct Resolved {
    mode: WorktreeMode,
    base: Option<String>,
    branch: Option<String>,
    prefix: Option<String>,
}

/// `filterBranches`: names starting with the query first, then names containing it.
fn filter_branches(all: &[String], query: &str) -> Vec<String> {
    let q = query.trim().to_lowercase();
    let (starts, contains): (Vec<&String>, Vec<&String>) = all
        .iter()
        .filter(|b| b.to_lowercase().contains(&q))
        .partition(|b| b.to_lowercase().starts_with(&q));
    starts.into_iter().chain(contains).cloned().collect()
}

/// `suggestPrefix`: the first title word that is one of a type's keywords.
fn suggest_prefix<'a>(title: &str, types: &'a [BranchPrefix]) -> Option<&'a BranchPrefix> {
    title
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .find_map(|w| {
            types
                .iter()
                .find(|p| p.keywords.iter().any(|k| k.to_lowercase() == w))
        })
}

/// `dirtyCount`: the count in "has 3 uncommitted change(s)".
fn dirty_count(message: &str) -> Option<u32> {
    let words: Vec<&str> = message.split_whitespace().collect();
    words
        .windows(2)
        .find(|w| w[1].starts_with("uncommitted"))
        .and_then(|w| w[0].parse().ok())
}

fn change_count(count: Option<u32>) -> String {
    match count {
        None => "the changes".into(),
        Some(1) => "1 change".into(),
        Some(n) => format!("{n} changes"),
    }
}

fn runs_in_project_dir(w: &Workstream) -> bool {
    matches!(
        w.worktree_mode,
        WorktreeMode::Inplace | WorktreeMode::Folder
    )
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

/// Everything a render or a submit reads, as values; each rule below is a pure fn over it.
struct Form {
    folder: bool,
    title: String,
    query: String,
    pick: Pick,
    base: Option<String>,
    kind: TypePick,
    place: Place,
    bases: Read<WorkstreamBases>,
    prefixes: Read<ResolvedBranchPrefixes>,
    active: Vec<Workstream>,
}

impl Form {
    fn data(&self) -> Option<&WorkstreamBases> {
        self.bases.data()
    }

    fn current(&self) -> &str {
        self.data()
            .and_then(|b| b.current_branch.as_deref())
            .unwrap_or_default()
    }

    fn default_base(&self) -> &str {
        self.data().map_or("", |b| b.default_base.as_str())
    }

    fn branches(&self) -> &[String] {
        self.data().map_or(&[], |b| &b.branches)
    }

    fn pickable(&self) -> Vec<String> {
        self.data()
            .map(|b| [b.local_branches.clone(), b.remote_branches.clone()].concat())
            .unwrap_or_default()
    }

    fn remote(&self, branch: &str) -> bool {
        self.data()
            .is_some_and(|b| b.remote_branches.iter().any(|r| r == branch))
    }

    fn worktree_for(&self, branch: &str) -> Option<&str> {
        self.data()?
            .worktrees
            .iter()
            .find(|w| w.branch == branch)
            .map(|w| w.path.as_str())
    }

    fn owner_of(&self, branch: &str, path: Option<&str>) -> Option<&Workstream> {
        let path = path?;
        self.active
            .iter()
            .find(|w| w.worktree_path == path || (w.branch == branch && !runs_in_project_dir(w)))
    }

    fn picked(&self) -> Option<&str> {
        match &self.pick {
            Pick::New => None,
            Pick::Branch(b) => Some(b),
        }
    }

    fn is_new(&self) -> bool {
        self.pick == Pick::New
    }

    fn remote_selected(&self) -> bool {
        self.picked().is_some_and(|b| self.remote(b))
    }

    fn current_selected(&self) -> bool {
        !self.current().is_empty() && self.picked() == Some(self.current())
    }

    fn worktree_path(&self) -> Option<&str> {
        self.picked().and_then(|b| self.worktree_for(b))
    }

    fn owner(&self) -> Option<&Workstream> {
        self.picked()
            .and_then(|b| self.owner_of(b, self.worktree_path()))
    }

    fn inplace(&self) -> bool {
        !self.is_new() && self.place == Place::Here
    }

    fn rows(&self) -> Vec<String> {
        filter_branches(&self.pickable(), &self.query)
    }

    fn detail(&self, branch: &str) -> Option<&'static str> {
        match (self.remote(branch), self.worktree_for(branch)) {
            (true, _) => Some("remote"),
            _ if branch == self.current() => Some("active"),
            (false, Some(path)) => Some(match self.owner_of(branch, Some(path)) {
                Some(_) => "workstream",
                None => "worktree",
            }),
            (false, None) => None,
        }
    }

    /// One per prefix, blank ones dropped.
    fn types(&self) -> Vec<BranchPrefix> {
        let mut seen = HashSet::new();
        self.prefixes
            .data()
            .map(|p| {
                p.prefixes
                    .iter()
                    .filter(|p| {
                        let prefix = p.prefix.trim();
                        !prefix.is_empty() && seen.insert(prefix.to_string())
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    fn default_prefix(&self) -> &str {
        self.prefixes
            .data()
            .map_or("", |p| p.default_prefix.as_str())
    }

    fn type_prefix(&self) -> Option<String> {
        match &self.kind {
            TypePick::Chosen(prefix) => prefix.clone(),
            TypePick::Suggested => {
                suggest_prefix(&self.title, &self.types()).map(|p| p.prefix.clone())
            }
        }
    }

    /// The preview's branch, its random suffix written as `xxxx`.
    fn preview(&self) -> (String, &'static str) {
        let prefix = self
            .type_prefix()
            .unwrap_or_else(|| self.default_prefix().to_string());
        (format!("{prefix}{}-", slug_stem(&self.title)), "xxxx")
    }

    /// `base`: the user's pick, else the default, else the first branch.
    fn base_value(&self) -> String {
        self.base
            .clone()
            .or_else(|| non_empty(self.default_base()))
            .or_else(|| self.branches().first().cloned())
            .unwrap_or_default()
    }

    fn base_options(&self) -> Vec<String> {
        let default = self.default_base();
        match default.is_empty() || self.branches().iter().any(|b| b == default) {
            true => self.branches().to_vec(),
            false => [vec![default.to_string()], self.branches().to_vec()].concat(),
        }
    }

    fn resolved(&self) -> Resolved {
        let bare = |mode, branch: Option<&str>| Resolved {
            mode,
            base: None,
            branch: branch.map(str::to_string),
            prefix: None,
        };
        match self.picked() {
            _ if self.folder => bare(WorktreeMode::Folder, None),
            None => Resolved {
                mode: WorktreeMode::Isolated,
                base: non_empty(&self.base_value()),
                branch: None,
                prefix: self.type_prefix(),
            },
            Some(b) if self.worktree_path().is_some() => bare(WorktreeMode::Attached, Some(b)),
            Some(b) if self.place == Place::Here => bare(WorktreeMode::Inplace, Some(b)),
            Some(b) => bare(WorktreeMode::Existing, Some(b)),
        }
    }

    fn hint(&self) -> String {
        let picked = self.picked().unwrap_or_default();
        match () {
            _ if self.folder => {
                "Runs in the project folder. No branch, no worktree. Add as many as you like.".into()
            }
            _ if self.is_new() => {
                "Creates a new branch named from your title, in a dedicated worktree.".into()
            }
            _ if self.owner().is_some() => {
                "This branch already has a workstream. Nothing new is created.".into()
            }
            _ if self.worktree_path().is_some() => "Opens this worktree as it is. Nothing is created or switched, and archiving the workstream leaves the folder in place.".into(),
            _ if self.remote_selected() => {
                let local = local_name_for_remote(picked).unwrap_or(picked);
                match self.inplace() {
                    true => format!("Creates local branch {local} tracking {picked} and switches your checkout to it. No worktree is created."),
                    false => format!("Creates local branch {local} tracking {picked}, in a dedicated worktree."),
                }
            }
            _ if self.inplace() && self.current_selected() => format!(
                "Attaches a workstream to {picked} in your current checkout. No worktree is created."
            ),
            _ if self.inplace() => {
                format!("Switches your checkout to {picked}. No worktree is created.")
            }
            _ => format!("Checks {picked} out into a dedicated worktree."),
        }
    }

    fn busy_label(&self) -> &'static str {
        match () {
            _ if self.folder => "Creating…",
            _ if self.worktree_path().is_some() => "Opening worktree…",
            _ if self.inplace() => "Switching branch…",
            _ => "Provisioning worktree…",
        }
    }
}

/// The dialog's reads for one project, kept on `Navigation` across opens as react-query keys them.
#[derive(Clone)]
pub struct Reads {
    bases: Entity<Query<String, WorkstreamBases>>,
    prefixes: Entity<Query<String, ResolvedBranchPrefixes>>,
}

impl Reads {
    fn new(project: &str, connection: &Entity<Connection>, io: &Io, cx: &mut App) -> Self {
        let bases = fetch(|c: Arc<RpcClient>, path: String| async move {
            c.list_workstream_bases(path).await
        });
        let prefixes =
            fetch(
                |c: Arc<RpcClient>, path: String| async move { c.get_branch_prefixes(path).await },
            );
        let (key, connection, io) = (project.to_string(), connection.clone(), io.clone());
        Self {
            bases: cx
                .new(|cx| Query::new(key.clone(), &[], bases, connection.clone(), io.clone(), cx)),
            prefixes: cx.new(|cx| Query::new(key, &[], prefixes, connection, io, cx)),
        }
    }

    /// Both hooks' `staleTime` is zero: every open reads again, showing the last value meanwhile.
    fn refresh(&self, cx: &mut App) {
        self.bases.update(cx, |q, cx| q.refresh(Duration::ZERO, cx));
        self.prefixes
            .update(cx, |q, cx| q.refresh(Duration::ZERO, cx));
    }
}

#[derive(Default)]
struct Op {
    busy: bool,
    error: Option<UiError>,
}

fn on(
    this: &WeakEntity<CreateWorkstream>,
    f: impl Fn(&mut CreateWorkstream, &mut Window, &mut Context<CreateWorkstream>) + 'static,
) -> Click {
    let this = this.clone();
    hyprlayer_ui::button::click(move |window, cx| {
        let _ = this.update(cx, |t, cx| f(t, window, cx));
    })
}

pub struct CreateWorkstream {
    nav: WeakEntity<Navigation>,
    connection: Entity<Connection>,
    io: Io,
    project: String,
    folder: bool,
    reads: Option<Reads>,
    workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
    archived: Entity<Query<(), Vec<ArchivedWorkstreamView>>>,
    title: Entity<InputState>,
    query: Entity<InputState>,
    menus: Entity<Menus>,
    pick: Pick,
    base: Option<String>,
    kind: TypePick,
    place: Place,
    fetching: bool,
    create: Op,
    discard: Op,
    restore: Op,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl CreateWorkstream {
    fn new(
        nav: &Navigation,
        weak: WeakEntity<Navigation>,
        project: String,
        folder: bool,
        reads: Option<Reads>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title =
            cx.new(|cx| InputState::new(window, cx).placeholder("What are you working on?"));
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search branches…"));
        let mut subs: Vec<Subscription> = [&title, &query]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(
                    input,
                    window,
                    |this, _, e: &InputEvent, window, cx| match e {
                        InputEvent::PressEnter { .. } => this.submit(window, cx),
                        InputEvent::Change => cx.notify(),
                        _ => {}
                    },
                )
            })
            .collect();
        subs.extend([
            cx.observe(&nav.workstreams, |_, _, cx| cx.notify()),
            cx.observe(&nav.archived, |_, _, cx| cx.notify()),
        ]);
        if let Some(r) = &reads {
            subs.extend([
                cx.observe(&r.bases, |this, _, cx| this.follow_current(cx)),
                cx.observe(&r.prefixes, |_, _, cx| cx.notify()),
            ]);
        }
        Self {
            nav: weak,
            connection: nav.connection.clone(),
            io: nav.io.clone(),
            project,
            folder,
            reads,
            workstreams: nav.workstreams.clone(),
            archived: nav.archived.clone(),
            title,
            query,
            menus: cx.new(|_| Menus::default()),
            pick: Pick::New,
            base: None,
            kind: TypePick::Suggested,
            place: Place::Worktree,
            fetching: false,
            create: Op::default(),
            discard: Op::default(),
            restore: Op::default(),
            focus: cx.focus_handle(),
            _subs: subs,
        }
    }

    fn call<T, Fut>(
        &self,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(&mut Self, Result<T, UiError>, &mut Window, &mut Context<Self>) + 'static,
        window: &Window,
        cx: &mut Context<Self>,
    ) where
        T: Send + 'static,
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        let landed = self.connection.read(cx).client().map(|c| {
            self.io
                .spawn(async move { call(c).await.map_err(UiError::from) })
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = match landed {
                Some(landed) => landed.await.unwrap_or_else(|_| Err(UiError::cancelled())),
                None => Err(UiError::disconnected()),
            };
            let _ = this.update_in(cx, |this, window, cx| done(this, result, window, cx));
        })
        .detach();
    }

    fn form(&self, cx: &App) -> Form {
        let reads = self.reads.as_ref();
        Form {
            folder: self.folder,
            title: self.title.read(cx).value().to_string(),
            query: self.query.read(cx).value().to_string(),
            pick: self.pick.clone(),
            base: self.base.clone(),
            kind: self.kind.clone(),
            place: self.place,
            bases: reads.map_or(Read::Loading, |r| Read::of(r.bases.read(cx))),
            prefixes: reads.map_or(Read::Loading, |r| Read::of(r.prefixes.read(cx))),
            active: self
                .workstreams
                .read(cx)
                .last()
                .map(|all| {
                    all.iter()
                        .filter(|w| w.item.project_path == self.project && !w.item.lead)
                        .map(|w| w.item.clone())
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// `checkout_dirty`'s change count, when that is why the create failed.
    fn dirty(&self) -> Option<Option<u32>> {
        self.create
            .error
            .as_ref()
            .filter(|e| e.code == "checkout_dirty")
            .map(|e| dirty_count(&e.message))
    }

    fn recovering(&self) -> bool {
        self.discard.busy || self.restore.busy
    }

    fn can_submit(&self, form: &Form) -> bool {
        !form.title.trim().is_empty()
            && !self.recovering()
            && !(form.is_new() && !form.folder && form.prefixes.loading())
    }

    /// The in-place workstream archived on the current branch, which a dirty checkout can restore.
    fn left_behind(&self, form: &Form, cx: &App) -> Option<ArchivedWorkstreamView> {
        let current = form.current();
        self.dirty().filter(|_| !current.is_empty())?;
        self.archived
            .read(cx)
            .last()?
            .iter()
            .find(|v| {
                v.item.project_path == self.project
                    && v.item.worktree_mode == WorktreeMode::Inplace
                    && !v.item.lead
                    && v.item.branch == current
            })
            .cloned()
    }

    /// The current branch's `My checkout`, which a new worktree cannot hold.
    fn follow_current(&mut self, cx: &mut Context<Self>) {
        if self.place == Place::Worktree && self.form(cx).current_selected() {
            self.place = Place::Here;
        }
        cx.notify();
    }

    fn fetch_remote(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.fetching = true;
        let project = self.project.clone();
        self.call(
            move |c| async move { c.fetch_project_remote(project).await },
            |this, result, _, cx| {
                this.fetching = false;
                if let (Ok(()), Some(r)) = (result, &this.reads) {
                    r.bases.update(cx, |q, cx| q.invalidate(cx));
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn pick_branch(&mut self, pick: Pick, cx: &mut Context<Self>) {
        self.pick = pick;
        self.follow_current(cx);
    }

    fn dismiss(&self, window: &mut Window, cx: &mut Context<Self>) {
        clear_create_form(&self.nav, cx.entity_id(), cx);
        window.close_dialog(cx);
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.create.busy {
            self.dismiss(window, cx);
        }
    }

    /// `onCreated`, then the dialog closes.
    fn opened(
        &mut self,
        view: WorkstreamView,
        created: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss(window, cx);
        let _ = self
            .nav
            .update(cx, |n, cx| n.open_created(&view, created, cx));
    }

    fn go_to_owner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = self.form(cx);
        let Some(id) = form.owner().map(|w| w.id.clone()) else {
            return;
        };
        self.dismiss(window, cx);
        let _ = self.nav.update(cx, |n, cx| n.open_workstream(&id, cx));
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = self.form(cx);
        if form.owner().is_some() {
            return self.go_to_owner(window, cx);
        }
        let title = form.title.trim().to_string();
        if title.is_empty() || self.create.busy || !self.can_submit(&form) {
            return;
        }
        let Resolved {
            mode,
            base,
            branch,
            prefix,
        } = form.resolved();
        self.create = Op {
            busy: true,
            error: None,
        };
        cx.notify();
        let project = self.project.clone();
        self.call(
            move |c| async move {
                c.create_workstream(project, title, base, mode, branch, prefix)
                    .await
            },
            |this, result, window, cx| {
                this.create.busy = false;
                match result {
                    Ok(view) => this.opened(view, true, window, cx),
                    Err(e) => this.create.error = Some(e),
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.discard = Op {
            busy: true,
            error: None,
        };
        cx.notify();
        let project = self.project.clone();
        self.call(
            move |c| async move { c.discard_project_changes(project).await },
            |this, result, window, cx| {
                this.discard.busy = false;
                match result {
                    Ok(_) => this.submit(window, cx),
                    Err(e) => this.discard.error = Some(e),
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn unarchive(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.restore = Op {
            busy: true,
            error: None,
        };
        cx.notify();
        self.call(
            move |c| async move { c.restore_workstream(id, None).await },
            |this, result, window, cx| {
                this.restore.busy = false;
                match result {
                    Ok(view) => this.opened(view, false, window, cx),
                    Err(e) => this.restore.error = Some(e),
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    pub fn dump(&self, cx: &App) -> Value {
        let form = self.form(cx);
        let owner = form.owner();
        let (id, label, enabled) = self.primary(&form);
        let git = !form.folder;
        json!({
            "project": self.project,
            "folder": form.folder,
            "title": form.title,
            "query": form.query,
            "pick": form.picked(),
            "rows": git.then(|| form.rows().iter().map(|b| json!({ "name": b, "detail": form.detail(b) })).collect::<Vec<_>>()),
            "empty": (git && form.rows().is_empty() && !form.query.trim().is_empty() && !form.bases.loading())
                .then(|| format!("No branches match “{}”.", form.query)),
            "bases": git.then(|| form.bases.key()),
            "basesError": form.bases.error().map(|e| &e.message),
            "prefixes": git.then(|| form.prefixes.key()),
            "fetching": self.fetching,
            "base": (git && form.is_new()).then(|| form.base_value()),
            "prefix": form.type_prefix(),
            "preview": (git && form.is_new()).then(|| { let (head, tail) = form.preview(); format!("{head}{tail}") }),
            "place": form.place.key(),
            "mode": serde_json::to_value(form.resolved().mode).unwrap_or(Value::Null),
            "hint": form.hint(),
            "owner": owner.map(|w| &w.id),
            "worktree": form.worktree_path(),
            "card": self.card(&form).map(|(title, detail)| json!({ "title": title, "detail": detail })),
            "primary": { "id": id, "label": label, "enabled": enabled },
            "pending": self.create.busy,
            "error": self.create.error.as_ref().filter(|_| self.dirty().is_none()).map(|e| json!({ "code": e.code, "message": e.message })),
            "dirty": self.dirty().map(|count| count.map_or(Value::Null, |n| json!(n))),
            "discard": self.dirty().map(|count| format!("Discard {}", change_count(count))),
            "menu": self.menus.read(cx).dump(cx),
        })
    }

    /// The footer's right-hand button: (id, label, enabled).
    fn primary(&self, form: &Form) -> (&'static str, &'static str, bool) {
        match (form.owner(), self.create.busy) {
            (Some(_), _) => ("create-go", "Go to workstream", true),
            (None, true) => ("create-submit", form.busy_label(), false),
            (None, false) => ("create-submit", "Create", self.can_submit(form)),
        }
    }

    /// `WorktreeCard`'s title and detail, where the picked branch already has a worktree.
    fn card(&self, form: &Form) -> Option<(String, String)> {
        let path = form.worktree_path()?;
        Some(match form.owner() {
            Some(owner) => ("Already a workstream here".into(), owner.title.clone()),
            None => ("Existing worktree".into(), path.to_string()),
        })
    }
}

impl Navigation {
    fn create_reads(&mut self, project: &str, cx: &mut App) -> Reads {
        let (connection, io) = (&self.connection, &self.io);
        self.create_reads
            .entry(project.to_string())
            .or_insert_with(|| Reads::new(project, connection, io, cx))
            .clone()
    }

    /// `ws.new`: `CreateWorkstreamDialog` for the shown project.
    pub fn new_workstream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_practice(cx) {
            return;
        }
        let Some(project) = self.route.project_path().map(str::to_string) else {
            return;
        };
        if self
            .create_form
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some()
        {
            return;
        }
        let folder = self
            .project(&project, cx)
            .is_some_and(|p| matches!(p.source, ProjectSource::Folder));
        let reads = (!folder).then(|| self.create_reads(&project, cx));
        if let Some(r) = &reads {
            r.refresh(cx);
        }
        let weak = cx.weak_entity();
        let form = cx.new(|cx| {
            CreateWorkstream::new(self, weak.clone(), project, folder, reads, window, cx)
        });
        if !folder {
            form.update(cx, |f, cx| f.fetch_remote(window, cx));
        }
        let form_id = form.entity_id();
        self.create_form = Some(form.downgrade());
        let first = Rc::new(Cell::new(true));
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            if first.replace(false) {
                let input = form.read(cx).title.clone();
                input.read(cx).focus_handle(cx).focus(window, cx);
            }
            let busy = form.read(cx).create.busy;
            let close_nav = weak.clone();
            // `Dialog`'s header is `py-3` over a `p-4` body.
            sized(dialog, Size::Md, window)
                .centered()
                .close_button(false)
                .bg(tokens(cx).panel)
                .rounded(zpx(5.0))
                .keyboard(!busy)
                .overlay_closable(!busy)
                .on_close(move |_, _, cx| clear_create_form(&close_nav, form_id, cx))
                .pt(zpx(12.0))
                .title(tracked(
                    "create-heading",
                    title("New workstream").relative(),
                ))
                .child(form.clone())
        });
    }

    /// `onCreated`: a new workstream gets its first tabs; either way it opens.
    pub fn open_created(&mut self, view: &WorkstreamView, created: bool, cx: &mut Context<Self>) {
        let id = view.item.id.clone();
        if created {
            self.state
                .tabs
                .insert(id.clone(), crate::tabs::tree::WsTabs::default());
            self.save();
        }
        self.workstreams.update(cx, |q, cx| q.invalidate(cx));
        self.go(
            crate::navigation::Route::workstream(&view.item.project_path, &id),
            cx,
        );
    }
}

fn clear_create_form(nav: &WeakEntity<Navigation>, id: EntityId, cx: &mut App) {
    let _ = nav.update(cx, |n, _| {
        if n.create_form.as_ref().is_some_and(|w| w.entity_id() == id) {
            n.create_form = None;
        }
    });
}
