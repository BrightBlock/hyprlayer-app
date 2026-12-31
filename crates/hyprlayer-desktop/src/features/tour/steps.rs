//! `steps.ts`: every tour step, the what's-new card's copy, and which steps this client can run.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TourPath {
    FirstRun,
    MergeQueue,
    WhatsNew,
}

impl TourPath {
    pub const ALL: [Self; 2] = [Self::FirstRun, Self::MergeQueue];

    pub fn other(self) -> Self {
        match self {
            Self::FirstRun => Self::MergeQueue,
            Self::MergeQueue | Self::WhatsNew => Self::FirstRun,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::FirstRun => "Lead Engineer",
            Self::MergeQueue => "Merge queue",
            Self::WhatsNew => "What’s new",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::FirstRun => "First run",
            Self::MergeQueue => "Merge queue",
            Self::WhatsNew => "What’s new",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepAction {
    OpenCrittersSettings,
}

impl StepAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenCrittersSettings => "Change look",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    ProjectsAdd,
    SidebarProject,
    SidebarRing,
    LeadDock,
    LeadDockExpand,
    LeadDockInput,
    LeadPanelRunning,
    LeadPanelQueue,
    LeadPanelHost,
    LeadPanelEdge,
    AgentTab,
    StatusbarServer,
    PracticeReview,
    PracticeOk,
    ProjectSettingsCheck,
    ProjectSettingsMerge,
}

impl Anchor {
    pub fn id(self) -> &'static str {
        match self {
            Self::ProjectsAdd => "projects.add",
            Self::SidebarProject => "sidebar.project",
            Self::SidebarRing => "sidebar.ring",
            Self::LeadDock => "lead.dock",
            Self::LeadDockExpand => "lead.dock.expand",
            Self::LeadDockInput => "lead.dock.input",
            Self::LeadPanelRunning => "lead.panel.running",
            Self::LeadPanelQueue => "lead.panel.queue",
            Self::LeadPanelHost => "lead.panel.host",
            Self::LeadPanelEdge => "lead.panel.edge",
            Self::AgentTab => "agent.tab",
            Self::StatusbarServer => "statusbar.server",
            Self::PracticeReview => "practice.review",
            Self::PracticeOk => "practice.ok",
            Self::ProjectSettingsCheck => "project.settings.check",
            Self::ProjectSettingsMerge => "project.settings.merge",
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
    PracticeBoard,
    ProjectSettingsCheck,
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
    PracticeAdded,
    PracticeOrdered,
    PracticeChecked,
    PracticeMerged,
}

/// What must hold before the step can run in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Project,
    Lead,
    Engine,
    Server,
    LeadPanel,
    /// The Lead has a session: the dock draws its expand arrow and panel only then.
    LeadStarted,
    /// The tour's first job went to the Lead, which the steps after it follow.
    Task,
}

/// The step that sends the tour's first job, where `Need::Task` and `Need::LeadStarted` send the user.
pub const SEND_STEP: &str = "fr.prompt";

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
    pub action: Option<StepAction>,
}

/// The tour's first task: costs one agent's read, touches nothing in the user's checkout.
pub const SAFE_FIRST_TASK: &str = concat!(
    "Spawn one agent to read this project and tell me in five lines what it does and how it's laid out. ",
    "Read only: no edits, commits or PRs. Archive its workstream when it reports back."
);

const LEAD_RELEASE: &str = "0.8.25";
const MERGE_QUEUE_RELEASE: &str = "0.11.0";
pub const RINGS_RELEASE: &str = "0.11.0-rc.2.3";
pub const RINGS_STEP_ID: &str = "wn.rings";
pub const RINGS_FEATURE: &str = "critters.rings";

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
    action: None,
};

pub static STEPS: &[Step] = &[
    Step {
        id: "fr.intro",
        feature: "lead.intro",
        title: "Meet your Lead Engineer",
        body: concat!(
            "Every project gets a Lead Engineer: an engineering lead you talk to. Tell it what you want, and it gets ",
            "the work done through other agents.\n\nIt makes only small changes itself. It plans the work, starts an agent for ",
            "each bigger piece, keeps an eye on them, and comes to you when it needs a decision."
        ),
        note: Some(
            "If you’ve only run one agent at a time before, you’ll now ask for outcomes and leave the agents to the Lead.",
        ),
        ..STEP
    },
    Step {
        id: "fr.how",
        feature: "lead.how",
        title: "What the Lead does for you",
        points: &[
            Point {
                title: "Plans",
                text: "Breaks your request into pieces. Work it hasn’t started waits in a queue you can reorder.",
            },
            Point {
                title: "Starts the work",
                text: concat!(
                    "Gives each piece a workstream, with its own worktree and branch, and spawns an agent there with a ",
                    "written brief, on your default engine."
                ),
            },
            Point {
                title: "Watches",
                text: "Follows every agent. When one has a question, the Lead brings it to you.",
            },
            Point {
                title: "Lands it",
                text: "Checks the result, merges the PR once it validates, and archives the workstream.",
            },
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
            "Each project on the rail has its own Lead. Open the project, then click Lead Engineer at the top of its ",
            "panel to talk to it. From anywhere in the project, {chord:lead.open} ",
            "does the same.\n\nThe project’s tile shows an amber count when the Lead, or ",
            "one of its agents, needs you."
        ),
        try_it: Some(TryIt {
            signal: Signal::LeadOpened,
            waiting: "Click Lead Engineer in the project’s panel",
            done: "Your Lead is here",
            prompt: None,
            prompt_label: None,
        }),
        ..STEP
    },
    Step {
        id: "fr.prompt",
        feature: "lead.prompt",
        anchor: Some(Anchor::LeadDock),
        side: Side::Top,
        reveal: Reveal::ProjectBoard,
        needs: &[Need::Server, Need::Project, Need::Lead, Need::Engine],
        title: "Talk to the Lead here",
        body: concat!(
            "This bar at the bottom of the board is the Lead’s dock. Ask it for work in plain words, and it replies ",
            "here.\n\nStart with a job that only reads. The Lead gives it a scratch worktree, so your ",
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
        needs: &[Need::Server, Need::Project, Need::Lead, Need::LeadStarted],
        title: "Open the full chat",
        body: concat!(
            "The dock shows the Lead’s latest line. Click that line, or the arrow, to open the whole chat, ",
            "with the Lead panel beside it.\n\nEsc shrinks it back to the dock."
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
        needs: &[
            Need::Server,
            Need::Project,
            Need::Lead,
            Need::Task,
            Need::LeadPanel,
        ],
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
        needs: &[Need::Server, Need::Project, Need::Task],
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
        also: Some(Also {
            anchor: Anchor::StatusbarServer,
            label: "Stats show here when turned on",
        }),
        side: Side::Left,
        reveal: Reveal::LeadExpanded,
        needs: &[
            Need::Server,
            Need::Project,
            Need::Lead,
            Need::LeadStarted,
            Need::LeadPanel,
        ],
        title: "See what the server is carrying",
        body: concat!(
            "Every agent runs on one server. Stats counts live agents against the Lead’s limit, with workstreams and ",
            "open PRs.\n\nHost shows the server itself. CPU is how busy it is right now. Memory is what’s in use, with ",
            "cache in the paler part. Swap climbs when memory runs out. When memory stays full or swap climbs, start ",
            "fewer agents.\n\nTurn on Show server stats in status bar in quick settings to see these numbers on the ",
            "Server button and in its menu."
        ),
        ..STEP
    },
    Step {
        id: "fr.report",
        feature: "lead.report",
        anchor: Some(Anchor::LeadPanelRunning),
        side: Side::Left,
        reveal: Reveal::LeadExpanded,
        needs: &[
            Need::Server,
            Need::Project,
            Need::Lead,
            Need::Task,
            Need::LeadPanel,
        ],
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
        id: "mq.intro",
        path: TourPath::MergeQueue,
        feature: "mq.intro",
        since: MERGE_QUEUE_RELEASE,
        reveal: Reveal::PracticeBoard,
        title: "Finished work, merged in order",
        body: concat!(
            "When pull requests are ready, put them in the merge queue. It tests them together, then merges them one ",
            "at a time, in the order you see.\n\nIf one breaks the others, the queue finds it before it reaches your ",
            "main branch."
        ),
        note: Some("Try it on a practice board. Nothing here touches GitHub or your project."),
        ..STEP
    },
    Step {
        id: "mq.add",
        path: TourPath::MergeQueue,
        feature: "mq.add",
        since: MERGE_QUEUE_RELEASE,
        anchor: Some(Anchor::PracticeReview),
        side: Side::Left,
        reveal: Reveal::PracticeBoard,
        title: "Put a card in the queue",
        body: "The numbers are the merge order. A card without a number isn’t in the queue.\n\nDrag a card up into the queue to add it.",
        try_it: Some(TryIt {
            signal: Signal::PracticeAdded,
            waiting: "Drag Export to CSV into the queue",
            done: "Export to CSV is in the queue",
            prompt: None,
            prompt_label: None,
        }),
        ..STEP
    },
    Step {
        id: "mq.order",
        path: TourPath::MergeQueue,
        feature: "mq.order",
        since: MERGE_QUEUE_RELEASE,
        anchor: Some(Anchor::PracticeReview),
        side: Side::Left,
        reveal: Reveal::PracticeBoard,
        title: "Change the order",
        body: "Drag a card up or down, or right-click it and pick Merge next. The numbers follow.\n\nTake out of queue removes it.",
        try_it: Some(TryIt {
            signal: Signal::PracticeOrdered,
            waiting: "Move Export to CSV to number 1",
            done: "Export to CSV merges first",
            prompt: None,
            prompt_label: None,
        }),
        ..STEP
    },
    Step {
        id: "mq.check",
        path: TourPath::MergeQueue,
        feature: "mq.check",
        since: MERGE_QUEUE_RELEASE,
        anchor: Some(Anchor::PracticeReview),
        side: Side::Left,
        reveal: Reveal::PracticeBoard,
        title: "Watch the check",
        body: "The bright cards are tested together.\n\nIf one fails, it drops out of the queue and the rest go on. Click Check failed on its card to see why.",
        try_it: Some(TryIt {
            signal: Signal::PracticeChecked,
            waiting: "Checking 3 cards",
            done: "Faster search is out. The rest go on.",
            prompt: None,
            prompt_label: None,
        }),
        ..STEP
    },
    Step {
        id: "mq.ok",
        path: TourPath::MergeQueue,
        feature: "mq.ok",
        since: MERGE_QUEUE_RELEASE,
        anchor: Some(Anchor::PracticeOk),
        side: Side::Bottom,
        reveal: Reveal::PracticeBoard,
        title: "Give the OK",
        body: "Cards that pass wait for your OK. One click merges the whole group, in order.\n\nWhen your Lead runs in bypass mode, they merge without asking.",
        try_it: Some(TryIt {
            signal: Signal::PracticeMerged,
            waiting: "Click Merge both",
            done: "Both are merged",
            prompt: None,
            prompt_label: None,
        }),
        ..STEP
    },
    Step {
        id: "mq.settings",
        path: TourPath::MergeQueue,
        feature: "mq.settings",
        since: MERGE_QUEUE_RELEASE,
        anchor: Some(Anchor::ProjectSettingsCheck),
        also: Some(Also {
            anchor: Anchor::ProjectSettingsMerge,
            label: "",
        }),
        side: Side::Top,
        reveal: Reveal::ProjectSettingsCheck,
        title: "Set it up for your project",
        body: "The queue runs Check before it merges. A failing GitHub check holds its pull request.\n\nUnder Merge, choose squash, merge or rebase.",
        ..STEP
    },
    Step {
        id: RINGS_STEP_ID,
        path: TourPath::WhatsNew,
        feature: RINGS_FEATURE,
        since: RINGS_RELEASE,
        anchor: Some(Anchor::SidebarRing),
        side: Side::Right,
        title: "Agent rings",
        body: "Volt now shows agents as rings. Red means one needs you.",
        action: Some(StepAction::OpenCrittersSettings),
        ..STEP
    },
];

pub fn by_id(id: &str) -> Option<&'static Step> {
    STEPS.iter().find(|s| s.id == id)
}

/// Why this client can't run `step` yet, or `None` when it can. No step waits on these signals.
pub fn skipped(step: &Step) -> Option<&'static str> {
    match step.try_it.as_ref().map(|t| t.signal) {
        Some(Signal::ProjectAdded) => Some("the client doesn't report a project being added"),
        Some(Signal::LeadPanelAdjusted) => {
            Some("the client doesn't report the Lead panel's resize")
        }
        _ => None,
    }
}

/// The steps this client can run.
pub fn built() -> impl Iterator<Item = &'static Step> {
    STEPS.iter().filter(|s| skipped(s).is_none())
}
