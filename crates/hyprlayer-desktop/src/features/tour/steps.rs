//! `steps.ts`: every tour step, the what's-new card's copy, and which steps this client can run.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TourPath {
    FirstRun,
    WhatsNew,
}

impl TourPath {
    pub const ALL: [Self; 2] = [Self::FirstRun, Self::WhatsNew];

    pub fn other(self) -> Self {
        match self {
            Self::FirstRun => Self::WhatsNew,
            Self::WhatsNew => Self::FirstRun,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::FirstRun => "First run",
            Self::WhatsNew => "What’s new",
        }
    }
}

/// Tauri's `AnchorId`: a control a step points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    ProjectsAdd,
    SidebarProject,
    LeadDock,
    LeadDockHeader,
    LeadDockExpand,
    LeadDockInput,
    LeadDockRemote,
    LeadPanelRunning,
    LeadPanelQueue,
    LeadPanelHost,
    LeadPanelEdge,
    AgentTab,
    StatusbarServer,
}

impl Anchor {
    pub fn id(self) -> &'static str {
        match self {
            Self::ProjectsAdd => "projects.add",
            Self::SidebarProject => "sidebar.project",
            Self::LeadDock => "lead.dock",
            Self::LeadDockHeader => "lead.dock.header",
            Self::LeadDockExpand => "lead.dock.expand",
            Self::LeadDockInput => "lead.dock.input",
            Self::LeadDockRemote => "lead.dock.remote",
            Self::LeadPanelRunning => "lead.panel.running",
            Self::LeadPanelQueue => "lead.panel.queue",
            Self::LeadPanelHost => "lead.panel.host",
            Self::LeadPanelEdge => "lead.panel.edge",
            Self::AgentTab => "agent.tab",
            Self::StatusbarServer => "statusbar.server",
        }
    }

    /// Whether this client draws the control yet; `Err` says what is missing.
    pub fn built(self) -> Result<(), &'static str> {
        match self {
            Self::LeadDockHeader | Self::LeadDockExpand => {
                Err("the Lead dock has no expanded chat yet")
            }
            Self::LeadDockRemote => Err("the Lead dock has no Remote Control yet"),
            Self::LeadPanelRunning | Self::LeadPanelHost | Self::LeadPanelEdge => {
                Err("the Lead panel has only its queue")
            }
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

impl Side {
    pub fn name(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    pub fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// What a step does to put its anchor on screen before it looks for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reveal {
    None,
    ProjectBoard,
    LeadExpanded,
    TourAgentTab,
}

/// The existing signal that completes a TRY IT step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    ProjectAdded,
    LeadOpened,
    LeadMessageSent,
    LeadExpanded,
    AgentSpawned,
    LeadPanelAdjusted,
    LeadAnswered,
}

/// What must hold before the step can run in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Project,
    Lead,
    Engine,
    Server,
    LeadPanel,
}

pub struct Also {
    pub anchor: Anchor,
    pub label: &'static str,
}

pub struct Point {
    pub title: &'static str,
    pub text: &'static str,
}

pub struct TryIt {
    pub signal: Signal,
    pub waiting: &'static str,
    pub done: &'static str,
    pub prompt: Option<&'static str>,
    pub prompt_label: Option<&'static str>,
}

pub struct Step {
    pub id: &'static str,
    pub path: TourPath,
    /// Seen features drop out of later what's-new runs.
    pub feature: &'static str,
    /// The app version the feature shipped in.
    pub since: &'static str,
    /// `None`: an intro card, shown in the middle of the window over a scrim.
    pub anchor: Option<Anchor>,
    pub also: Option<Also>,
    /// The step reads fine without its anchor: no "isn't on screen".
    pub anchor_optional: bool,
    pub side: Side,
    pub reveal: Reveal,
    pub needs: &'static [Need],
    pub title: &'static str,
    /// Paragraphs split on a blank line; `{chord:<command id>}` renders that command's binding.
    pub body: &'static str,
    pub points: &'static [Point],
    pub note: Option<&'static str>,
    pub try_it: Option<TryIt>,
}

/// The tour's first task: costs one agent's read, touches nothing in the user's checkout.
pub const SAFE_FIRST_TASK: &str = concat!(
    "Spawn one agent to read this project and tell me in five lines what it does and how it's laid out. ",
    "Read only: no edits, commits or PRs. Archive its workstream when it reports back."
);

/// The last release before the tour: an upgrade with no tour store saw this one.
pub const PRE_TOUR_VERSION: &str = "0.8.24";
const LEAD_RELEASE: &str = "0.8.25";

const FIRST_RUN_TAIL: &str = "Take the tour again any time from Help in quick settings.";

const STEP: Step = Step {
    id: "",
    path: TourPath::FirstRun,
    feature: "",
    since: LEAD_RELEASE,
    anchor: None,
    also: None,
    anchor_optional: false,
    side: Side::Bottom,
    reveal: Reveal::None,
    needs: &[],
    title: "",
    body: "",
    points: &[],
    note: None,
    try_it: None,
};

pub static STEPS: &[Step] = &[
    Step {
        id: "fr.intro",
        feature: "lead.intro",
        title: "Meet your Lead Engineer",
        body: concat!(
            "Every project gets a Lead Engineer: an engineering lead you talk to. Tell it what you want, and it gets ",
            "the work done through other agents.\n\nIt never writes code itself. It plans the work, starts an agent for ",
            "each piece, keeps an eye on them, and comes to you when it needs a decision."
        ),
        note: Some("If you’ve only run one agent at a time before, you’ll now ask for outcomes and leave the agents to the Lead."),
        ..STEP
    },
    Step {
        id: "fr.how",
        feature: "lead.how",
        title: "What the Lead does for you",
        points: &[
            Point { title: "Plans", text: "Breaks your request into pieces. Work it hasn’t started waits in a queue you can reorder." },
            Point {
                title: "Starts the work",
                text: concat!(
                    "Gives each piece a workstream, with its own worktree and branch, and spawns an agent there with a ",
                    "written brief, on your default engine."
                ),
            },
            Point { title: "Watches", text: "Follows every agent. When one has a question, the Lead brings it to you." },
            Point { title: "Lands it", text: "Checks the result, merges the PR once it validates, and archives the workstream." },
        ],
        note: Some(concat!(
            "Next you’ll open the Lead, give it one small read-only job, and watch it start an agent, follow it and ",
            "report back. Nothing in your checkout changes. It takes about 3 minutes."
        )),
        ..STEP
    },
    Step {
        id: "fr.open",
        feature: "lead.open",
        anchor: Some(Anchor::SidebarProject),
        side: Side::Right,
        needs: &[Need::Server, Need::Project, Need::Lead],
        title: "Open your project’s Lead",
        body: concat!(
            "Each project in the sidebar has its own Lead. Click the project’s name to open its board: the Lead’s dock ",
            "sits at the bottom. From anywhere in the project, {chord:lead.open} opens the Lead’s chat.\n\nThe ",
            "project’s icon glows amber when the Lead, or one of its agents, needs you."
        ),
        try_it: Some(TryIt {
            signal: Signal::LeadOpened,
            waiting: "Click the project in the sidebar",
            done: "The Lead’s dock is open",
            prompt: None,
            prompt_label: None,
        }),
        ..STEP
    },
    Step {
        id: "fr.prompt",
        feature: "lead.prompt",
        anchor: Some(Anchor::LeadDock),
        also: Some(Also { anchor: Anchor::LeadDockHeader, label: "Click the title line or the arrow to expand" }),
        side: Side::Top,
        reveal: Reveal::ProjectBoard,
        needs: &[Need::Server, Need::Project, Need::Lead, Need::Engine],
        title: "Talk to the Lead here",
        body: concat!(
            "This bar at the bottom of the board is the Lead’s dock. Ask it for work in plain words, and it replies ",
            "here.\n\nTo see the whole conversation, click the dock’s title line or the arrow at its right end. That ",
            "opens the full chat.\n\nStart with a job that only reads. The Lead gives it a scratch worktree, so your ",
            "checkout stays as it is."
        ),
        try_it: Some(TryIt {
            signal: Signal::LeadMessageSent,
            waiting: "Waiting for you to press Send",
            done: "Sent. The Lead is planning.",
            prompt: Some(SAFE_FIRST_TASK),
            prompt_label: Some("Put it in the Lead’s box"),
        }),
        ..STEP
    },
    Step {
        id: "fr.expand",
        feature: "lead.expand",
        anchor: Some(Anchor::LeadDockExpand),
        side: Side::Top,
        reveal: Reveal::ProjectBoard,
        needs: &[Need::Server, Need::Project, Need::Lead],
        title: "Open the full chat",
        body: concat!(
            "The dock shows the Lead’s latest line. Click that line, or the arrow, to open the whole conversation with ",
            "the Lead panel beside it.\n\nEsc shrinks it back to the dock."
        ),
        try_it: Some(TryIt {
            signal: Signal::LeadExpanded,
            waiting: "Waiting for you to open the chat",
            done: "The full chat is open",
            prompt: None,
            prompt_label: None,
        }),
        ..STEP
    },
    Step {
        id: "fr.handoff",
        feature: "lead.panel.running",
        anchor: Some(Anchor::LeadPanelRunning),
        side: Side::Left,
        reveal: Reveal::LeadExpanded,
        needs: &[Need::Server, Need::Project, Need::Lead, Need::LeadPanel],
        title: "It plans, then hands off",
        body: concat!(
            "The Lead opens a workstream and spawns an agent into it. Running shows each piece and how far it has got: ",
            "plan, build, validate, merged.\n\nPlanned work waits in Queue. Drag an item, or focus it and press ↑ or ↓, ",
            "to reorder it; remove it to cancel. Drag the panel’s edge to resize it; {chord:view.toggleLeadPanel} hides it."
        ),
        try_it: Some(TryIt {
            signal: Signal::AgentSpawned,
            waiting: "Waiting for the Lead to spawn an agent",
            done: "Agent spawned",
            prompt: None,
            prompt_label: None,
        }),
        ..STEP
    },
    Step {
        id: "fr.agent",
        feature: "agent.tab",
        anchor: Some(Anchor::AgentTab),
        side: Side::Bottom,
        reveal: Reveal::TourAgentTab,
        needs: &[Need::Server, Need::Project],
        title: "Each agent works in its own tab",
        body: concat!(
            "Open it to watch. The first message is the Lead’s brief, marked “from Lead Engineer”: the job, the limits, ",
            "and how to report back.\n\nThe agent runs on your default engine, in your permission mode. When it has a ",
            "question, it asks the Lead, and the Lead asks you."
        ),
        ..STEP
    },
    Step {
        id: "fr.stats",
        feature: "lead.panel.host",
        anchor: Some(Anchor::LeadPanelHost),
        also: Some(Also { anchor: Anchor::StatusbarServer, label: "The same numbers, a click away" }),
        side: Side::Left,
        reveal: Reveal::LeadExpanded,
        needs: &[Need::Server, Need::Project, Need::Lead, Need::LeadPanel],
        title: "See what the server is carrying",
        body: concat!(
            "Every agent runs on one server. Stats counts live agents against the Lead’s limit, with workstreams and ",
            "open PRs.\n\nHost shows the server itself. CPU is how busy it is right now. Memory is what’s in use, with ",
            "cache in the paler part. Swap climbs when memory runs out. When memory stays full or swap climbs, start ",
            "fewer agents.\n\nClick the Server button in the status bar for the same numbers. To keep them on the button, ",
            "turn on Show server stats in status bar in quick settings."
        ),
        ..STEP
    },
    Step {
        id: "fr.report",
        feature: "lead.report",
        anchor: Some(Anchor::LeadPanelRunning),
        side: Side::Left,
        reveal: Reveal::LeadExpanded,
        needs: &[Need::Server, Need::Project, Need::Lead, Need::LeadPanel],
        title: "It reports back, then tidies up",
        body: concat!(
            "When the agent finishes, the Lead reads its result and sums it up in the chat. Then it archives the ",
            "workstream, which leaves Running. It asks first, unless you run in bypass mode.\n\nNext time, ask for a ",
            "real change. The Lead opens a PR for it and merges it once it validates."
        ),
        note: Some(FIRST_RUN_TAIL),
        try_it: Some(TryIt {
            signal: Signal::LeadAnswered,
            waiting: "Answer the Lead’s question in the chat",
            done: "The workstream is archived",
            prompt: None,
            prompt_label: None,
        }),
        ..STEP
    },
    Step {
        id: "wn.remote",
        path: TourPath::WhatsNew,
        feature: "lead.remoteControl",
        anchor: Some(Anchor::LeadDockRemote),
        side: Side::Top,
        reveal: Reveal::ProjectBoard,
        needs: &[Need::Server, Need::Project, Need::Lead],
        title: "Reach the Lead from your phone",
        body: concat!(
            "Turn on Remote Control and this Lead shows up in the Claude app. Open in Claude and Copy link appear ",
            "here once the Lead is running."
        ),
        ..STEP
    },
    Step {
        id: "wn.resume",
        path: TourPath::WhatsNew,
        feature: "agents.resume",
        anchor: Some(Anchor::AgentTab),
        anchor_optional: true,
        side: Side::Bottom,
        needs: &[Need::Server],
        title: "Agents pick up where they left off",
        body: concat!(
            "If the server restarts, a terminal agent that was mid-turn resumes in its own tab and conversation. Only ",
            "the tab you’re looking at resizes an agent’s terminal, so a second window can’t squash it."
        ),
        ..STEP
    },
    Step {
        id: "wn.server",
        path: TourPath::WhatsNew,
        feature: "server.button",
        anchor: Some(Anchor::StatusbarServer),
        side: Side::Top,
        title: "Your server, at a glance",
        body: concat!(
            "The app is a client of a hyprlayer-server, on this machine or over ssh. Click the Server button for that ",
            "host’s CPU, memory and running agents, or to switch servers. Turn on Show server stats in status bar, in ",
            "quick settings, to keep them on the button."
        ),
        ..STEP
    },
];

pub struct CardIntro {
    pub title: &'static str,
    pub body: &'static str,
    pub note: &'static str,
}

/// The what's-new card's lead-in per version: what a user upgrading from it has never seen.
pub fn card_intro(version: &str) -> Option<CardIntro> {
    (version == LEAD_RELEASE).then_some(CardIntro {
        title: "Meet the Lead Engineer",
        body: concat!(
            "Every project now has a Lead Engineer: an engineering lead you talk to. Say what you want. It plans the ",
            "work, starts agents in their own workstreams, brings you their questions, and merges what validates. It ",
            "never writes code itself."
        ),
        note: "One small read-only job. Nothing in your checkout changes.",
    })
}

/// The card's one-liner per step.
pub fn card_line(id: &str) -> Option<&'static str> {
    match id {
        "wn.remote" => Some("Reach the Lead from the Claude app on your phone."),
        "wn.resume" => Some("In their own tabs, mid-conversation."),
        "wn.server" => Some("CPU, memory and agents for the server you’re on."),
        _ => None,
    }
}

pub fn card_title(id: &str) -> Option<&'static str> {
    match id {
        "wn.remote" => Some("Remote Control"),
        "wn.resume" => Some("Agents resume after a restart"),
        "wn.server" => Some("Server stats in the status bar"),
        _ => None,
    }
}

/// The card's "Also" line per version: no step, no anchor.
pub fn also_new(version: &str) -> Option<&'static str> {
    (version == LEAD_RELEASE).then_some(concat!(
        "OpenCode 2.4, with sign-in under Settings → OpenCode. Long chats open faster, and busy indicators hold ",
        "still when the GPU can’t composite."
    ))
}

pub fn by_id(id: &str) -> Option<&'static Step> {
    STEPS.iter().find(|s| s.id == id)
}

/// Why this client can't run `step` yet, or `None` when it can.
pub fn skipped(step: &Step) -> Option<&'static str> {
    let anchor = step
        .anchor
        .map(Anchor::built)
        .and_then(Result::err)
        .filter(|_| !step.anchor_optional);
    let reveal = || match step.reveal {
        Reveal::LeadExpanded => Some("the Lead dock has no expanded chat yet"),
        Reveal::TourAgentTab => Some("the tour can't open the task agent's tab yet"),
        Reveal::None | Reveal::ProjectBoard => None,
    };
    let signal = || match step.try_it.as_ref().map(|t| t.signal) {
        Some(Signal::LeadOpened | Signal::LeadMessageSent) | None => None,
        Some(Signal::ProjectAdded) => Some("the client doesn't report a project being added"),
        Some(Signal::LeadExpanded) => Some("the Lead dock has no expanded chat yet"),
        Some(Signal::AgentSpawned) => Some("the client doesn't follow the Lead's spawns"),
        Some(Signal::LeadPanelAdjusted) => Some("the Lead panel can't be resized yet"),
        Some(Signal::LeadAnswered) => Some("the Lead's questions aren't shown yet"),
    };
    anchor.or_else(reveal).or_else(signal)
}

/// The steps this client can run.
pub fn built() -> impl Iterator<Item = &'static Step> {
    STEPS.iter().filter(|s| skipped(s).is_none())
}
