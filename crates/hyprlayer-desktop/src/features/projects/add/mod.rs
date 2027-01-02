//! `AddProjectDialog`: clone, open from disk or create a project, then choose its thoughts folder.
//! A create's steps arrive as `ProjectCreateProgress` events, which `topics_for` leaves to this.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use gpui::Focusable as _;
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, FocusHandle, FontWeight, ParentElement as _,
    Styled as _, Subscription, Task, WeakEntity, Window, div,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::config::ThoughtsProfile;
use hyprlayer_core::models::{CreateStep, RuntimeEvent, StepStatus};
use hyprlayer_core::repos::{
    GithubOwner, GithubRepo, GitignoreTemplate, RepoPathStatus, Scaffold, github_repo_name,
    is_reserved_repo_name,
};
use hyprlayer_core::runtime::projects::{
    BootstrapResult, ConfigSummary, CreateProjectRequest, GithubOwnersOutcome, GithubTarget,
    ProjectView,
};
use hyprlayer_core::storage_path::PathStyle;
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::CreatedProject;
use hyprlayer_ui::dialog::{Size, sized};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use regex::Regex;
use serde_json::{Value, json};

use crate::connection::{Connection, Notice};
use crate::error::UiError;
use crate::events::Topic;
use crate::format::basename;
use crate::io::Io;
use crate::navigation::{Navigation, Route};
use crate::query::{Fetch, Query, fetch};
use hyprlayer_ui::button::Click;
use hyprlayer_ui::select::Menus;

mod view;

const DEBOUNCE: Duration = Duration::from_millis(300);
const AUTO_FOLDER: &str = "__auto";
const NEW_FOLDER: &str = "__custom";
const DEFAULT_PROFILE: &str = "__default";
const NEW_PROFILE: &str = "__new";
const LOCAL_STEPS: [CreateStep; 4] = [
    CreateStep::Folder,
    CreateStep::Repository,
    CreateStep::Commit,
    CreateStep::Thoughts,
];
const GITHUB_STEPS: [CreateStep; 2] = [CreateStep::GithubRepo, CreateStep::Push];
const TEMPLATES: [(GitignoreTemplate, &str); 4] = [
    (GitignoreTemplate::Node, "Node"),
    (GitignoreTemplate::Rust, "Rust"),
    (GitignoreTemplate::Python, "Python"),
    (GitignoreTemplate::Go, "Go"),
];

pub use crate::navigation::AddProjectMode as Mode;

impl Mode {
    const ALL: [Self; 3] = [Self::Clone, Self::Disk, Self::Create];

    fn key(self) -> &'static str {
        match self {
            Self::Clone => "clone",
            Self::Disk => "disk",
            Self::Create => "create",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Clone => "Clone from URL",
            Self::Disk => "Open from disk",
            Self::Create => "Create new",
        }
    }
}

/// A create's toggles; its name, location and branch are inputs.
#[derive(Clone, Debug)]
struct Choices {
    readme: bool,
    gitignore: Option<GitignoreTemplate>,
    github: bool,
    owner: Option<String>,
    private: bool,
}

impl Default for Choices {
    fn default() -> Self {
        Self {
            readme: true,
            gitignore: None,
            github: true,
            owner: None,
            private: true,
        }
    }
}

#[derive(Clone, Debug)]
struct CreateSpec {
    name: String,
    location: String,
    branch: String,
    choices: Choices,
}

/// The source step's inputs as values.
#[derive(Clone, Debug)]
enum Source {
    Clone { url: String, location: String },
    Disk { path: String },
    Create(CreateSpec),
}

#[derive(Clone, Debug)]
enum Owners {
    Loading,
    Unreachable,
    Ready(Vec<GithubOwner>),
}

impl Owners {
    fn list(&self) -> &[GithubOwner] {
        match self {
            Self::Ready(owners) => owners,
            _ => &[],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Folder {
    Auto,
    New,
    Existing(String),
}

type Progress = Vec<(CreateStep, StepStatus, Option<String>)>;

/// Progress events name an `op_id`, so a stalled create keeps hearing its own until a retry.
enum Phase {
    Repository,
    Thoughts,
    Creating {
        op_id: String,
        progress: Progress,
    },
    Stalled {
        op_id: String,
        progress: Progress,
        outcome: Box<CreatedProject>,
        retry: Retry,
    },
}

#[derive(Default)]
struct Retry {
    owner: Option<String>,
    publishing: bool,
    error: Option<UiError>,
}

#[derive(Default)]
struct Op {
    busy: bool,
    error: Option<UiError>,
}

/// The disk path's `inspect_repo_path` answer, kept only while that path is shown.
#[derive(Default)]
struct Probe {
    path: String,
    answer: Option<Result<RepoPathStatus, UiError>>,
}

struct Inputs {
    url: Entity<InputState>,
    location: Entity<InputState>,
    path: Entity<InputState>,
    init_branch: Entity<InputState>,
    user: Entity<InputState>,
    name: Entity<InputState>,
    create_location: Entity<InputState>,
    branch: Entity<InputState>,
    profile_name: Entity<InputState>,
    profile_repo: Entity<InputState>,
    new_folder: Entity<InputState>,
    retry_name: Entity<InputState>,
}

impl Inputs {
    fn new(windows_server: bool, window: &mut Window, cx: &mut App) -> Self {
        let mut make = |placeholder: &str, value: &str| {
            let (placeholder, value) = (placeholder.to_string(), value.to_string());
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        Self {
            url: make("https://github.com/user/thoughts.git", ""),
            location: make("~/thoughts", ""),
            path: make(
                if windows_server {
                    r"C:\path\to\repo-or-folder"
                } else {
                    "/path/to/repo-or-folder"
                },
                "",
            ),
            init_branch: make("main", "main"),
            user: make("e.g. jane", ""),
            name: make("my-project", ""),
            create_location: make("~/hyprlayer/repos", ""),
            branch: make("main", "main"),
            profile_name: make("work", ""),
            profile_repo: make("~/work-thoughts", ""),
            new_folder: make("my-project", ""),
            retry_name: make("", ""),
        }
    }

    fn all(&self) -> [&Entity<InputState>; 12] {
        [
            &self.url,
            &self.location,
            &self.path,
            &self.init_branch,
            &self.user,
            &self.name,
            &self.create_location,
            &self.branch,
            &self.profile_name,
            &self.profile_repo,
            &self.new_folder,
            &self.retry_name,
        ]
    }
}

fn text(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().to_string()
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

fn sanitize_project_name(raw: &str) -> String {
    raw.trim().replace(['/', '\\'], "-")
}

fn underscored(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn trim_separators(s: &str) -> &str {
    s.trim_end_matches(['/', '\\'])
}

/// `githubRepoRef` (`lib/github.ts`): `owner/name` from a GitHub URL or a bare `owner/name`.
fn github_repo_ref(source: &str) -> Option<String> {
    static URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)(?:^|[@/])github\.com[/:]([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?/?$",
        )
        .expect("a valid pattern")
    });
    static BARE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)$").expect("a valid pattern")
    });
    let s = source.trim();
    URL.captures(s)
        .or_else(|| BARE.captures(s))
        .map(|c| format!("{}/{}", &c[1], &c[2]))
}

fn auto_folder_name(raw: &str) -> String {
    let raw = raw.trim();
    underscored(basename(trim_separators(raw.trim_suffix(".git"))))
}

fn repo_label(source: &Source) -> String {
    let label = match source {
        Source::Clone { url, .. } => {
            let url = url.trim();
            return github_repo_ref(url).unwrap_or_else(|| {
                let tail = basename(trim_separators(url.trim_suffix(".git")));
                non_empty(tail).unwrap_or_else(|| "repository".into())
            });
        }
        Source::Disk { path } => basename(trim_separators(path.trim())).to_string(),
        Source::Create(_) => String::new(),
    };
    non_empty(&label).unwrap_or_else(|| "repository".into())
}

fn key_of(value: impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// Everything a render or a submit reads, as values; each rule is a pure fn over it.
struct Form {
    source: Source,
    probe: Option<Result<RepoPathStatus, ()>>,
    set_up_git: bool,
    config_missing: bool,
    user: String,
    init_branch: String,
    owners: Owners,
    profiles: Vec<ThoughtsProfile>,
    profile: Option<String>,
    folder: Folder,
    new_folder: String,
    new_profile_open: bool,
    pending: bool,
}

impl Form {
    fn spec(&self) -> Option<&CreateSpec> {
        match &self.source {
            Source::Create(spec) => Some(spec),
            _ => None,
        }
    }

    fn status(&self) -> Option<RepoPathStatus> {
        match (&self.source, &self.probe) {
            (Source::Disk { .. }, Some(Ok(status))) => Some(*status),
            _ => None,
        }
    }

    fn needs_init(&self) -> bool {
        self.status() == Some(RepoPathStatus::NonGit)
    }

    fn is_bare(&self) -> bool {
        self.status() == Some(RepoPathStatus::Bare)
    }

    fn is_missing(&self) -> bool {
        self.status() == Some(RepoPathStatus::Missing)
    }

    fn as_folder(&self) -> bool {
        self.needs_init() && !self.set_up_git
    }

    fn effective_owner(&self) -> Option<String> {
        self.spec()
            .and_then(|s| s.choices.owner.clone())
            .or_else(|| self.owners.list().first().map(|o| o.login.clone()))
    }

    fn github_target(&self) -> Option<GithubTarget> {
        let spec = self.spec().filter(|s| s.choices.github)?;
        let name = github_repo_name(&spec.name);
        if is_reserved_repo_name(&name) {
            return None;
        }
        Some(GithubTarget {
            owner: self.effective_owner()?,
            name,
            private: spec.choices.private,
        })
    }

    fn create_name(&self) -> String {
        self.spec()
            .map(|s| sanitize_project_name(&s.name))
            .unwrap_or_default()
    }

    fn repo_name(&self) -> String {
        match &self.source {
            Source::Create(_) => underscored(&self.create_name()),
            Source::Clone { url, .. } => auto_folder_name(url),
            Source::Disk { path } => auto_folder_name(path),
        }
    }

    fn display_label(&self) -> String {
        match &self.source {
            Source::Create(_) => non_empty(&self.create_name()).unwrap_or_else(|| "project".into()),
            source => repo_label(source),
        }
    }

    fn primary_input(&self) -> &str {
        match &self.source {
            Source::Clone { url, .. } => url.trim(),
            Source::Disk { path } => path.trim(),
            Source::Create(_) => "",
        }
    }

    fn named(&self) -> bool {
        !self.config_missing || !self.user.trim().is_empty()
    }

    fn step1_ok(&self) -> bool {
        match &self.source {
            Source::Create(spec) => {
                !self.create_name().is_empty()
                    && self.named()
                    && !(spec.choices.github && matches!(self.owners, Owners::Loading))
            }
            source => {
                !self.primary_input().is_empty()
                    && (!matches!(source, Source::Disk { .. }) || self.probe.is_some())
                    && (self.as_folder() || self.named())
                    && (!self.needs_init()
                        || self.as_folder()
                        || !self.init_branch.trim().is_empty())
                    && !self.is_bare()
                    && !self.is_missing()
            }
        }
    }

    fn selected_profile(&self) -> Option<&ThoughtsProfile> {
        self.profiles
            .iter()
            .find(|p| p.name == self.profile)
            .or_else(|| self.profiles.first())
    }

    fn folders(&self) -> &[String] {
        self.selected_profile().map_or(&[], |p| &p.folders)
    }

    fn folder_choice(&self) -> Folder {
        match &self.folder {
            Folder::Existing(f) if !self.folders().contains(f) => Folder::Auto,
            folder => folder.clone(),
        }
    }

    fn auto_exists(&self) -> bool {
        let repo = self.repo_name();
        !repo.is_empty() && self.folders().contains(&repo)
    }

    fn resolved_folder(&self) -> String {
        match self.folder_choice() {
            Folder::Auto => self.repo_name(),
            Folder::New => self.new_folder.trim().to_string(),
            Folder::Existing(f) => f,
        }
    }

    fn folder_is_new(&self) -> bool {
        match self.folder_choice() {
            Folder::New => true,
            Folder::Auto => !self.auto_exists(),
            Folder::Existing(_) => false,
        }
    }

    fn auto_label(&self) -> String {
        let repo = self.repo_name();
        if repo.is_empty() {
            "Named after repo".into()
        } else {
            let state = if self.auto_exists() {
                "existing"
            } else {
                "new"
            };
            format!("{repo} ({state})")
        }
    }

    fn folder_label(&self) -> String {
        match self.folder_choice() {
            Folder::Auto => self.auto_label(),
            Folder::New => "New folder…".into(),
            Folder::Existing(f) => f,
        }
    }

    fn preview_path(&self) -> Option<String> {
        let p = self.selected_profile()?;
        let repo = p.thoughts_repo.as_deref().filter(|s| !s.is_empty())?;
        let dir = p.repos_dir.as_deref().filter(|s| !s.is_empty())?;
        let folder = non_empty(&self.resolved_folder()).unwrap_or_else(|| "<repo-name>".into());
        Some(format!("{repo}/{dir}/{folder}/"))
    }

    fn can_submit(&self) -> bool {
        let folder_ok = self.folder_choice() != Folder::New || !self.new_folder.trim().is_empty();
        self.step1_ok()
            && (self.as_folder() || folder_ok)
            && !self.new_profile_open
            && !self.pending
    }

    /// The submit button's idle and in-flight labels.
    fn labels(&self) -> (&'static str, &'static str) {
        match &self.source {
            Source::Clone { .. } => ("Clone repo", "Cloning…"),
            Source::Create(_) => ("Create project", "Creating…"),
            Source::Disk { .. } if self.as_folder() => ("Add folder", "Adding…"),
            Source::Disk { .. } if self.needs_init() => ("Initialize & add", "Initializing…"),
            Source::Disk { .. } => ("Add project", "Importing…"),
        }
    }

    fn thoughts_dir(&self) -> Option<String> {
        (self.folder_choice() != Folder::Auto)
            .then(|| self.resolved_folder())
            .filter(|f| !f.is_empty())
    }

    fn bootstrap_user(&self) -> Option<String> {
        self.config_missing
            .then(|| self.user.trim().to_string())
            .filter(|u| !u.is_empty())
    }

    fn disk_note(&self) -> Option<(&'static str, bool)> {
        let probing = matches!(self.source, Source::Disk { .. })
            && !self.primary_input().is_empty()
            && self.probe.is_none();
        if probing {
            Some(("Checking this path…", false))
        } else if self.needs_init() {
            Some(if self.as_folder() {
                ("Added as a plain folder. No git, no thoughts.", false)
            } else {
                ("Not a git repository. One will be initialized here.", false)
            })
        } else if self.is_bare() {
            Some((
                "This is a bare repository. Choose a normal working copy instead.",
                true,
            ))
        } else if self.is_missing() {
            Some(("No folder at this path.", true))
        } else {
            None
        }
    }
}

fn query<T: Send + 'static>(
    connection: &Entity<Connection>,
    io: &Io,
    topics: &'static [Topic],
    read: Fetch<(), T>,
    cx: &mut App,
) -> Entity<Query<(), T>> {
    let (connection, io) = (connection.clone(), io.clone());
    cx.new(|cx| Query::new((), topics, read, connection, io, cx))
}

/// The wizard's reads, kept on `Navigation` across opens as react-query's cache keeps them.
#[derive(Clone)]
pub struct Reads {
    owners: Entity<Query<(), GithubOwnersOutcome>>,
    username: Entity<Query<(), String>>,
    profiles: Entity<Query<(), Vec<ThoughtsProfile>>>,
    recents: Option<Entity<Query<(), Vec<GithubRepo>>>>,
}

impl Reads {
    /// Recent-repos reads started, and whether none is in flight: a check counting gh's calls.
    pub fn recents_reads(&self, cx: &App) -> (u64, bool) {
        self.recents.as_ref().map_or((0, true), |q| {
            let q = q.read(cx);
            (q.fetches(), q.settled())
        })
    }

    fn new(connection: &Entity<Connection>, io: &Io, cx: &mut App) -> Self {
        let owners = query(
            connection,
            io,
            &[],
            fetch(|c: Arc<RpcClient>, ()| async move { c.list_github_owners().await }),
            cx,
        );
        owners.update(cx, |q, cx| q.reread_on_focus(owners_stale, cx));
        Self {
            owners,
            username: query(
                connection,
                io,
                &[],
                fetch(|c: Arc<RpcClient>, ()| async move { c.default_username().await }),
                cx,
            ),
            profiles: query(
                connection,
                io,
                &[Topic::Bootstrap],
                fetch(|c: Arc<RpcClient>, ()| async move { c.list_thoughts_profiles().await }),
                cx,
            ),
            recents: None,
        }
    }

    /// The hooks' `staleTime`s: owners 10 min once listed, username never, profiles 30 s.
    fn refresh(&self, cx: &mut App) {
        self.owners.update(cx, |q, cx| {
            let good_for = q.last().map_or(Duration::ZERO, owners_stale);
            q.refresh(good_for, cx);
        });
        self.username
            .update(cx, |q, cx| q.refresh(Duration::MAX, cx));
        self.profiles
            .update(cx, |q, cx| q.refresh(Duration::from_secs(30), cx));
    }
}

/// `useGithubOwners`' `staleTime`: only a listing is kept, as signed out and unreachable can
/// end at any time.
fn owners_stale(owners: &GithubOwnersOutcome) -> Duration {
    match owners {
        GithubOwnersOutcome::Ready { .. } => Duration::from_secs(600),
        GithubOwnersOutcome::SignedOut | GithubOwnersOutcome::Unavailable { .. } => Duration::ZERO,
    }
}

/// `useRecentRepos`' `staleTime`.
fn recents_stale(last: Option<&Vec<GithubRepo>>) -> Duration {
    last.filter(|repos| !repos.is_empty())
        .map_or(Duration::ZERO, |_| Duration::from_secs(300))
}

fn refresh_recents(recents: &Entity<Query<(), Vec<GithubRepo>>>, cx: &mut App) {
    recents.update(cx, |q, cx| q.refresh(recents_stale(q.last()), cx));
}

fn on(
    this: &WeakEntity<AddProject>,
    f: impl Fn(&mut AddProject, &mut Window, &mut Context<AddProject>) + 'static,
) -> Click {
    let this = this.clone();
    hyprlayer_ui::button::click(move |window, cx| {
        let _ = this.update(cx, |t, cx| f(t, window, cx));
    })
}

pub struct AddProject {
    nav: WeakEntity<Navigation>,
    connection: Entity<Connection>,
    io: Io,
    bootstrap: Entity<Query<(), BootstrapResult>>,
    owners: Entity<Query<(), GithubOwnersOutcome>>,
    recents: Option<Entity<Query<(), Vec<GithubRepo>>>>,
    profiles: Entity<Query<(), Vec<ThoughtsProfile>>>,
    username: Entity<Query<(), String>>,
    menus: Entity<Menus>,
    inputs: Inputs,
    mode: Mode,
    choices: Choices,
    set_up_git: bool,
    probe: Probe,
    profile: Option<String>,
    folder: Folder,
    new_profile: Option<Op>,
    submit: Op,
    waiting_for: Option<String>,
    cancelling: bool,
    phase: Phase,
    root_seen: Option<String>,
    user_seeded: bool,
    focus: FocusHandle,
    _probe: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl AddProject {
    fn new(
        nav: &Navigation,
        weak: WeakEntity<Navigation>,
        reads: Reads,
        mode: Mode,
        url: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (connection, io) = (nav.connection.clone(), nav.io.clone());
        let bootstrap = nav.services.settings.read(cx).bootstrap.clone();
        let Reads {
            owners,
            username,
            profiles,
            recents,
        } = reads;
        let windows_server = connection
            .read(cx)
            .client()
            .and_then(|c| c.server_os().and_then(PathStyle::for_os))
            == Some(PathStyle::Windows);
        let inputs = Inputs::new(windows_server, window, cx);
        if let Some(url) = url {
            inputs.url.update(cx, |i, cx| i.set_value(url, window, cx));
        }
        let mut subs: Vec<Subscription> =
            inputs
                .all()
                .into_iter()
                .map(|input| {
                    let is_path = *input == inputs.path;
                    cx.subscribe_in(input, window, move |this, _, e: &InputEvent, window, cx| {
                        match e {
                            InputEvent::PressEnter { .. } => this.enter(window, cx),
                            InputEvent::Change => {
                                this.placeholders(window, cx);
                                if is_path {
                                    this.reprobe(window, cx)
                                } else {
                                    cx.notify()
                                }
                            }
                            _ => {}
                        }
                    })
                })
                .collect();
        subs.extend([
            cx.observe_in(&bootstrap, window, |this, _, window, cx| {
                this.seed(window, cx)
            }),
            cx.observe_in(&username, window, |this, _, window, cx| {
                this.seed(window, cx)
            }),
            cx.observe(&owners, |_, _, cx| cx.notify()),
            cx.observe(&profiles, |_, _, cx| cx.notify()),
            cx.subscribe(&connection, |this, _, notice: &Notice, cx| {
                if let Notice::Runtime(event) = notice {
                    match &**event {
                        RuntimeEvent::ProjectCreateProgress {
                            op_id,
                            step,
                            status,
                            detail,
                        } => this.progress(op_id, *step, *status, detail.clone(), cx),
                        RuntimeEvent::ProjectAddWaiting { activity } if this.pending() => {
                            this.waiting_for = activity.clone();
                            if activity.is_none() {
                                this.cancelling = false;
                            }
                            cx.notify();
                        }
                        _ => {}
                    }
                }
            }),
        ]);
        subs.extend(
            recents
                .iter()
                .map(|r| cx.observe(r, |_, _, cx| cx.notify())),
        );
        let mut this = Self {
            nav: weak,
            connection,
            io,
            bootstrap,
            owners,
            recents,
            profiles,
            username,
            menus: cx.new(|_| Menus::default()),
            inputs,
            mode,
            choices: Choices::default(),
            set_up_git: false,
            probe: Probe::default(),
            profile: None,
            folder: Folder::Auto,
            new_profile: None,
            submit: Op::default(),
            waiting_for: None,
            cancelling: false,
            phase: Phase::Repository,
            root_seen: None,
            user_seeded: false,
            focus: cx.focus_handle(),
            _probe: None,
            _subs: subs,
        };
        this.seed(window, cx);
        this.placeholders(window, cx);
        this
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

    fn config_missing(&self, cx: &App) -> bool {
        matches!(
            self.bootstrap.read(cx).last().map(|b| &b.config),
            Some(ConfigSummary::Missing { .. })
        )
    }

    fn owner_state(&self, cx: &App) -> Owners {
        let q = self.owners.read(cx);
        match (q.last(), q.error()) {
            (Some(GithubOwnersOutcome::Ready { owners }), _) => Owners::Ready(owners.clone()),
            (Some(GithubOwnersOutcome::SignedOut), _) => Owners::Ready(Vec::new()),
            (Some(GithubOwnersOutcome::Unavailable { .. }), _) | (None, Some(_)) => {
                Owners::Unreachable
            }
            (None, None) => Owners::Loading,
        }
    }

    fn form(&self, cx: &App) -> Form {
        let i = &self.inputs;
        let source = match self.mode {
            Mode::Clone => Source::Clone {
                url: text(&i.url, cx),
                location: text(&i.location, cx),
            },
            Mode::Disk => Source::Disk {
                path: text(&i.path, cx),
            },
            Mode::Create => Source::Create(CreateSpec {
                name: text(&i.name, cx),
                location: text(&i.create_location, cx),
                branch: text(&i.branch, cx),
                choices: self.choices.clone(),
            }),
        };
        let probe = (self.probe.path == text(&i.path, cx).trim())
            .then(|| {
                self.probe
                    .answer
                    .as_ref()
                    .map(|a| a.clone().map_err(|_| ()))
            })
            .flatten();
        Form {
            source,
            probe,
            set_up_git: self.set_up_git,
            config_missing: self.config_missing(cx),
            user: text(&i.user, cx),
            init_branch: text(&i.init_branch, cx),
            owners: self.owner_state(cx),
            profiles: self.profiles.read(cx).last().cloned().unwrap_or_default(),
            profile: self.profile.clone(),
            folder: self.folder.clone(),
            new_folder: text(&i.new_folder, cx),
            new_profile_open: self.new_profile.is_some(),
            pending: self.pending(),
        }
    }

    fn pending(&self) -> bool {
        self.submit.busy || matches!(self.phase, Phase::Creating { .. })
    }

    fn busy(&self) -> bool {
        self.pending()
            || matches!(
                &self.phase,
                Phase::Stalled { retry, .. } if retry.publishing
            )
    }

    fn subtitle(&self, form: &Form) -> String {
        match &self.phase {
            Phase::Stalled { .. } => format!("{} · local only", form.display_label()),
            Phase::Creating { .. } => format!("Creating {}", form.display_label()),
            _ if form.as_folder() => "Local folder".into(),
            Phase::Repository => "Step 1 of 2 · Repository".into(),
            Phase::Thoughts => "Step 2 of 2 · Thoughts".into(),
        }
    }

    /// The server's repos root fills the empty locations, once per root it reports.
    fn seed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let root = self
            .bootstrap
            .read(cx)
            .last()
            .map(|b| b.default_repos_root.clone())
            .filter(|r| !r.is_empty());
        if let Some(root) = root.filter(|r| self.root_seen.as_ref() != Some(r)) {
            self.root_seen = Some(root.clone());
            let targets = [
                (self.mode == Mode::Clone).then(|| self.inputs.location.clone()),
                Some(self.inputs.create_location.clone()),
            ];
            for input in targets.into_iter().flatten() {
                if text(&input, cx).is_empty() {
                    let root = root.clone();
                    input.update(cx, |i, cx| i.set_value(root, window, cx));
                }
            }
        }
        let name = self.username.read(cx).last().cloned();
        if let Some(name) = name.filter(|_| !self.user_seeded && self.config_missing(cx)) {
            self.user_seeded = true;
            if text(&self.inputs.user, cx).is_empty() {
                self.inputs
                    .user
                    .update(cx, |i, cx| i.set_value(name, window, cx));
            }
        }
        cx.notify();
    }

    /// The placeholders that follow what is typed: `~/<profile name>-thoughts` and the repo's name.
    fn placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = text(&self.inputs.profile_name, cx);
        let repo = format!(
            "~/{}-thoughts",
            non_empty(name.trim()).unwrap_or_else(|| "work".into())
        );
        let folder = non_empty(&self.form(cx).repo_name()).unwrap_or_else(|| "my-project".into());
        for (input, wanted) in [
            (&self.inputs.profile_repo, repo),
            (&self.inputs.new_folder, folder),
        ] {
            input.update(cx, |i, cx| i.set_placeholder(wanted, window, cx));
        }
    }

    /// `useRecentRepos` reads only once Clone is shown.
    fn follow_recents(&mut self, cx: &mut Context<Self>) {
        if self.mode != Mode::Clone {
            return;
        }
        if let Some(recents) = &self.recents {
            refresh_recents(recents, cx);
            return;
        }
        let Ok(recents) = self.nav.update(cx, |nav, cx| nav.add_recents(cx)) else {
            return;
        };
        self._subs
            .push(cx.observe(&recents, |_, _, cx| cx.notify()));
        self.recents = Some(recents);
    }

    fn first_input(&self) -> &Entity<InputState> {
        match self.mode {
            Mode::Clone => &self.inputs.url,
            Mode::Disk => &self.inputs.path,
            Mode::Create => &self.inputs.name,
        }
    }

    fn focus(input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
        let handle = input.read(cx).focus_handle(cx);
        handle.focus(window, cx);
    }

    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if mode == self.mode || self.pending() {
            return;
        }
        // `RepoSourcePicker.setMode`: entering Clone or Disk starts that mode's fields over.
        let cleared: &[&Entity<InputState>] = match mode {
            Mode::Clone => &[&self.inputs.url, &self.inputs.location],
            Mode::Disk => &[&self.inputs.path],
            Mode::Create => &[],
        };
        for input in cleared {
            input.update(cx, |i, cx| i.set_value("", window, cx));
        }
        self.mode = mode;
        self.placeholders(window, cx);
        self.follow_recents(cx);
        self.reprobe(window, cx);
        Self::focus(self.first_input(), window, cx);
        cx.notify();
    }

    fn reprobe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = text(&self.inputs.path, cx).trim().to_string();
        if self.mode != Mode::Disk || path == self.probe.path {
            cx.notify();
            return;
        }
        self.probe = Probe {
            path: path.clone(),
            answer: None,
        };
        self._probe = (!path.is_empty()).then(|| {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(DEBOUNCE).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    let asked = path.clone();
                    this.call(
                        move |c| async move { c.inspect_repo_path(asked).await },
                        move |this, answer, _, cx| {
                            if this.probe.path == path {
                                this.probe.answer = Some(answer);
                                cx.notify();
                            }
                        },
                        window,
                        cx,
                    )
                });
            })
        });
        cx.notify();
    }

    fn progress(
        &mut self,
        event_op: &str,
        step: CreateStep,
        status: StepStatus,
        detail: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let progress = match &mut self.phase {
            Phase::Creating { op_id, progress }
            | Phase::Stalled {
                op_id, progress, ..
            } if op_id.as_str() == event_op => progress,
            _ => return,
        };
        progress.retain(|(s, ..)| *s != step);
        progress.push((step, status, detail));
        cx.notify();
    }

    /// The form's submit (Enter, or the primary button): Next on step 1 unless it adds a folder.
    fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.phase {
            Phase::Repository if !self.form(cx).as_folder() => self.next(window, cx),
            // The stalled panel's retry name is the form's lone field, so Enter submits it again.
            Phase::Repository | Phase::Thoughts | Phase::Stalled { .. } => self.send(window, cx),
            Phase::Creating { .. } => {}
        }
    }

    fn next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form(cx).step1_ok() {
            self.phase = Phase::Thoughts;
            // Step 1's fields leave; the wizard keeps focus so Escape still reaches the dialog.
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    /// `goBack`: the repository step again, with every outcome of the last try cleared.
    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending() {
            return;
        }
        self.phase = Phase::Repository;
        self.new_profile = None;
        self.submit.error = None;
        Self::focus(self.first_input(), window, cx);
        cx.notify();
    }

    pub(super) fn dismiss(&self, window: &mut Window, cx: &mut Context<Self>) {
        clear_add_dialog(&self.nav, cx.entity_id(), cx);
        window.close_dialog(cx);
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.busy() {
            self.dismiss(window, cx);
        }
    }

    fn succeed(&mut self, project: ProjectView, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(window, cx);
        let _ = self.nav.update(cx, |n, cx| {
            n.services.bootstrap.update(cx, |q, cx| q.invalidate(cx));
            n.leads.update(cx, |q, cx| q.invalidate(cx));
            n.go(Route::project(&project.path), cx);
        });
    }

    fn landed(
        &mut self,
        result: Result<ProjectView, UiError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit.busy = false;
        self.waiting_for = None;
        self.cancelling = false;
        match result {
            Ok(project) => self.succeed(project, window, cx),
            Err(e) if e.code == "project_add_cancelled" => {
                self.focus.focus(window, cx);
            }
            Err(e) => self.submit.error = Some(e),
        }
        cx.notify();
    }

    pub(super) fn can_cancel_wait(&self, cx: &App) -> bool {
        self.pending()
            && self.waiting_for.is_some()
            && self
                .connection
                .read(cx)
                .client()
                .is_some_and(|c| c.server_features().cancel_project_add)
    }

    pub(super) fn cancel_waiting(&mut self, cx: &mut Context<Self>) {
        if self.cancelling || !self.can_cancel_wait(cx) {
            return;
        }
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        if !client.server_features().cancel_project_add {
            return;
        }
        self.cancelling = true;
        let _ = self.io.spawn(async move {
            // server-compat: gated on cancel_project_add
            let _ = client.cancel_project_add().await;
        });
        cx.notify();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = self.form(cx);
        if !form.can_submit() {
            return;
        }
        let primary = form.primary_input().to_string();
        self.submit.error = None;
        if form.as_folder() {
            self.submit.busy = true;
            self.call(
                move |c| async move { c.import_local_folder(primary, None).await },
                Self::landed,
                window,
                cx,
            );
            cx.notify();
            return;
        }
        let thoughts_dir = form.thoughts_dir();
        let profile = form.selected_profile().and_then(|p| p.name.clone());
        let user = form.bootstrap_user();
        match &form.source {
            Source::Create(spec) => {
                let op_id = uuid::Uuid::new_v4().to_string();
                let github = form.github_target();
                let owner = github
                    .as_ref()
                    .map(|t| t.owner.clone())
                    .or_else(|| form.effective_owner());
                let remote = github_repo_name(&spec.name);
                let req = CreateProjectRequest {
                    op_id: op_id.clone(),
                    name: form.create_name(),
                    location: non_empty(spec.location.trim()),
                    branch: non_empty(spec.branch.trim()),
                    scaffold: Scaffold {
                        readme: spec.choices.readme,
                        gitignore: spec.choices.gitignore,
                    },
                    github,
                    thoughts_dir,
                    profile,
                    bootstrap_user: user,
                };
                // Before the call: its events can land ahead of its reply.
                self.phase = Phase::Creating {
                    op_id,
                    progress: Vec::new(),
                };
                self.focus.focus(window, cx);
                self.call(
                    move |c| async move { c.create_project(req).await },
                    move |this, result, window, cx| this.created(result, owner, remote, window, cx),
                    window,
                    cx,
                );
            }
            Source::Clone { location, .. } => {
                self.submit.busy = true;
                self.focus.focus(window, cx);
                let location = non_empty(location.trim());
                self.call(
                    move |c| async move {
                        c.clone_project(primary, location, None, thoughts_dir, profile, user)
                            .await
                    },
                    Self::landed,
                    window,
                    cx,
                );
            }
            Source::Disk { .. } => {
                self.submit.busy = true;
                self.focus.focus(window, cx);
                let branch = form
                    .needs_init()
                    .then(|| non_empty(form.init_branch.trim()).unwrap_or_else(|| "main".into()));
                self.call(
                    move |c| async move {
                        c.import_project(primary, branch, None, thoughts_dir, profile, user)
                            .await
                    },
                    Self::landed,
                    window,
                    cx,
                );
            }
        }
        cx.notify();
    }

    fn created(
        &mut self,
        result: Result<CreatedProject, UiError>,
        owner: Option<String>,
        remote: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.waiting_for = None;
        self.cancelling = false;
        let (op_id, progress) = match std::mem::replace(&mut self.phase, Phase::Thoughts) {
            Phase::Creating { op_id, progress } => (op_id, progress),
            other => {
                self.phase = other;
                return;
            }
        };
        match result {
            Ok(outcome) if outcome.github_error.is_some() => {
                self.inputs
                    .retry_name
                    .update(cx, |i, cx| i.set_value(remote, window, cx));
                self.phase = Phase::Stalled {
                    op_id,
                    progress,
                    outcome: Box::new(outcome),
                    retry: Retry {
                        owner,
                        ..Retry::default()
                    },
                };
            }
            Ok(outcome) => self.succeed(outcome.project, window, cx),
            Err(e) if e.code == "project_add_cancelled" => {
                self.focus.focus(window, cx);
            }
            Err(e) => self.submit.error = Some(e),
        }
        cx.notify();
    }

    fn retry_target(&self, cx: &App) -> Option<(String, String)> {
        let Phase::Stalled { retry, .. } = &self.phase else {
            return None;
        };
        let name = github_repo_name(&text(&self.inputs.retry_name, cx));
        retry
            .owner
            .clone()
            .filter(|_| !is_reserved_repo_name(&name))
            .map(|owner| (owner, name))
    }

    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.retry_target(cx);
        let private = self.choices.private;
        let Phase::Stalled {
            op_id,
            progress,
            outcome,
            retry,
        } = &mut self.phase
        else {
            return;
        };
        let Some((owner, name)) = target.filter(|_| !retry.publishing) else {
            return;
        };
        let next = uuid::Uuid::new_v4().to_string();
        *op_id = next.clone();
        progress.retain(|(s, ..)| !GITHUB_STEPS.contains(s));
        retry.publishing = true;
        retry.error = None;
        let path = outcome.project.path.clone();
        self.call(
            move |c| async move {
                c.publish_project_to_github(next, path, owner, name, private)
                    .await
            },
            |this, result, window, cx| {
                let Phase::Stalled { outcome, retry, .. } = &mut this.phase else {
                    return;
                };
                retry.publishing = false;
                match result {
                    Ok(_) => {
                        let project = outcome.project.clone();
                        this.succeed(project, window, cx);
                    }
                    Err(e) => retry.error = Some(e),
                }
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    fn open_stalled(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Phase::Stalled { outcome, retry, .. } = &self.phase
            && !retry.publishing
        {
            let project = outcome.project.clone();
            self.succeed(project, window, cx);
        }
    }

    fn pick_profile(&mut self, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        if value == NEW_PROFILE {
            self.new_profile = Some(Op::default());
            for input in [&self.inputs.profile_name, &self.inputs.profile_repo] {
                input.update(cx, |i, cx| i.set_value("", window, cx));
            }
            Self::focus(&self.inputs.profile_name, window, cx);
        } else {
            self.profile = (value != DEFAULT_PROFILE).then(|| value.to_string());
            self.new_profile = None;
        }
        cx.notify();
    }

    fn pick_folder(&mut self, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.folder = match value {
            AUTO_FOLDER => Folder::Auto,
            NEW_FOLDER => Folder::New,
            other => Folder::Existing(other.to_string()),
        };
        if self.folder == Folder::New {
            Self::focus(&self.inputs.new_folder, window, cx);
        }
        cx.notify();
    }

    fn create_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = text(&self.inputs.profile_name, cx).trim().to_string();
        let repo = non_empty(text(&self.inputs.profile_repo, cx).trim());
        let Some(op) = self.new_profile.as_mut().filter(|op| !op.busy) else {
            return;
        };
        if name.is_empty() {
            return;
        }
        op.busy = true;
        op.error = None;
        self.call(
            move |c| async move { c.create_thoughts_profile(name, repo).await },
            |this, result, _, cx| {
                // `createProfile.reset()`: Back or a re-pick drops the reply.
                let waiting = this.new_profile.as_ref().is_some_and(|op| op.busy);
                match result {
                    Ok(created) if waiting => {
                        this.profile = created.name;
                        this.new_profile = None;
                    }
                    Err(e) if waiting => {
                        this.new_profile = Some(Op {
                            busy: false,
                            error: Some(e),
                        });
                    }
                    _ => {}
                }
                this.profiles.update(cx, |q, cx| q.invalidate(cx));
                this.bootstrap.update(cx, |q, cx| q.invalidate(cx));
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    fn choose(&mut self, f: impl FnOnce(&mut Choices), cx: &mut Context<Self>) {
        if !self.pending() {
            f(&mut self.choices);
            cx.notify();
        }
    }

    /// The footer's right-hand button: (id, label, enabled).
    fn primary(&self, form: &Form, cx: &App) -> (&'static str, String, bool) {
        let (idle, busy) = form.labels();
        let label = match (form.pending, self.waiting_for.as_deref()) {
            (true, Some(waiting)) => waiting.to_string(),
            (true, None) => busy.to_string(),
            (false, _) => idle.to_string(),
        };
        match &self.phase {
            Phase::Repository if form.as_folder() => ("add-submit", label, form.can_submit()),
            Phase::Repository => ("add-next", "Next".into(), form.step1_ok()),
            Phase::Thoughts => ("add-submit", label, form.can_submit()),
            Phase::Creating { .. } => ("add-busy", label, false),
            Phase::Stalled { retry, .. } => (
                "add-retry",
                "Try GitHub again".into(),
                !retry.publishing && self.retry_target(cx).is_some(),
            ),
        }
    }

    /// The disk path field, for a test to fill as Browse does.
    #[cfg(feature = "test-support")]
    pub fn path_input(&self) -> Entity<InputState> {
        self.inputs.path.clone()
    }

    pub fn dump(&self, cx: &App) -> Value {
        let form = self.form(cx);
        let (id, label, enabled) = self.primary(&form, cx);
        let i = &self.inputs;
        let (progress, stalled) = match &self.phase {
            Phase::Creating { progress, .. } => (Some(progress), None),
            Phase::Stalled {
                progress,
                outcome,
                retry,
                ..
            } => (Some(progress), Some((outcome, retry))),
            _ => (None, None),
        };
        json!({
            "phase": match self.phase {
                Phase::Repository => "repository",
                Phase::Thoughts => "thoughts",
                Phase::Creating { .. } => "creating",
                Phase::Stalled { .. } => "stalled",
            },
            "mode": self.mode.key(),
            "subtitle": self.subtitle(&form),
            "url": text(&i.url, cx),
            "location": text(&i.location, cx),
            "path": text(&i.path, cx),
            "name": text(&i.name, cx),
            "probe": match (&form.source, &form.probe) {
                (Source::Disk { .. }, Some(Ok(status))) => json!(key_of(status)),
                (Source::Disk { .. }, Some(Err(()))) => json!("failed"),
                _ => Value::Null,
            },
            "note": form.disk_note().map(|(note, _)| note),
            "primary": { "id": id, "label": label, "enabled": enabled },
            "pending": form.pending,
            "waitingFor": self.waiting_for,
            "error": self.submit.error.as_ref().map(|e| &e.message),
            "owners": match form.owners {
                Owners::Loading => "loading",
                Owners::Unreachable => "unreachable",
                Owners::Ready(_) => "ready",
            },
            "github": form.github_target().map(|t| format!("{}/{}", t.owner, t.name)),
            "gitignore": self.choices.gitignore.map(key_of),
            "folder": form.folder_label(),
            "preview": form.preview_path(),
            "progress": progress.map(|p| {
                p.iter()
                    .map(|(step, status, _)| (key_of(step), json!(key_of(status))))
                    .collect::<serde_json::Map<_, _>>()
            }),
            "githubError": stalled.and_then(|(o, _)| o.github_error.as_ref().map(|e| &e.message)),
            "retryError": stalled.and_then(|(_, r)| r.error.as_ref().map(|e| &e.message)),
        })
    }
}

impl Navigation {
    fn add_reads(&mut self, cx: &mut App) -> &mut Reads {
        let (connection, io) = (&self.connection, &self.io);
        self.add_reads
            .get_or_insert_with(|| Reads::new(connection, io, cx))
    }

    fn add_recents(&mut self, cx: &mut App) -> Entity<Query<(), Vec<GithubRepo>>> {
        let (connection, io) = (self.connection.clone(), self.io.clone());
        let recents = self.add_reads(cx).recents.get_or_insert_with(|| {
            let f = fetch(|c: Arc<RpcClient>, ()| async move { c.list_recent_repos().await });
            let recents = query(&connection, &io, &[], f, cx);
            recents.update(cx, |q, cx| {
                q.reread_on_focus(|repos| recents_stale(Some(repos)), cx)
            });
            recents
        });
        let recents = recents.clone();
        refresh_recents(&recents, cx);
        recents
    }

    /// `AddProjectDialog` on `mode`; `url` fills Clone's Repository URL, as `initialUrl` does.
    pub fn add_project(
        &mut self,
        mode: Mode,
        url: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_practice(cx) {
            return;
        }
        if self
            .add_dialog
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some()
        {
            return;
        }
        let weak = cx.weak_entity();
        if mode == Mode::Clone {
            self.add_recents(cx);
        }
        let reads = self.add_reads(cx).clone();
        reads.refresh(cx);
        let wizard = cx.new(|cx| AddProject::new(self, weak.clone(), reads, mode, url, window, cx));
        let wizard_id = wizard.entity_id();
        self.add_dialog = Some(wizard.downgrade());
        let first = Rc::new(Cell::new(true));
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            if first.replace(false) {
                let input = wizard.read(cx).first_input().clone();
                AddProject::focus(&input, window, cx);
            }
            let (busy, subtitle) = {
                let w = wizard.read(cx);
                (w.busy(), w.subtitle(&w.form(cx)))
            };
            let t = tokens(cx);
            let close_nav = weak.clone();
            // `Dialog`'s header is `py-3` over a `p-4` body.
            sized(dialog, Size::Md, window)
                .centered()
                .close_button(false)
                .bg(t.panel)
                .rounded(zpx(5.0))
                .keyboard(!busy)
                .overlay_closable(!busy)
                .on_close(move |_, _, cx| clear_add_dialog(&close_nav, wizard_id, cx))
                .pt(zpx(12.0))
                .title(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(zpx(12.0))
                        .child(tracked(
                            "add-title",
                            div()
                                .relative()
                                .typed(Type::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child("Add project"),
                        ))
                        .child(tracked(
                            "add-subtitle",
                            div()
                                .relative()
                                .typed(Type::Ui)
                                .text_color(t.ink_dim)
                                .child(subtitle),
                        )),
                )
                .child(wizard.clone())
        });
    }
}

fn clear_add_dialog(nav: &WeakEntity<Navigation>, id: EntityId, cx: &mut App) {
    let _ = nav.update(cx, |n, _| {
        if n.add_dialog.as_ref().is_some_and(|w| w.entity_id() == id) {
            n.add_dialog = None;
        }
    });
}
